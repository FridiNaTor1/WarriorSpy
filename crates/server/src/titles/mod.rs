// SPDX-License-Identifier: MIT
//! Titles: the games and projects this server serves.
//!
//! A title is a configuration entry. `[title:NAME]` says which services it uses and overrides its module's
//! defaults; a line in `[games]` (`NAME=KEY`, the first server's form) is a title with every service. Most titles
//! need no code: the [`generic`] module fits any game with rooms and listings. A title with rules of its own gets a
//! module: a type that implements [`TitleModule`] and one line in [`MODULES`].

pub mod about;
pub mod collection;
pub mod fsw;
pub mod generic;
pub mod rerun;
pub mod safehouse;
pub mod thiefrush;

use crate::core::boards::Boards;
use crate::core::ini::{Ini, Section};
use crate::core::random;
use crate::core::scores::Scores;
use crate::core::store::{Account, Store};
use crate::core::versions::{Gate, Judged, NewestOnly, Version};
use crate::services::content::Offers;
use crate::{Error, Result};
use about::{About, OpenGame};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use warriorspy_proto::channel::{Status, op};
use warriorspy_proto::qr2::Info;

/// The most players in a party.
const PARTY_PLACES: usize = 16;

type Make = fn() -> Arc<dyn TitleModule>;

/// Every module, with the name `module =` takes. The title names a module knows by itself follow.
const MODULES: &[(&str, &[&str], Make)] = &[
    ("generic", &[], || Arc::new(generic::Generic)),
    ("rerun", &["rerun"], || Arc::new(rerun::ReRun)),
    ("thiefrush", &["thiefrush"], || Arc::new(thiefrush::ThiefRush)),
    ("sly1", &["sly1"], || Arc::new(safehouse::SLY1)),
    ("sly2", &["sly2"], || Arc::new(safehouse::SLY2)),
    ("sly3", &["sly3"], || Arc::new(safehouse::SLY3)),
    ("hackpack", &["hackpack"], || Arc::new(safehouse::PACK)),
    ("sly4", &["sly4"], || Arc::new(safehouse::SLY4)),
    ("fsw", &[fsw::PAL], || Arc::new(fsw::FullSpectrumWarrior)),
    ("fswth", &[fsw::TEN_HAMMERS], || Arc::new(fsw::TenHammers)),
];

macro_rules! services {
    ($($(#[doc = $doc:literal])* $name:ident,)*) => {
        /// The services a title opts into (`services = accounts, chat, ...`, or `all`).
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub struct Services { $($(#[doc = $doc])* pub $name: bool,)* }

        impl Services {
            pub const ALL: Self = Self { $($name: true,)* };
            pub const NONE: Self = Self { $($name: false,)* };

            fn parse(text: &str) -> Option<Self> {
                let mut out = Self::NONE;
                for word in text.split([',', ' ', '\n']).filter(|word| !word.is_empty()) {
                    match word {
                        "all" => out = Self::ALL,
                        $(stringify!($name) => out.$name = true,)*
                        _ => return None,
                    }
                }
                Some(out)
            }
        }
    };
}

services! {
    /// Registration and sign-in on the encrypted channel.
    accounts,
    /// The friends list, presence and game invites on the chat connection.
    friends,
    /// The title's lobby and staging rooms.
    chat,
    /// Host reports and the game list.
    list,
    /// NAT negotiation.
    nat,
    /// The encrypted relay for players whose NATs cannot be punched (needs `nat`).
    relay,
    /// Cross-save: one profile per account.
    cloud,
    /// The news message for the online menus.
    news,
}

/// What a module gives its titles unless the configuration says otherwise.
pub struct Defaults {
    /// The name people read.
    pub label: String,
    pub services: Services,
    /// Players in a staging room.
    pub players: usize,
    /// Only listings with this `maxplayers` are shown; `None` shows all.
    pub listed_players: Option<u32>,
    /// Temporary names without an account: this prefix and digits.
    pub guests: Option<String>,
    /// The oldest version that may sign in.
    pub minimum: Version,
    /// The oldest version whose keyboard types small letters; older ones know passwords in capitals only.
    pub small_letters: Version,
    /// Where the title's own releases are announced (a GitHub API release list), for the newer-version notice.
    pub releases: Option<String>,
    /// A file that a release must have to count, or empty for any release.
    pub release_file: String,
    /// Whether only the newest release may play, some time after it came out.
    pub newest_only: bool,
    /// The news for builds from before the version check while they may not sign in.
    pub outdated_news: String,
    /// [`Title::cloud_bytes`], [`Title::cloud_ops`] and [`Title::board_results`].
    pub cloud_bytes: Option<u64>,
    pub cloud_ops: Option<u64>,
    pub board_results: Option<u64>,
    /// The boards with names, as `score_boards` in the configuration.
    pub score_boards: &'static str,
    /// Whether the website shows the title.
    pub website: bool,
}

/// An operation of a title's module on the account channel ([`op::MODULE`] and above).
pub struct Call<'a> {
    pub title: &'a Title,
    /// The signed-in account, when [`TitleModule::operations`] asks for one.
    pub account: Option<&'a Account>,
    pub op: u8,
    /// The fields after the title (and, with an account, after the name and password).
    pub fields: &'a [Vec<u8>],
    /// The database. The call runs on its thread, so it must be short.
    pub store: &'a mut Store,
}

/// Whether an operation needs a sign-in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Fields: title, then the operation's own.
    Open,
    /// Fields: title, name, password, then the operation's own.
    Account,
}

/// A title's own rules. Every method but `defaults` has a default that suits most games.
///
/// Modules never see passwords, sockets or other titles, and they cannot block the network: `operation` runs on the
/// database thread, everything else is a plain function.
pub trait TitleModule: Send + Sync {
    /// The module's defaults for the title `name`.
    fn defaults(&self, name: &str) -> Defaults;

    /// What people read about the game.
    fn about(&self) -> &'static About {
        &About::NOTHING
    }

    /// What a host's report says about its game, for the website's list.
    fn open_game(&self, info: &Info) -> OpenGame {
        about::open_game(info)
    }

    /// What a star at an open game means ([`OpenGame::starred`]).
    fn star(&self) -> &'static str {
        ""
    }

    /// Whether a host's report belongs on the game list.
    fn lists(&self, _info: &Info) -> bool {
        true
    }

    /// Whether the title uses this staging room name: what follows `#GSP!<title>`.
    fn room(&self, rest: &str) -> bool {
        rest.strip_prefix('!').is_some_and(|name| (1..=32).contains(&name.len()) && name.bytes().all(is_word))
    }

    /// Whether the title's friends can wait in a room of their own before and between games ([`Title::is_party`]).
    fn parties(&self) -> bool {
        false
    }

    /// The module's own operations on the account channel, or `None` for a number it does not define.
    fn operations(&self, _op: u8) -> Option<Access> {
        None
    }

    /// Answers one of [`Self::operations`]: a status byte and fields (`warriorspy_proto::channel::message`).
    fn operation(&self, _call: Call<'_>) -> Result<Vec<u8>> {
        Ok(vec![Status::BadRequest as u8])
    }

    /// Statements that create the module's own tables if they are missing. Names start with `title_<module>_`.
    fn tables(&self) -> &'static str {
        ""
    }
}

fn is_word(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_'
}

/// What the website says about a title: the module's texts ([`About`]) or the configuration's.
#[derive(Clone, Debug)]
pub struct Texts {
    /// The title's name in addresses.
    pub slug: String,
    pub text: String,
    pub platforms: String,
    /// What it is played with, or empty.
    pub project: String,
    /// The project's links, or empty.
    pub repo: String,
    pub download: String,
    /// It is not out yet: no links.
    pub coming_soon: bool,
    /// The picture beside the name, a PNG, or empty.
    pub icon: Cow<'static, [u8]>,
    /// Its width and height, if it is so wide that it stands above the name.
    pub logo: Option<(u32, u32)>,
    /// Changes with the title's pictures: browsers keep them by their address.
    pub pictures: String,
}

/// Bytes of a picture from the configuration at most.
const MAX_ICON: u64 = 512 * 1024;

fn read_icon(path: &str) -> std::result::Result<Vec<u8>, String> {
    let wrong = |error: std::io::Error| error.to_string();
    let known = std::fs::metadata(path).map_err(wrong)?;
    if !known.is_file() || known.len() > MAX_ICON {
        return Err(format!("not a file of at most {} KiB", MAX_ICON / 1024));
    }
    let picture = std::fs::read(path).map_err(wrong)?;
    if picture.starts_with(b"\x89PNG\r\n\x1a\n") { Ok(picture) } else { Err("not a PNG picture".into()) }
}

/// The width and height of a PNG picture that is wider than high by a quarter or more.
fn wide(picture: &[u8]) -> Option<(u32, u32)> {
    let number = |at: usize| Some(u32::from_be_bytes(picture.get(at..at + 4)?.try_into().ok()?));
    let (width, height) = (number(16)?, number(20)?);
    (height > 0 && width / 5 >= height / 4).then_some((width, height))
}

impl Texts {
    fn read(own: &Section, name: &str, about: &About) -> Result<Self> {
        let text = |key: &str, usual: &str| own.text(key, usual).to_owned();
        let link = |key: &str, usual: &str| {
            let link = text(key, usual);
            let valid = link.is_empty() || link.starts_with("https://") || link.starts_with("http://");
            if valid { Ok(link) } else { Err(Error::Config(format!("title {name}: {key} must be a web address"))) }
        };
        let icon = match text("icon", "") {
            path if path.is_empty() => Cow::Borrowed(about.icon),
            path => {
                Cow::Owned(read_icon(&path).map_err(|why| Error::Config(format!("title {name}: icon={path}: {why}")))?)
            }
        };
        let mut pictures = Sha256::new_with_prefix(&icon);
        about.achievements.iter().for_each(|one| pictures.update(one.picture));
        Ok(Self {
            slug: if about.slug.is_empty() { name } else { about.slug }.into(),
            pictures: random::hex(&pictures.finalize()[..4]),
            logo: wide(&icon),
            icon,
            project: text("project", about.project),
            text: text("about", about.text),
            platforms: text("platforms", about.platforms),
            repo: link("repo", about.repo)?,
            download: link("download", about.download)?,
            coming_soon: own.boolean("coming_soon", about.coming_soon)?,
        })
    }
}

/// One title as configured.
pub struct Title {
    /// The protocol name, for example `fswps2pal`.
    pub name: String,
    pub label: String,
    /// The public protocol constant of the original chat and list ciphers.
    pub key: Vec<u8>,
    /// The title whose accounts this one uses (its own unless `accounts =` names another).
    pub realm: String,
    pub services: Services,
    pub players: usize,
    pub listed_players: Option<Vec<u8>>,
    pub guests: Option<String>,
    pub gate: Gate,
    pub small_letters: Version,
    pub releases: Option<String>,
    pub release_file: String,
    pub latest_file: String,
    pub outdated_news: String,
    /// Cross-save cap of this title instead of `[limits] cloud_bytes`.
    pub cloud_bytes: Option<u64>,
    /// Cross-save requests an hour, and results and scores handed in an hour, of one account for this title alone,
    /// instead of what `[limits]` gives all titles together.
    pub cloud_ops: Option<u64>,
    pub board_results: Option<u64>,
    pub relay_sessions_per_ip: Option<u64>,
    /// Bytes and datagrams a second per player over the relay, instead of those in `[limits]`.
    pub relay_rate: Option<u64>,
    pub relay_packets: Option<u64>,
    /// Who may offer packs on the content server; `None`: the title does not use it.
    pub content: Option<Offers>,
    /// The largest pack of this title instead of `[content] pack_bytes`.
    pub content_bytes: Option<u64>,
    /// Optional region of the directory and relay, never a player's location.
    pub region: String,
    /// The leaderboards, when the title describes some.
    pub boards: Option<Boards>,
    /// The boards with names; often none.
    pub scores: Scores,
    /// Whether the website shows the title.
    pub website: bool,
    /// What people read about it.
    pub about: Texts,
    pub module: Arc<dyn TitleModule>,
}

impl Title {
    /// Whether the accounts were made for this title.
    pub fn is_home(&self) -> bool {
        self.realm == self.name
    }

    /// The line for a game that is refused, or will be: English, for games that do not write it themselves.
    pub fn notice(&self, judged: &Judged) -> Option<String> {
        let left = judged.left?;
        Some(match (judged.newest, left.div_ceil(60)) {
            (None, 0) => self.outdated_news.clone(),
            (None, _) => return None,
            (Some(newest), 0) => format!("Version {newest} is out. Update the game to play online."),
            (Some(newest), 1) => format!("Version {newest} is out. Update within 1 minute to keep playing online."),
            (Some(newest), minutes) => {
                format!("Version {newest} is out. Update within {minutes} minutes to keep playing online.")
            }
        })
    }

    /// Whether a game of this version (`None`: it sent none) can type small letters.
    pub fn types_small_letters(&self, version: Option<&str>) -> bool {
        version.and_then(Version::parse).unwrap_or_default() >= self.small_letters
    }

    /// The title's lobby on the chat service.
    pub fn lobby(&self) -> String {
        format!("#GSP!{}", self.name)
    }

    /// Whether a staging room is a party, a room of friends: by invitation, and no game.
    pub fn is_party(&self, room: &str) -> bool {
        let rest = || room.strip_prefix("#GSP!")?.strip_prefix(self.name.as_str())?.strip_prefix("!party_");
        self.module.parties() && rest().is_some()
    }

    /// How many players a party holds, or `None` for a title without parties.
    pub fn party_places(&self) -> Option<usize> {
        self.module.parties().then(|| PARTY_PLACES.min(self.players))
    }

    /// How many players a staging room holds.
    pub fn places(&self, room: &str) -> usize {
        if self.is_party(room) { PARTY_PLACES.min(self.players) } else { self.players }
    }
}

/// Every title of the configuration, in its order.
pub struct Titles {
    list: Vec<Arc<Title>>,
    by_name: HashMap<Vec<u8>, usize>,
}

impl Titles {
    pub fn read(ini: &Ini) -> Result<Self> {
        let modules: Vec<_> = MODULES.iter().map(|(name, titles, make)| (*name, *titles, make())).collect();
        Self::with_modules(ini, &modules)
    }

    /// As [`Titles::read`], with other modules (the tests').
    pub fn with_modules(ini: &Ini, modules: &[(&str, &[&str], Arc<dyn TitleModule>)]) -> Result<Self> {
        let versions = ini.section_or_empty("versions");
        let shared_latest = ini.section_or_empty("update").text("latest_file", "").to_owned();
        let mut titles = Self { list: Vec::new(), by_name: HashMap::new() };
        let games = ini.section_or_empty("games");
        for (name, key) in games.entries().filter(|(_, key)| !key.is_empty()) {
            let own = ini.section_or_empty(&format!("title:{name}"));
            titles.add(name, Some(key), &own, &versions, &shared_latest, modules)?;
        }
        for section in ini.sections() {
            let Some(name) = section.name.strip_prefix("title:") else { continue };
            if !titles.by_name.contains_key(name.as_bytes()) {
                titles.add(name, None, section, &versions, &shared_latest, modules)?;
            }
        }
        if titles.list.is_empty() {
            return Err(Error::Config("Set a title key for each game in [games], or add a [title:NAME].".into()));
        }
        for title in &titles.list {
            let home = titles.get(title.realm.as_bytes());
            if !home.is_some_and(|home| home.is_home()) {
                return Err(Error::Config(format!(
                    "[title:{}] accounts={}: not a title with accounts of its own",
                    title.name, title.realm
                )));
            }
        }
        Ok(titles)
    }

    fn add(
        &mut self,
        name: &str,
        key: Option<&str>,
        own: &Section,
        versions: &Section,
        shared_latest: &str,
        modules: &[(&str, &[&str], Arc<dyn TitleModule>)],
    ) -> Result<()> {
        let wrong = |why: String| Error::Config(format!("title {name}: {why}"));
        if !warriorspy_proto::is_title_name(name.as_bytes()) {
            return Err(wrong("a name has 1 to 31 lower-case letters, digits and underscores".into()));
        }
        let by_title = modules.iter().find(|(_, titles, _)| titles.contains(&name)).map_or("generic", |(id, ..)| id);
        let id = own.text("module", by_title);
        let module = modules
            .iter()
            .find(|(known, ..)| *known == id)
            .map(|(.., module)| Arc::clone(module))
            .ok_or_else(|| wrong(format!("there is no module {id}")))?;
        let defaults = module.defaults(name);
        let version = |section: &Section, key: &str| match section.get(key) {
            None | Some("") => Ok(None),
            Some(text) => Version::parse(text).map(Some).ok_or_else(|| wrong(format!("{key}={text} is not a version"))),
        };
        let services = match own.get("services") {
            Some(text) => Services::parse(text).ok_or_else(|| wrong(format!("unknown service in {text}")))?,
            None => defaults.services,
        };
        let key = own.get("key").or(key).unwrap_or_default().as_bytes().to_vec();
        if key.is_empty() && (services.chat || services.list) {
            return Err(wrong("chat and list need a key (any short text, the same in the game)".into()));
        }
        // [versions] is the first server's setting for its one title: a title's own section goes first.
        let minimum = match version(own, "minimum")? {
            Some(minimum) => minimum,
            None => version(versions, "minimum")?.unwrap_or_default().max(defaults.minimum),
        };
        let latest = match version(own, "latest")? {
            Some(latest) => Some(latest),
            None => version(versions, "latest")?,
        };
        let small_letters = version(own, "small_letters")?.unwrap_or(defaults.small_letters);
        // The updater writes one file per title next to the shared one; the first title keeps the shared file.
        let latest_file = match own.get("latest_file") {
            Some(path) => path.to_owned(),
            None if self.list.is_empty() || shared_latest.is_empty() => shared_latest.to_owned(),
            None => match shared_latest.rsplit_once('.') {
                Some((stem, end)) if !end.contains('/') => format!("{stem}-{name}.{end}"),
                _ => format!("{shared_latest}-{name}"),
            },
        };
        let minutes = own.decimal("update_minutes", 60.0)?;
        let newest_only = own.boolean("newest_only", defaults.newest_only)?;
        let newest_only = newest_only.then_some(NewestOnly { grace: (60.0 * minutes.max(0.0)) as i64 });
        let players = own.number("players", defaults.players as i64)?;
        let whole = |key: &str| {
            let value = own.get(key).map(|_| own.number(key, 0)).transpose()?;
            value.map(|value| u64::try_from(value).map_err(|_| wrong(format!("{key} must be nonnegative")))).transpose()
        };
        let relay_sessions_per_ip = whole("relay_sessions_per_ip")?;
        let content = own.text("content", "");
        let content = Offers::parse(content).ok_or_else(|| wrong(format!("content={content}: host, members or 0")))?;
        let region = own.text("region", "");
        if region.len() > 32 || !region.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-')) {
            return Err(wrong("region requires up to 32 ASCII letters, digits, spaces or hyphens".into()));
        }
        let mut about = Texts::read(own, name, module.about())?;
        // Two titles of one module: the second has its own name in addresses.
        let taken = |slug: &str| self.iter().any(|title| title.about.slug == slug);
        if taken(&about.slug) {
            let more = (2..).map(|number| format!("{name}-{number}"));
            about.slug = std::iter::once(name.to_owned()).chain(more).find(|slug| !taken(slug)).unwrap_or_default();
        }
        let title = Title {
            name: name.into(),
            label: own.text("label", &defaults.label).into(),
            key,
            realm: own.text("accounts", name).into(),
            services,
            players: usize::try_from(players).ok().filter(|&n| n >= 1).ok_or_else(|| wrong("players".into()))?,
            listed_players: match own.get("listed_players") {
                Some("" | "any") => None,
                Some(text) => Some(text.as_bytes().to_vec()),
                None => defaults.listed_players.map(|n| n.to_string().into_bytes()),
            },
            guests: own.get("guests").map(Into::into).or(defaults.guests).filter(|prefix| !prefix.is_empty()),
            gate: Gate::new(minimum, latest, &latest_file, newest_only),
            relay_sessions_per_ip,
            relay_rate: whole("relay_rate")?,
            relay_packets: whole("relay_packets")?,
            content,
            content_bytes: whole("content_bytes")?,
            region: region.into(),
            small_letters,
            releases: own.get("releases").map(Into::into).or(defaults.releases).filter(|url| !url.is_empty()),
            release_file: own.text("release_file", &defaults.release_file).into(),
            latest_file,
            outdated_news: own.text("outdated_news", &defaults.outdated_news).into(),
            cloud_bytes: own
                .get("cloud_bytes")
                .map(|_| own.number("cloud_bytes", 0))
                .transpose()?
                .map(|n| n.max(0) as u64)
                .or(defaults.cloud_bytes),
            cloud_ops: whole("cloud_ops")?.or(defaults.cloud_ops),
            board_results: whole("board_results")?.or(defaults.board_results),
            boards: Boards::read(own)?,
            scores: Scores::parse(own.text("score_boards", defaults.score_boards))
                .map_err(|part| wrong(format!("score_boards: {part}: not understood")))?,
            website: own.boolean("website", defaults.website)?,
            about,
            module,
        };
        self.by_name.insert(name.as_bytes().to_vec(), self.list.len());
        self.list.push(Arc::new(title));
        Ok(())
    }

    pub fn get(&self, name: &[u8]) -> Option<&Arc<Title>> {
        self.by_name.get(name).map(|&at| &self.list[at])
    }

    pub fn first(&self) -> &Arc<Title> {
        &self.list[0]
    }

    pub fn iter(&self) -> impl Iterator<Item = &Arc<Title>> {
        self.list.iter()
    }

    /// The guest prefixes of the titles that use the realm's accounts: nobody may take such a name.
    pub fn guest_prefixes(&self, realm: &str) -> Vec<String> {
        self.iter().filter(|title| title.realm == realm).filter_map(|title| title.guests.clone()).collect()
    }
}

const _: () = assert!(op::MODULE == 128);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::versions::Verdict;

    fn read(text: &str) -> Result<Titles> {
        Titles::read(&Ini::parse(text).unwrap())
    }

    #[test]
    fn a_title_can_require_the_newest_release_and_have_its_own_relay_budget() {
        let titles = read(
            "[title:rerun]\nkey=test\nplayers=64\nrelay_sessions_per_ip=64\nrelay_rate=9\nupdate_minutes=0\nlatest=1.5\n\
                           [title:other]\nkey=test\nlatest=1.5\n",
        )
        .unwrap();
        let title = titles.get(b"rerun").unwrap();
        assert_eq!((title.players, title.relay_sessions_per_ip), (64, Some(64)));
        assert_eq!((title.relay_rate, title.relay_packets), (Some(9), None));
        assert_eq!(title.gate.needed(0), Version([1, 5, 0, 0]));
        assert_eq!(title.gate.judge(Some("1.4.9"), 0).verdict, Verdict::Refused);
        assert_eq!(title.gate.judge(Some("1.5"), 0).verdict, Verdict::Current);
        assert_eq!(title.gate.judge(None, 0).verdict, Verdict::Refused);
        let other = titles.get(b"other").unwrap();
        assert_eq!(other.relay_sessions_per_ip, None);
        assert_eq!(other.gate.judge(Some("1.4.9"), 0).verdict, Verdict::Outdated);
        assert!(read("[title:bad]\nkey=test\nrelay_sessions_per_ip=-1").is_err());
        assert!(read("[title:bad]\nkey=test\nregion=bad/region").is_err());
        assert!(read("[title:bad]\nkey=test\nregion=123456789012345678901234567890123").is_err());
    }

    #[test]
    fn the_first_servers_configuration() {
        let titles = read("[games]\nfswps2pal=WSFSW1\n[versions]\nminimum=0.2\n[update]\nlatest_file=/x/latest.json\n");
        let titles = titles.unwrap();
        let title = titles.get(b"fswps2pal").unwrap();
        assert_eq!((title.key.as_slice(), title.realm.as_str()), (b"WSFSW1".as_slice(), "fswps2pal"));
        assert_eq!((title.services, title.players, title.label.as_str()), (Services::ALL, 2, "Full Spectrum Warrior"));
        assert_eq!(title.gate.minimum, Version([0, 2, 0, 0]));
        assert_eq!((title.latest_file.as_str(), title.lobby().as_str()), ("/x/latest.json", "#GSP!fswps2pal"));
        assert!(titles.get(b"other").is_none());
        assert_eq!(titles.guest_prefixes("fswps2pal"), ["fswps2"]);
    }

    #[test]
    fn a_new_title_is_a_section() {
        let titles = read(
            "[games]\nfswps2pal=WSFSW1\n[update]\nlatest_file=/x/latest.json\n\
             [title:fsw2]\nlabel=Ten Hammers\nkey=WSFSW2\naccounts=fswps2pal\nplayers=4\nlisted_players=any\n\
             [title:tool]\nservices=accounts, cloud\ncloud_bytes=1000\n\
             boards=1\nboard_columns=points 0-9\n",
        )
        .unwrap();
        let second = titles.get(b"fsw2").unwrap();
        assert!(!second.is_home() && second.services.relay && second.listed_players.is_none());
        assert_eq!((second.players, second.latest_file.as_str()), (4, "/x/latest-fsw2.json"));
        let tool = titles.get(b"tool").unwrap();
        assert!(tool.is_home() && tool.services.cloud && !tool.services.chat && tool.cloud_bytes == Some(1000));
        // No word in `services` turns leaderboards on: a release from before them would not start with it.
        assert!(tool.boards.is_some() && second.boards.is_none());
    }

    #[test]
    fn who_wants_the_newest_release_only() {
        let titles = read(
            "[games]\nfswps2pal=WSFSW1\n[title:fswth]\nkey=WSFTH1\naccounts=fswps2pal\nupdate_minutes=0.5\n\
             [title:other]\nkey=x\n[title:strict]\nkey=x\nnewest_only=1\nrelease_file=done.json\n",
        )
        .unwrap();
        let of = |name: &str| {
            let title = titles.get(name.as_bytes()).unwrap();
            (title.gate.newest_only.map(|demand| demand.grace), title.release_file.as_str())
        };
        assert_eq!(of("fswps2pal"), (Some(3600), "FSWLauncher-update.json"));
        assert_eq!(of("fswth"), (Some(30), "FSWLauncher-update.json"));
        assert_eq!((of("other"), of("strict")), ((None, ""), (Some(3600), "done.json")));
        let (first, second) = (titles.get(b"fswps2pal").unwrap(), titles.get(b"fswth").unwrap());
        assert!(second.players == 8 && second.listed_players.is_none() && first.releases == second.releases);
    }

    #[test]
    fn what_an_older_game_reads() {
        let titles = read("[games]\nfswps2pal=WSFSW1\n").unwrap();
        let line = |newest: Option<&str>, left| {
            let judged = Judged { verdict: Verdict::Outdated, newest: newest.and_then(Version::parse), left };
            titles.first().notice(&judged).unwrap_or_default()
        };
        assert_eq!(line(Some("0.5.1"), None), "");
        assert_eq!(
            line(Some("0.5.1"), Some(2761)),
            "Version 0.5.1 is out. Update within 47 minutes to keep playing online."
        );
        assert_eq!(
            line(Some("0.5.1"), Some(60)),
            "Version 0.5.1 is out. Update within 1 minute to keep playing online."
        );
        assert_eq!(line(Some("0.5.1"), Some(0)), "Version 0.5.1 is out. Update the game to play online.");
        assert!(line(None, Some(0)).starts_with("This version of Full Spectrum Warrior is too old"));
    }

    #[test]
    fn mistakes_are_named() {
        for text in [
            "",
            "[games]\n",
            "[games]\nBAD-NAME=x\n",
            "[title:a]\nservices=chat\n",
            "[title:a]\nkey=x\nservices=chatter\n",
            "[title:a]\nkey=x\nservices=boards\n",
            "[title:a]\nkey=x\nmodule=nothing\n",
            "[title:a]\nkey=x\ncontent=all\n",
            "[title:a]\nkey=x\ncontent_bytes=-1\n",
            "[title:a]\nkey=x\naccounts=b\n",
            "[title:a]\nkey=x\nminimum=new\n",
            "[title:a]\nkey=x\nplayers=0\n",
            "[title:a]\nkey=x\nnewest_only=maybe\n",
            "[title:a]\nkey=x\nupdate_minutes=soon\n",
        ] {
            assert!(read(text).is_err(), "{text:?}");
        }
    }

    #[test]
    fn every_title_has_an_address_and_a_picture_if_it_wants_one() {
        let folder = tempfile::tempdir().unwrap();
        let file = |name: &str, bytes: &[u8]| {
            std::fs::write(folder.path().join(name), bytes).unwrap();
            folder.path().join(name).display().to_string()
        };
        let good = file("good.png", b"\x89PNG\r\n\x1a\nand more");
        let titles = read(&format!(
            "[title:test]\nkey=x\nmodule=rerun\n[title:rerun]\nkey=x\nproject=Mine\n[title:again]\nkey=x\nmodule=rerun\n\
             icon={good}\n[title:plain]\nkey=x\n[games]\nfswps2pal=x\nfswth=x\n"
        ))
        .unwrap();
        let of = |name: &str| &titles.get(name.as_bytes()).unwrap().about;
        assert_eq!(
            ["test", "rerun", "again", "plain"].map(|name| of(name).slug.as_str()),
            ["rerun", "rerun-2", "again", "plain"]
        );
        assert_eq!(
            ["test", "rerun", "plain", "fswth"].map(|name| of(name).project.as_str()),
            ["ReRun", "Mine", "", "FSWLauncher"]
        );
        for name in ["test", "fswps2pal", "fswth"] {
            assert!(of(name).icon.starts_with(b"\x89PNG") && of(name).pictures.len() == 8, "{name}");
        }
        assert!(of("plain").icon.is_empty() && of("again").icon.ends_with(b"and more"));
        assert_eq!((of("test").logo, of("again").logo), (None, None), "square, and no picture at all");
        assert_eq!(wide(include_bytes!("../../static/games/thiefrush.png")), Some((400, 206)));
        assert_ne!(of("test").pictures, of("again").pictures, "other pictures, another address");
        for (_, _, make) in MODULES {
            let module = make();
            assert!(module.about().achievements.iter().all(|one| one.id != "icon"));
        }
        let text = file("text.png", b"<svg>");
        let large = file("large.png", &[0x89; 600 * 1024]);
        for bad in [&text, &large, "/dev/zero", "/no/such/file", "/"] {
            assert!(read(&format!("[title:a]\nkey=x\nicon={bad}\n")).is_err(), "{bad}");
        }
    }

    #[test]
    fn room_names() {
        let generic = generic::Generic;
        assert!(generic.room("!Table_7") && !generic.room("") && !generic.room("!") && !generic.room("!a b"));
        let fsw = fsw::FullSpectrumWarrior;
        assert!(fsw.room("!MqJ1h4N9cM") && !fsw.room("!MqJ1h4N9c") && !fsw.room("!XqJ1h4N9cM"));
    }
}
