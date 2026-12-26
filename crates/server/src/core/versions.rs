// SPDX-License-Identifier: MIT
//! Game versions: the check at sign-in and the announced restart.
//!
//! A game sends its version and platform when it signs in or asks for the news. Older than the title's minimum: it
//! is refused and told to update. Older than the newest release: it plays and hears of the newer one. A build from
//! before the check sends nothing and counts as version 0.

use crate::lock;
use serde_json::Value;
use std::path::PathBuf;
use std::sync::Mutex;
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

impl<T: Copy> Watched<T> {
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
            Some((seen, value)) if *seen == stamp => *value,
            _ => {
                let text = std::fs::read_to_string(&self.path).unwrap_or_default();
                let value = serde_json::from_str(&text).ok().as_ref().and_then(&read);
                *state = Some((stamp, value));
                value
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    Current,
    /// Allowed, but there is a newer release.
    Outdated,
    /// Older than the minimum.
    Refused,
}

/// The version check of one title.
pub struct Gate {
    pub minimum: Version,
    fixed_latest: Option<Version>,
    feed: Option<Watched<Version>>,
}

impl Gate {
    /// `latest`: the newest release set by hand; `latest_file`: the updater's `{"latest": "X.Y.Z"}` otherwise.
    pub fn new(minimum: Version, latest: Option<Version>, latest_file: &str) -> Self {
        Self { minimum, fixed_latest: latest, feed: Watched::new(latest_file) }
    }

    /// The newest release, if known.
    pub fn latest(&self) -> Option<Version> {
        let read = |value: &Value| value.get("latest")?.as_str().and_then(Version::parse);
        self.fixed_latest.or_else(|| self.feed.as_ref()?.get(read))
    }

    /// `version`: what the game sent, or `None` when it sent nothing.
    pub fn check(&self, version: Option<&str>) -> Verdict {
        let version = match version {
            Some(text) => Version::parse(text),
            None => Some(Version::default()),
        };
        match version {
            None => Verdict::Refused,
            Some(version) if version < self.minimum => Verdict::Refused,
            Some(version) if self.latest().is_some_and(|latest| version < latest) => Verdict::Outdated,
            Some(_) => Verdict::Current,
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
        let gate = Gate::new(v("0.2"), None, path.to_str().unwrap());
        assert_eq!(gate.latest(), None);
        assert_eq!(gate.check(Some("0.1.9")), Verdict::Refused);
        assert_eq!(gate.check(None), Verdict::Refused);
        assert_eq!(gate.check(Some("nonsense")), Verdict::Refused);
        assert_eq!(gate.check(Some("0.2.0")), Verdict::Current);
        std::fs::write(&path, r#"{"latest": "0.4.1"}"#).unwrap();
        assert_eq!(gate.check(Some("0.2.0")), Verdict::Outdated);
        assert_eq!(gate.check(Some("0.5.0")), Verdict::Current);
        std::fs::write(&path, "damaged").unwrap();
        assert_eq!(gate.latest(), None);
        assert_eq!(Gate::new(v("0"), None, "").check(None), Verdict::Current);
        assert_eq!(Gate::new(v("0"), Some(v("1")), "").check(None), Verdict::Outdated);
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
