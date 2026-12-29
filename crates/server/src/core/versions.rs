// SPDX-License-Identifier: MIT
//! Game versions: the check at sign-in and the announced restart.
//!
//! A game sends its version and platform when it signs in or asks for the news. Older than the title's minimum: it
//! is refused and told to update. Older than the newest release: it plays and hears of the newer one; with
//! `newest_only` it may do so for `update_minutes` after that release was first seen, and is refused then. A build
//! from before the check sends nothing and counts as version 0.

use crate::core::clock;
use crate::lock;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// Up to four numbers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub [u32; 4]);

impl Version {
    /// "0.3.1", also "v0.3.1" and "0.3.1-dev+abc"; `None` when it is no version.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let text = text.strip_prefix('v').unwrap_or(text);
        let (numbers, suffix) = text.split_at(text.find(['-', '+', '~']).unwrap_or(text.len()));
        if !suffix.bytes().all(|c| c.is_ascii_alphanumeric() || b".+~-".contains(&c)) {
            return None;
        }
        let mut out = [0; 4];
        for (at, part) in numbers.split('.').enumerate() {
            if !(1..=6).contains(&part.len()) || !part.bytes().all(|c| c.is_ascii_digit()) {
                return None;
            }
            *out.get_mut(at)? = part.parse().ok()?;
        }
        Some(Self(out))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c, d] = self.0;
        write!(f, "{a}.{b}.{c}")?;
        if d != 0 { write!(f, ".{d}") } else { Ok(()) }
    }
}

/// A small JSON file another process writes (the updater), read again when it changes.
struct Watched<T> {
    path: PathBuf,
    /// The file's time and size when it was read, and what it said.
    state: Mutex<Option<(Stamp, Option<T>)>>,
}

type Stamp = (SystemTime, u64);

impl<T: Clone> Watched<T> {
    fn new(path: &str) -> Option<Self> {
        (!path.is_empty()).then(|| Self { path: path.into(), state: Mutex::new(None) })
    }

    fn get(&self, read: impl Fn(&Value) -> Option<T>) -> Option<T> {
        let mut state = lock(&self.state);
        let Ok(stamp) = std::fs::metadata(&self.path).and_then(|meta| Ok((meta.modified()?, meta.len()))) else {
            *state = None;
            return None;
        };
        match &*state {
            Some((seen, value)) if *seen == stamp => value.clone(),
            _ => {
                let text = std::fs::read_to_string(&self.path).unwrap_or_default();
                let value = serde_json::from_str(&text).ok().as_ref().and_then(&read);
                *state = Some((stamp, value.clone()));
                value
            }
        }
    }
}

/// A release, and when the updater first saw it (Unix time).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub since: i64,
}

/// What the updater leaves for the server: `{"latest": "X.Y.Z", "releases": [{"version": "X.Y.Z", "since": TIME}]}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Known {
    pub latest: Option<Version>,
    /// None in the file of an updater from before `newest_only`.
    pub releases: Vec<Release>,
}

impl Known {
    fn read(value: &Value) -> Option<Self> {
        let version = |value: &Value, name: &str| value.get(name)?.as_str().and_then(Version::parse);
        let release =
            |entry: &Value| Some(Release { version: version(entry, "version")?, since: entry.get("since")?.as_i64()? });
        let releases = value.get("releases").and_then(Value::as_array);
        Some(Self {
            latest: version(value, "latest"),
            releases: releases.into_iter().flatten().filter_map(release).collect(),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Current,
    /// Allowed, but there is a newer release.
    Outdated,
    /// Older than what the title wants.
    Refused,
}

/// What the version check says to one game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Judged {
    pub verdict: Verdict,
    /// The newest release when it is newer than the game.
    pub newest: Option<Version>,
    /// Seconds until the game is refused, 0 when it is; `None` when it may go on.
    pub left: Option<u64>,
}

/// How a title is played by the newest release only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NewestOnly {
    /// Seconds that older games have after a release was first seen.
    pub grace: i64,
}

/// The version check of one title.
pub struct Gate {
    pub minimum: Version,
    pub newest_only: Option<NewestOnly>,
    fixed_latest: Option<Version>,
    feed: Option<Watched<Known>>,
    /// An administrator lets older versions play for now. The minimum counts all the same.
    older: AtomicBool,
}

impl Gate {
    /// `latest`: the newest release set by hand; `latest_file`: what the updater found otherwise.
    pub fn new(minimum: Version, latest: Option<Version>, latest_file: &str, newest_only: Option<NewestOnly>) -> Self {
        let feed = Watched::new(latest_file);
        Self { minimum, newest_only, fixed_latest: latest, feed, older: AtomicBool::default() }
    }

    fn known(&self) -> Known {
        self.feed.as_ref().and_then(|feed| feed.get(Known::read)).unwrap_or_default()
    }

    /// The newest release, if known.
    pub fn latest(&self) -> Option<Version> {
        self.fixed_latest.or_else(|| self.known().latest)
    }

    /// The newest release with the time it was first seen, when the updater said so.
    pub fn newest(&self) -> Option<Release> {
        self.known().releases.into_iter().max_by_key(|release| release.version)
    }

    /// The newest version was set by hand (`latest`).
    pub fn is_fixed(&self) -> bool {
        self.fixed_latest.is_some()
    }

    pub fn older_allowed(&self) -> bool {
        self.older.load(Ordering::Relaxed)
    }

    pub fn allow_older(&self, allow: bool) {
        self.older.store(allow, Ordering::Relaxed);
    }

    /// The releases that are demanded, each with the time from which on older games are refused. A newest version that
    /// was set by hand (`latest`) has no such time: it is demanded only where there is no time for the update.
    fn demands(&self) -> Vec<Release> {
        let Some(NewestOnly { grace }) = self.newest_only.filter(|_| !self.older_allowed()) else { return Vec::new() };
        if let Some(version) = self.fixed_latest {
            return if grace == 0 { vec![Release { version, since: 0 }] } else { Vec::new() };
        }
        let ends = |release: Release| Release { since: release.since.saturating_add(grace), ..release };
        self.known().releases.into_iter().map(ends).collect()
    }

    /// When games older than the newest release are refused, if they will be.
    pub fn refuses_from(&self) -> Option<i64> {
        self.demands().into_iter().max_by_key(|release| release.version).map(|release| release.since)
    }

    /// The oldest version that may play at this time.
    pub fn needed(&self, now: i64) -> Version {
        let due = self.demands().into_iter().filter(|release| release.since <= now).map(|release| release.version);
        due.fold(self.minimum, Version::max)
    }

    /// `version`: what the game sent, or `None` when it sent nothing.
    pub fn judge(&self, version: Option<&str>, now: i64) -> Judged {
        self.judge_version(version.map_or(Some(Version::default()), Version::parse), now)
    }

    /// The same for a version that was read already; `None`: it was none.
    pub fn judge_version(&self, version: Option<Version>, now: i64) -> Judged {
        let newest = self.latest();
        let Some(version) = version else { return Judged { verdict: Verdict::Refused, newest, left: Some(0) } };
        let newest = newest.filter(|&newest| version < newest);
        if version < self.needed(now) {
            return Judged { verdict: Verdict::Refused, newest, left: Some(0) };
        }
        let newer = self.demands().into_iter().filter(|release| version < release.version);
        let left = newer.map(|release| release.since.saturating_sub(now).unsigned_abs()).min();
        Judged { verdict: if newest.is_some() { Verdict::Outdated } else { Verdict::Current }, newest, left }
    }
}

/// For the log: what counts now.
impl std::fmt::Display for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let latest = self.latest().map_or("unknown".into(), |latest| latest.to_string());
        write!(f, "minimum {}, newest release {latest}", self.minimum)?;
        match self.refuses_from() {
            Some(0) => write!(f, ", older ones refused"),
            Some(from) => write!(f, ", older ones refused from {}", clock::stamp(from)),
            None if self.newest_only.is_none() || self.fixed_latest.is_some() => Ok(()),
            None if self.older_allowed() => write!(f, ", older ones allowed by an admin"),
            None => write!(f, ", older ones refused after an update time"),
        }
    }
}

/// What the updater says of a coming restart: `{"at": Unix time, "relays": false, "until": Unix time, "version": ""}`.
#[derive(Clone, Copy)]
struct Announced {
    /// When it is, once that is known.
    at: Option<f64>,
    /// Until when no new game may begin over the relay: the restart waits for those that run.
    closed_until: f64,
    version: Option<Version>,
}

/// The restart the updater announced.
pub struct Restart {
    path: String,
    file: Option<Watched<Announced>>,
}

/// The file that tells the updater not to wait any longer.
pub fn force_file(restart_file: &str) -> PathBuf {
    format!("{restart_file}.now").into()
}

impl Restart {
    /// An announcement this long past its time comes from an updater that died, and is ignored.
    const STALE: f64 = 900.0;

    pub fn new(path: &str) -> Self {
        Self { path: path.into(), file: Watched::new(path) }
    }

    fn announced(&self) -> Option<Announced> {
        self.file.as_ref()?.get(|value| {
            let number = |name: &str| value.get(name).and_then(Value::as_f64);
            let closed = value.get("relays").and_then(Value::as_bool) == Some(false);
            Some(Announced {
                at: number("at"),
                closed_until: number("until").filter(|_| closed).unwrap_or(0.0),
                version: value.get("version").and_then(Value::as_str).and_then(Version::parse),
            })
        })
    }

    /// Whether a game may begin over the relay.
    pub fn relays_open(&self, now: f64) -> bool {
        self.announced().is_none_or(|announced| now >= announced.closed_until)
    }

    /// Whether a restart is ahead, and for which release if for one.
    pub fn ahead(&self) -> Option<Option<Version>> {
        self.announced().map(|announced| announced.version)
    }

    /// Tells the updater not to wait any longer.
    pub fn force(&self) -> std::io::Result<()> {
        std::fs::write(force_file(&self.path), "")
    }

    /// Seconds until the restart (0 once due), or `None` when none is announced.
    pub fn seconds(&self, now: f64) -> Option<u64> {
        let at = self.announced()?.at?;
        (now <= at + Self::STALE).then(|| (at - now).max(0.0).ceil() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn parsing() {
        assert_eq!(v("0.3.1").0, [0, 3, 1, 0]);
        assert_eq!(v(" v1.2 ").0, [1, 2, 0, 0]);
        assert_eq!(v("0.3.1-dev+g1234"), v("0.3.1"));
        assert_eq!(v("2").0, [2, 0, 0, 0]);
        for text in ["", "abc", "1..2", "1.2.3.4.5", "1.2 3", "1.1234567", "1.2-é", "vv1", "1."] {
            assert_eq!(Version::parse(text), None, "{text:?}");
        }
        assert_eq!((v("0.3").to_string(), v("1.2.3.4").to_string()), ("0.3.0".into(), "1.2.3.4".into()));
        assert!(v("0.10.0") > v("0.9.9"));
    }

    #[test]
    fn gate() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("latest.json");
        let gate = Gate::new(v("0.2"), None, path.to_str().unwrap(), None);
        let check = |gate: &Gate, version| gate.judge(version, 1000).verdict;
        assert_eq!(gate.latest(), None);
        assert_eq!(check(&gate, Some("0.1.9")), Verdict::Refused);
        assert_eq!(check(&gate, None), Verdict::Refused);
        assert_eq!(check(&gate, Some("nonsense")), Verdict::Refused);
        assert_eq!(check(&gate, Some("0.2.0")), Verdict::Current);
        std::fs::write(&path, r#"{"latest": "0.4.1"}"#).unwrap();
        assert_eq!(check(&gate, Some("0.2.0")), Verdict::Outdated);
        assert_eq!(check(&gate, Some("0.5.0")), Verdict::Current);
        std::fs::write(&path, "damaged").unwrap();
        assert_eq!(gate.latest(), None);
        assert_eq!(check(&Gate::new(v("0"), None, "", None), None), Verdict::Current);
        assert_eq!(check(&Gate::new(v("0"), Some(v("1")), "", None), None), Verdict::Outdated);
    }

    #[test]
    fn only_the_newest_after_a_while() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("latest.json");
        let of = |minimum: &str| Gate::new(v(minimum), None, path.to_str().unwrap(), Some(NewestOnly { grace: 3600 }));
        let gate = of("0");
        let judged = |version: &str, now| {
            let judged = gate.judge(Some(version), now);
            (judged.verdict, judged.newest.map(|newest| newest.to_string()), judged.left)
        };
        // An updater from before this says nothing of times: nobody is refused.
        std::fs::write(&path, r#"{"latest": "0.5.1"}"#).unwrap();
        assert_eq!(judged("0.5.0", 1_000_000), (Verdict::Outdated, Some("0.5.1".into()), None));
        std::fs::write(
            &path,
            r#"{"latest": "0.5.2", "releases": [{"version": "0.5.2", "since": 12000},
                {"version": "0.5.1", "since": 10000}, {"version": "x"}, 7]}"#,
        )
        .unwrap();
        let newest = Some("0.5.2".to_owned());
        assert_eq!(judged("0.5.0", 12_000), (Verdict::Outdated, newest.clone(), Some(1600)));
        assert_eq!(judged("0.5.1", 12_000), (Verdict::Outdated, newest.clone(), Some(3600)));
        assert_eq!(judged("0.5.2", 99_999), (Verdict::Current, None, None));
        assert_eq!(judged("0.6.0-dev", 99_999), (Verdict::Current, None, None));
        assert_eq!((gate.needed(13_599), gate.needed(13_600)), (v("0"), v("0.5.1")));
        assert_eq!(judged("0.5.0", 13_600), (Verdict::Refused, newest.clone(), Some(0)));
        assert_eq!(judged("0.5.1+1a2b3c4d", 15_599), (Verdict::Outdated, newest.clone(), Some(1)));
        assert_eq!(judged("0.5.1+1a2b3c4d", 15_600), (Verdict::Refused, newest.clone(), Some(0)));
        assert_eq!((gate.needed(15_600), gate.refuses_from()), (v("0.5.2"), Some(15_600)));
        // An administrator lets them play; the minimum still counts.
        gate.allow_older(true);
        assert_eq!(judged("0.1.0", 99_999), (Verdict::Outdated, newest, None));
        assert_eq!(gate.refuses_from(), None);
        let strict = of("0.6");
        strict.allow_older(true);
        assert_eq!(strict.judge(Some("0.5.2"), 99_999).left, Some(0));
        strict.allow_older(false);
        assert_eq!(strict.needed(99_999), v("0.6"));
        gate.allow_older(false);
        // The newest one was taken back.
        std::fs::write(&path, r#"{"latest": "0.5.1", "releases": [{"version": "0.5.1", "since": 10000}]}"#).unwrap();
        assert_eq!(judged("0.5.1", 99_999), (Verdict::Current, None, None));
        // A version set by hand is announced, no more, unless there is no time for the update.
        let fixed = |grace| {
            let gate = Gate::new(v("0"), Some(v("0.7")), path.to_str().unwrap(), Some(NewestOnly { grace }));
            let judged = gate.judge(Some("0.5"), 99_999);
            (judged.verdict, judged.left)
        };
        assert_eq!(fixed(3600), (Verdict::Outdated, None));
        assert_eq!(fixed(0), (Verdict::Refused, Some(0)));
    }

    #[test]
    fn restart() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("restart.json");
        let restart = Restart::new(path.to_str().unwrap());
        assert_eq!(restart.seconds(1000.0), None);
        std::fs::write(&path, r#"{"at": 1600, "version": "0.4.1"}"#).unwrap();
        assert_eq!((restart.seconds(1000.0), restart.seconds(1000.5)), (Some(600), Some(600)));
        assert_eq!((restart.seconds(1700.0), restart.seconds(2501.0)), (Some(0), None));
        assert!(restart.relays_open(1000.0) && restart.ahead() == Some(Some(v("0.4.1"))));
        std::fs::write(&path, r#"{"version": "a planned restart", "relays": false, "until": 1200}"#).unwrap();
        assert_eq!((restart.seconds(1000.0), restart.ahead()), (None, Some(None)));
        assert!(!restart.relays_open(1000.0) && restart.relays_open(1200.0));
        std::fs::remove_file(&path).unwrap();
        assert_eq!((restart.seconds(1000.0), restart.ahead()), (None, None));
        assert!(restart.relays_open(1000.0));
    }
}
