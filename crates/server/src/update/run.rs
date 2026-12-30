// SPDX-License-Identifier: MIT
//! One pass of the updater. `warriorspy-update.timer` starts it as root every ten minutes; `docs/DEPLOY.md`
//! describes it.
//!
//! It looks at the titles' release lists (`titles.rs`) and, at most every `interval` minutes, at the server's. A newer server release is downloaded, checked (SHA-256 and signature) and
//! unpacked. A restart ends every game that runs over the relay, so it waits for them, for some hours if need be;
//! while anyone is online it is announced ahead and waits for running missions. Then the database is backed up and the release's `install.sh` runs, which goes back by itself when the new server does not answer.
//! A release that failed is not tried again.

use crate::core::clock;
use crate::core::ini::{Ini, Section};
use crate::core::store::schema;
use crate::core::versions::{self, Version};
use crate::titles::Titles;
use crate::update::feed::{self, ServerRelease};
use crate::update::release::{self, MAX_ARCHIVE, Manifest, installed_version};
use crate::update::signature::{self, RELEASE_KEYS};
use crate::update::titles;
use crate::{Error, Result};
use rustix::fs::{FlockOperation, flock};
use serde_json::{Map, Value, json};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

const FEED: &str = "https://api.github.com/repos/FridiNaTor1/WarriorSpy/releases?per_page=30";

/// A program of this repository that updates itself. All come in one archive, each has an installer, a folder and a
/// service of its own.
#[derive(Clone, Copy, Debug)]
pub struct Product {
    /// The script in the archive that installs it.
    pub installer: &'static str,
    pub service: &'static str,
    /// The folder of its releases.
    pub prefix: &'static str,
    /// Its state folder, where the status and restart files are unless the configuration says otherwise, and the
    /// updater's own.
    pub data: &'static str,
    pub state: &'static str,
    /// The titles' releases are looked at as well.
    pub titles: bool,
}

/// The server.
pub const SERVER: Product = Product {
    installer: "install.sh",
    service: "warriorspy.service",
    prefix: "/opt/warriorspy",
    data: "/var/lib/warriorspy",
    state: "/var/lib/warriorspy-update",
    titles: true,
};

/// `[update]`. Every key has a default.
struct Settings {
    product: &'static Product,
    self_update: bool,
    check: bool,
    /// The server's release list.
    feed: String,
    /// Public keys whose signatures count, instead of the built-in ones.
    keys: Vec<String>,
    /// Seconds between two reads of the server's list.
    interval: f64,
    /// Seconds a restart is announced ahead, and then waits for missions.
    announce: f64,
    grace: f64,
    /// Seconds a restart waits for games over the relay, and how long new ones may still begin meanwhile.
    relay_wait: f64,
    relay_open: f64,
    /// Seconds after which the status file is stale: the server does not run.
    status_age: f64,
    status_file: String,
    restart_file: String,
    state: PathBuf,
    prefix: PathBuf,
}

impl Settings {
    fn read(product: &'static Product, update: &Section) -> Result<Self> {
        let on = |key: &str| update.boolean(key, true);
        let keys = update.text("release_keys", "").split([',', ' ', '\n']).filter(|key| !key.is_empty());
        let mut keys: Vec<String> = keys.map(Into::into).collect();
        if keys.is_empty() {
            keys = RELEASE_KEYS.iter().map(|&key| key.into()).collect();
        }
        let file = |key: &str, name: &str| match update.get(key) {
            Some(path) => path.to_owned(),
            None => format!("{}/{name}", product.data),
        };
        Ok(Self {
            product,
            self_update: on("self_update")?,
            check: on("check")?,
            feed: update.text("feed", FEED).into(),
            keys,
            interval: 60.0 * update.decimal("interval", 60.0)?,
            announce: 60.0 * update.decimal("restart_minutes", 15.0)?,
            grace: 60.0 * update.decimal("grace_minutes", 5.0)?,
            relay_wait: 3600.0 * update.decimal("relay_wait_hours", 6.0)?,
            relay_open: 3600.0 * update.decimal("relay_new_hours", 2.0)?,
            status_age: update.decimal("status_age", 120.0)?,
            status_file: file("status_file", "status.json"),
            restart_file: file("restart_file", "restart.json"),
            state: update.text("state_dir", product.state).into(),
            prefix: update.text("prefix", product.prefix).into(),
        })
    }
}

/// Whether `[update]` can be used.
pub fn check(product: &'static Product, ini: &Ini) -> Result<()> {
    Settings::read(product, &ini.section_or_empty("update")).map(|_| ())
}

pub(super) fn say(message: &str) {
    println!("{message}");
}

fn now() -> f64 {
    clock::unix_millis() as f64 / 1000.0
}

/// Replaces a small file at once, readable by the service's own user.
pub(super) fn publish(path: &Path, text: &str) -> Result<()> {
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    create(Path::new(&temporary), text)?;
    Ok(std::fs::rename(&temporary, path)?)
}

/// A new file in a folder that belongs to the service's user, whom root must not trust: never through a link that
/// waits there under this name.
fn create(path: &Path, text: &str) -> Result<()> {
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
    Ok(std::io::Write::write_all(&mut file, text.as_bytes())?)
}

/// What the updater remembers between two passes: `state.json`, and `titles.json` for the titles. The first server's updater uses the same file, so
/// its own keys (`feed`, `checked`) stay as they are and `failed` counts for both.
pub(super) struct State {
    path: PathBuf,
    data: Map<String, Value>,
}

impl State {
    pub(super) fn load(path: PathBuf) -> Self {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let data = serde_json::from_str(&text).ok().and_then(|value: Value| value.as_object().cloned());
        Self { path, data: data.unwrap_or_default() }
    }

    pub(super) fn save(&self) -> Result<()> {
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, format!("{:#}", Value::Object(self.data.clone())))?;
        Ok(std::fs::rename(&temporary, &self.path)?)
    }

    pub(super) fn table(&mut self, name: &str) -> &mut Map<String, Value> {
        let entry = self.data.entry(name).or_insert_with(|| json!({}));
        if !entry.is_object() {
            *entry = json!({});
        }
        entry.as_object_mut().expect("it is an object")
    }

    fn note(&mut self, table: &str, version: &str, value: Value) -> Result<()> {
        self.table(table).insert(version.into(), value);
        self.save()
    }
}

/// The server's status file while it is fresh.
fn status(settings: &Settings) -> Option<Map<String, Value>> {
    let text = std::fs::read_to_string(&settings.status_file).ok()?;
    let status = serde_json::from_str::<Value>(&text).ok()?.as_object()?.clone();
    let time = status.get("time")?.as_f64()?;
    (now() - time <= settings.status_age).then_some(status)
}

fn count(status: &Map<String, Value>, name: &str) -> i64 {
    status.get(name).and_then(Value::as_i64).unwrap_or(0)
}

/// Why the server is in use, or nothing.
fn busy(settings: &Settings) -> String {
    let Some(status) = status(settings) else { return String::new() };
    let names = ["signed_in", "online", "rooms", "relays"];
    let used = names.iter().map(|name| (count(&status, name), name.replace('_', " "))).filter(|(n, _)| *n != 0);
    used.map(|(n, name)| format!("{n} {name}")).collect::<Vec<_>>().join(", ")
}

/// Missions still running; 0 when unknown.
fn missions(settings: &Settings) -> i64 {
    status(settings).map_or(0, |status| count(&status, "missions") + count(&status, "relays"))
}

/// Seconds between two looks at the server while something is waited for.
const LOOK: f64 = if cfg!(test) { 0.05 } else { 10.0 };

fn wait(until: f64) {
    std::thread::sleep(Duration::from_secs_f64((until - now()).clamp(0.0, LOOK)));
}

/// Removes the announcement when the pass ends, however it ends.
struct Announcement<'a>(&'a Settings);

impl<'a> Announcement<'a> {
    fn new(settings: &'a Settings) -> Self {
        let _ = std::fs::remove_file(force_file(settings)); // meant for an earlier restart
        Self(settings)
    }
}

impl Drop for Announcement<'_> {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0.restart_file);
        let _ = std::fs::remove_file(force_file(self.0));
    }
}

/// A restart that waits for its moment.
struct Countdown<'a> {
    settings: &'a Settings,
    version: &'a str,
    /// Games over the relay need not be waited for.
    urgent: bool,
    started: f64,
}

/// What became of waiting for the games over the relay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Waited {
    /// There was none.
    No,
    Yes,
    /// An administrator does not want to wait.
    Forced,
    /// There is another release to look at first.
    Newer,
}

/// The notice before a restart that already waited, in seconds.
const SHORT_NOTICE: f64 = 60.0;

impl Countdown<'_> {
    /// Tells the server: when the restart is, if that is known, and whether games may still begin over the relay.
    fn tell(&self, at: Option<f64>, relays: bool) -> Result<()> {
        if self.settings.restart_file.is_empty() {
            return Ok(());
        }
        // If this program ends without a word, the server takes new games over the relay again after `until`.
        let until = at.unwrap_or_else(now) + self.settings.grace + 120.0;
        let mut text = json!({ "version": self.version, "relays": relays, "until": until as i64 });
        if let Some(at) = at {
            text["at"] = json!(at as i64);
        }
        publish(Path::new(&self.settings.restart_file), &text.to_string())
    }

    fn passed(&self) -> f64 {
        now() - self.started
    }

    fn relays(&self) -> i64 {
        if self.urgent { 0 } else { status(self.settings).map_or(0, |status| count(&status, "relays")) }
    }

    fn wait_for_relays(&self, newer: &mut dyn FnMut() -> bool) -> Result<Waited> {
        let (mut waited, mut open, mut looked) = (Waited::No, true, now());
        loop {
            let running = self.relays();
            if running == 0 {
                return Ok(waited);
            }
            if self.passed() >= self.settings.relay_wait {
                say(&format!("{running} games over the relay still run; the restart waits no longer"));
                return Ok(Waited::Yes);
            }
            if forced(self.settings) {
                return Ok(Waited::Forced);
            }
            if now() - looked >= self.settings.interval {
                looked = now();
                if newer() {
                    return Ok(Waited::Newer);
                }
            }
            if waited == Waited::No {
                let hours = self.settings.relay_wait / 3600.0;
                say(&format!("{running} games run over the relay: the restart waits for them, at most {hours} hours"));
                waited = Waited::Yes;
            }
            if open && self.passed() >= self.settings.relay_open {
                say("no new games over the relay until the restart");
                open = false;
            }
            self.tell(None, open)?;
            wait(now() + LOOK);
        }
    }

    /// Waits until the server may restart: for the games over the relay, then, announced to the games while anyone is
    /// online, for running missions. `newer`: asked now and then whether another release came out meanwhile; false
    /// when that ended the wait.
    fn run(&self, mut newer: impl FnMut() -> bool) -> Result<bool> {
        let mut notice = self.settings.announce;
        loop {
            let waited = self.wait_for_relays(&mut newer)?;
            match waited {
                Waited::No => {}
                Waited::Yes => notice = notice.min(SHORT_NOTICE),
                Waited::Forced => break,
                Waited::Newer => {
                    say("another release came out; this one is not installed");
                    return Ok(false);
                }
            }
            let reason = busy(self.settings);
            if reason.is_empty() {
                return Ok(true);
            }
            let at = now() + notice;
            self.tell(Some(at), waited == Waited::No)?;
            say(&format!("restart for {} announced in {} minutes ({reason})", self.version, notice / 60.0));
            while now() < at && !forced(self.settings) {
                wait(at);
            }
            if self.relays() == 0 || self.passed() >= self.settings.relay_wait || forced(self.settings) {
                self.tell(Some(at), false)?;
                let grace = at + self.settings.grace;
                while now() < grace && missions(self.settings) != 0 && !forced(self.settings) {
                    wait(grace);
                }
                break;
            }
        }
        match missions(self.settings) {
            0 => say("restarting"),
            running => say(&format!("restarting with {running} missions still running")),
        }
        Ok(true)
    }
}

/// The file that says "do not wait any longer". The admin panel, which is not root, makes it too: only that it is there
/// counts.
fn force_file(settings: &Settings) -> PathBuf {
    versions::force_file(&settings.restart_file)
}

fn forced(settings: &Settings) -> bool {
    !settings.restart_file.is_empty() && force_file(settings).exists()
}

fn back_up(ini: &Ini, folder: &Path, label: &str) -> Result<Option<PathBuf>> {
    let server = ini.section_or_empty("server");
    let Some(database) = server.get("database").filter(|path| !path.is_empty()) else { return Ok(None) };
    let data = std::env::var_os("WARRIORSPY_DATA").unwrap_or_else(|| "/var/lib/warriorspy".into());
    let path = Path::new(&data).join(database);
    if !path.exists() {
        return Ok(None);
    }
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(folder)?;
    let copy = folder.join(format!("accounts-{label}-{}.sqlite3", clock::compact(clock::unix())));
    schema::backup(&path, &copy)?;
    let mut kept: Vec<_> = std::fs::read_dir(folder)?
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let name = entry.file_name().into_string().ok()?;
            let ours = name.starts_with("accounts-") && name.ends_with(".sqlite3");
            ours.then_some((entry.metadata().ok()?.modified().ok()?, entry.path()))
        })
        .collect();
    kept.sort();
    kept.reverse();
    for (_, old) in kept.iter().skip(3) {
        std::fs::remove_file(old)?;
    }
    Ok(Some(copy))
}

/// Reads the server's release list; false when that is not possible.
fn look(settings: &Settings, state: &mut State) -> Result<bool> {
    let found = read_feed(settings);
    let good = found.is_ok();
    match found {
        Ok(server) => {
            let server = server.map_or(Value::Null, |server| server.to_json());
            let looked = json!({ "source": settings.feed, "checked": now(), "server": server });
            state.data.insert("server_feed".into(), looked);
        }
        Err(error) => say(&format!("release list unavailable: {error}")),
    }
    state.save()?;
    Ok(good)
}

fn read_feed(settings: &Settings) -> Result<Option<ServerRelease>> {
    feed::server_release(&feed::fetch(&settings.feed, 4 << 20, 60)?)
}

#[derive(Clone, Copy, Default)]
pub struct Options {
    /// Install a newer release at once, without waiting for anyone; a pass that waits already goes on.
    pub now: bool,
    /// Restart the server, also without a newer release.
    pub restart: bool,
    /// Only read the release lists.
    pub check_only: bool,
}

/// One pass; whether it went well.
pub fn run(product: &'static Product, config: &Path, options: Options) -> Result<bool> {
    let ini = Ini::read(config)?;
    let settings = Settings::read(product, &ini.section_or_empty("update"))?;
    if !settings.check && !options.restart {
        say("release check is off ([update] check=0)");
        return Ok(true);
    }
    let Some(_lock) = lock_state(&settings)? else {
        say("another update run is in progress");
        if options.now && !settings.restart_file.is_empty() {
            create(&force_file(&settings), "")?;
            say("told it not to wait any longer");
        }
        return Ok(true);
    };
    let _announcement = Announcement::new(&settings);
    let work = || if options.restart { restart(&settings, options) } else { pass(&ini, &settings, options) };
    if settings.check && product.titles { titles::watch(&Titles::read(&ini)?, &settings.state, work) } else { work() }
}

/// A planned restart: at the moment an update would choose.
fn restart(settings: &Settings, options: Options) -> Result<bool> {
    if !options.now {
        Countdown { settings, version: "a planned restart", urgent: false, started: now() }.run(|| false)?;
    }
    let systemctl = std::env::var("SYSTEMCTL").unwrap_or_else(|_| "systemctl".into());
    let done = std::process::Command::new(systemctl).args(["restart", settings.product.service]).status()?;
    say(if done.success() { "restarted" } else { "FAILED: systemctl could not restart the service" });
    Ok(done.success())
}

/// The lock on the updater's folder, or `None` while another run holds it.
fn lock_state(settings: &Settings) -> Result<Option<std::fs::File>> {
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&settings.state)?;
    let file =
        std::fs::OpenOptions::new().write(true).create(true).truncate(false).open(settings.state.join("lock"))?;
    Ok(flock(&file, FlockOperation::NonBlockingLockExclusive).is_ok().then_some(file))
}

fn pass(ini: &Ini, settings: &Settings, options: Options) -> Result<bool> {
    let mut state = State::load(settings.state.join("state.json"));
    let known = state.data.get("server_feed").filter(|known| known.get("source") == Some(&json!(settings.feed)));
    let checked = known.and_then(|known| known.get("checked")?.as_f64()).unwrap_or(0.0);
    if (options.now || options.check_only || !(0.0..settings.interval).contains(&(now() - checked)))
        && !look(settings, &mut state)?
    {
        return Ok(false);
    }
    let server = state.data.get("server_feed").and_then(|known| ServerRelease::from_json(known.get("server")?));
    if options.check_only {
        for (title, version) in titles::newest_known(&settings.state) {
            say(&format!("{title}: newest release {version}"));
        }
        say(&format!("server release {}", server.map_or("none".into(), |server| server.version)));
        return Ok(true);
    }
    let Some(server) = server.filter(|_| settings.self_update) else { return Ok(true) };
    let current = installed_version(&settings.prefix.join("current"));
    if current.is_some_and(|current| Version::parse(&server.version).is_none_or(|new| new <= current))
        || state.table("failed").contains_key(&server.version)
    {
        return Ok(true);
    }
    // Refused releases are tried again with the next read of the list: a damaged download may have been the cause.
    let refused = state.table("refused").get(&server.version).and_then(|why| why.get("time")?.as_f64());
    if !options.now && refused.is_some_and(|time| now() - time < settings.interval) {
        return Ok(true);
    }
    let shown = current.map_or("a release without a version".into(), |current| current.to_string());
    say(&format!("updating {shown} -> {}", server.version));
    let work = Work::new(settings.state.join("work"))?;
    let folder = match fetch_release(&server, settings, &work.0) {
        Ok(folder) => folder,
        Err(Refusal::Unavailable(error)) => {
            say(&format!("download of {} failed: {error}", server.name));
            return Ok(false);
        }
        Err(Refusal::Refused(why)) => {
            say(&format!("REFUSED {}: {why}", server.name));
            state.note("refused", &server.version, json!({ "why": why, "time": now() }))?;
            return Ok(false);
        }
    };
    // The archive's number may be another project's; only the server inside counts. Without this check an archive
    // with a wrong number would be installed again in every pass.
    if installed_version(&folder).is_none_or(|new| current.is_some_and(|current| new <= current)) {
        let why = "the server inside is not newer than the installed one";
        say(&format!("REFUSED {}: {why}", server.name));
        state.note("refused", &server.version, json!({ "why": why, "time": now() }))?;
        return Ok(false);
    }
    let urgent = Manifest::read(&folder)?.urgent;
    if urgent {
        say("this release is urgent: it does not wait for games over the relay");
    }
    if !options.now {
        let countdown = Countdown { settings, version: &server.version, urgent, started: now() };
        let newer = || read_feed(settings).ok().flatten().is_some_and(|newest| newest.version != server.version);
        if !countdown.run(newer)? {
            // The next pass reads the list again and takes the other one.
            state.data.remove("server_feed");
            state.save()?;
            return Ok(true);
        }
    }
    let label = current.map_or("source".into(), |current| current.to_string());
    match back_up(ini, &settings.state.join("backups"), &label) {
        Ok(Some(copy)) => say(&format!("database backed up to {}", copy.display())),
        Ok(None) => {}
        Err(error) => {
            say(&format!("database backup failed ({error}); not updating"));
            return Ok(false);
        }
    }
    let output =
        std::process::Command::new("sh").arg(folder.join(settings.product.installer)).current_dir(&folder).output()?;
    for text in [&output.stdout, &output.stderr] {
        String::from_utf8_lossy(text)
            .lines()
            .for_each(|line| say(&format!("  {}: {line}", settings.product.installer)));
    }
    if !output.status.success() {
        state.note("failed", &server.version, clock::unix().into())?;
        say(&format!(
            "FAILED: release {} did not pass its health check; the previous release runs again",
            server.version
        ));
        return Ok(false);
    }
    state.data.insert("installed".into(), server.version.clone().into());
    state.save()?;
    say(&format!("release {} installed and healthy", server.version));
    Ok(true)
}

/// A scratch folder, removed at the end.
struct Work(PathBuf);

impl Work {
    fn new(path: PathBuf) -> Result<Self> {
        let _ = std::fs::remove_dir_all(&path); // left by a run that was cut off
        std::fs::DirBuilder::new().mode(0o700).create(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

enum Refusal {
    Unavailable(Error),
    Refused(String),
}

/// Downloads, checks and unpacks a release; its folder.
fn fetch_release(server: &ServerRelease, settings: &Settings, into: &Path) -> std::result::Result<PathBuf, Refusal> {
    let get = |url: &str, limit: usize| feed::fetch(url, limit, 300).map_err(Refusal::Unavailable);
    let text = |url: &str| Ok(String::from_utf8_lossy(&get(url, 4096)?).into_owned());
    let (data, sha256, signature) = (get(&server.url, MAX_ARCHIVE)?, text(&server.sha256)?, text(&server.signature)?);
    signature::verify(&server.name, &server.version, &data, &sha256, &signature, &settings.keys)
        .map_err(|why| Refusal::Refused(why.into()))?;
    release::unpack(&data, into, &server.version).map_err(|error| Refusal::Refused(error.to_string()))
}

/// Marks the release in `folder` as failed, so that no pass installs it again (after a rollback by hand).
pub fn skip(product: &'static Product, config: &Path, folder: &Path) -> Result<()> {
    let settings = Settings::read(product, &Ini::read(config)?.section_or_empty("update"))?;
    let manifest = Manifest::read(folder)?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&settings.state)?;
    let mut state = State::load(settings.state.join("state.json"));
    for version in std::iter::once(manifest.version).chain(manifest.server) {
        say(&format!("release {version} will not be installed again by itself"));
        state.note("failed", &version, clock::unix().into())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_have_defaults() {
        let settings = Settings::read(&SERVER, &Ini::default().section_or_empty("update")).unwrap();
        assert!(settings.self_update && settings.check);
        assert_eq!((settings.interval, settings.announce, settings.grace), (3600.0, 900.0, 300.0));
        assert_eq!(settings.keys, RELEASE_KEYS);
        let off = Ini::parse("[update]\nself_update=0\nrelease_keys=aa, bb\n").unwrap();
        let settings = Settings::read(&SERVER, off.section("update").unwrap()).unwrap();
        assert!(!settings.self_update);
        assert_eq!(settings.keys, ["aa", "bb"]);
    }

    #[test]
    fn state_keeps_what_it_does_not_know() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("state.json");
        std::fs::write(&path, r#"{"feed": {"newest": "0.1.9"}, "failed": {"0.1.8": 5}}"#).unwrap();
        let mut state = State::load(path.clone());
        state.note("failed", "1.0.0", 7.into()).unwrap();
        let state = State::load(path);
        assert_eq!(state.data["feed"], json!({ "newest": "0.1.9" }));
        assert_eq!(state.data["failed"], json!({ "0.1.8": 5, "1.0.0": 7 }));
    }

    #[test]
    fn a_used_server_is_busy() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("status.json");
        let ini = Ini::parse(&format!("[update]\nstatus_file={}\n", file.display())).unwrap();
        let settings = Settings::read(&SERVER, ini.section("update").unwrap()).unwrap();
        assert_eq!(busy(&settings), "");
        let write = |time: f64| {
            let status = json!({ "time": time, "signed_in": 2, "online": 0, "rooms": 1, "missions": 1, "relays": 1 });
            std::fs::write(&file, status.to_string()).unwrap();
        };
        write(now());
        assert_eq!((busy(&settings).as_str(), missions(&settings)), ("2 signed in, 1 rooms, 1 relays", 2));
        write(now() - 200.0);
        assert_eq!((busy(&settings).as_str(), missions(&settings)), ("", 0));
    }

    /// Settings with no notice, and what the server would write. New games over the relay for 500 seconds, the end of
    /// the wait after 1000: so far away that no slow machine gets there. A test begins the countdown earlier instead.
    fn quick(folder: &Path) -> Settings {
        let at = |name: &str| folder.join(name).display().to_string();
        let ini = format!(
            "[update]\nstatus_file={}\nrestart_file={}\nrestart_minutes=0\ngrace_minutes=0\ninterval=1000\n",
            at("status.json"),
            at("restart.json")
        );
        let settings = Settings::read(&SERVER, Ini::parse(&ini).unwrap().section("update").unwrap()).unwrap();
        Settings { relay_open: 500.0, relay_wait: 1000.0, ..settings }
    }

    fn used(settings: &Settings, relays: i64) {
        let status = json!({ "time": now(), "signed_in": 4, "relays": relays });
        publish(Path::new(&settings.status_file), &status.to_string()).unwrap();
    }

    fn countdown(settings: &Settings, urgent: bool) -> Countdown<'_> {
        Countdown { settings, version: "1.0.1", urgent, started: now() }
    }

    #[test]
    fn a_restart_waits_for_games_over_the_relay() {
        let folder = tempfile::tempdir().unwrap();
        let settings = quick(folder.path());
        let restart = versions::Restart::new(&settings.restart_file);
        let since = |seconds: f64| Countdown { started: now() - seconds, ..countdown(&settings, false) };
        // Until `what` is so; the countdown must still be waiting then.
        let waits_until = |waiting: &dyn Fn() -> bool, what: &dyn Fn() -> bool| {
            while !what() {
                assert!(waiting(), "it did not wait");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        used(&settings, 0);
        assert_eq!(since(0.0).wait_for_relays(&mut || true).unwrap(), Waited::No);
        // First new games may begin, later not. The last one ends.
        for (passed, open) in [(0.0, true), (500.0, false)] {
            let _ = std::fs::remove_file(&settings.restart_file);
            used(&settings, 1);
            std::thread::scope(|threads| {
                let waiting = threads.spawn(|| since(passed).wait_for_relays(&mut || true).unwrap());
                waits_until(&|| !waiting.is_finished(), &|| restart.ahead().is_some());
                assert_eq!((restart.relays_open(now()), restart.seconds(now())), (open, None));
                assert!(!waiting.is_finished());
                used(&settings, 0);
                assert_eq!(waiting.join().unwrap(), Waited::Yes);
            });
        }
        // It does not wait for ever.
        used(&settings, 1);
        assert_eq!(since(1000.0).wait_for_relays(&mut || true).unwrap(), Waited::Yes);
        // The whole of it.
        std::fs::remove_file(&settings.restart_file).unwrap();
        std::thread::scope(|threads| {
            let waiting = threads.spawn(|| since(0.0).run(|| true).unwrap());
            waits_until(&|| !waiting.is_finished(), &|| restart.ahead().is_some());
            used(&settings, 0);
            assert!(waiting.join().unwrap());
        });
        assert!(!restart.relays_open(now()), "nobody begins a game in the last moment");
    }

    #[test]
    fn a_restart_that_does_not_wait() {
        let folder = tempfile::tempdir().unwrap();
        let settings = Settings { interval: 0.0, ..quick(folder.path()) };
        used(&settings, 3);
        let brief = |countdown: Countdown<'_>, newer: bool| {
            let started = std::time::Instant::now();
            let restarts = countdown.run(|| newer).unwrap();
            assert!(started.elapsed() < Duration::from_secs(5));
            restarts
        };
        assert!(brief(countdown(&settings, true), false), "an urgent release");
        create(&force_file(&settings), "").unwrap();
        assert!(brief(countdown(&settings, false), false), "an administrator's word");
        {
            let _announcement = Announcement::new(&settings);
            assert!(!forced(&settings), "that word counts for one restart");
            assert!(!brief(countdown(&settings, false), true), "a newer release comes first");
        }
        assert!(!Path::new(&settings.restart_file).exists());
    }

    #[test]
    fn a_link_in_the_services_folder_leads_nowhere() {
        let folder = tempfile::tempdir().unwrap();
        let (target, path) = (folder.path().join("target"), folder.path().join("restart.json"));
        std::fs::write(&target, "root's").unwrap();
        for link in ["restart.json.tmp", "restart.json"] {
            std::os::unix::fs::symlink(&target, folder.path().join(link)).unwrap();
        }
        publish(&path, "{}").unwrap();
        create(&folder.path().join("restart.json"), "[]").unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "root's");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[]");
    }

    #[test]
    fn the_newest_backups_stay() {
        let folder = tempfile::tempdir().unwrap();
        let database = folder.path().join("accounts.sqlite3");
        drop(crate::core::store::Store::open(&database).unwrap());
        let ini = Ini::parse(&format!("[server]\ndatabase={}\n", database.display())).unwrap();
        let backups = folder.path().join("backups");
        for label in ["9", "8", "7", "6"] {
            let copy = back_up(&ini, &backups, label).unwrap().unwrap();
            assert!(crate::core::store::Store::connect(&copy).unwrap().report().unwrap().problems.is_empty());
            std::thread::sleep(Duration::from_millis(20));
        }
        let names: Vec<String> = std::fs::read_dir(&backups)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
        assert!(!names.iter().any(|name| name.starts_with("accounts-9-")));
    }
}
