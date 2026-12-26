// SPDX-License-Identifier: MIT
//! The titles' release lists. Every pass looks at them, and a pass that waits for a restart goes on looking. What
//! was found stands in each title's `latest_file`, where the running server sees it.
//!
//! `titles.json` keeps the lists with their ETags, and when each release was first seen: the time that older games
//! still have (`newest_only`) begins there. A list that cannot be read changes nothing.

use crate::Result;
use crate::core::clock;
use crate::core::versions::Version;
use crate::titles::{Title, Titles};
use crate::update::feed;
use crate::update::run::{State, publish, say};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::time::Duration;

/// Between two looks of a pass that takes longer.
const EVERY: Duration = Duration::from_secs(600);

/// Looks at once, and again now and then until `work` is done.
pub fn watch<T>(titles: &Titles, folder: &Path, work: impl FnOnce() -> T) -> T {
    let look = || {
        if let Err(error) = look(titles, folder, clock::unix()) {
            say(&format!("the titles' releases could not be noted: {error}"));
        }
    };
    look();
    std::thread::scope(|threads| {
        let (done, over) = channel::<()>();
        threads.spawn(move || {
            while over.recv_timeout(EVERY) == Err(RecvTimeoutError::Timeout) {
                look();
            }
        });
        let result = work();
        drop(done);
        result
    })
}

fn look(titles: &Titles, folder: &Path, now: i64) -> Result<()> {
    let mut state = State::load(folder.join("titles.json"));
    let mut looked: Vec<&str> = Vec::new();
    for title in titles.iter() {
        let (Some(url), false) = (title.releases.as_deref(), title.latest_file.is_empty()) else { continue };
        if !looked.contains(&url) {
            looked.push(url);
            if let Err(error) = read(url, state.table("lists")) {
                say(&format!("release list of {} unavailable: {error}", title.name));
            }
        }
        // Known from an earlier look when this one failed.
        let Some(files) = state.table("lists").get(url).and_then(|list| list.get("releases")?.as_object()).cloned()
        else {
            continue;
        };
        note(title, &files, state.table("seen"), now);
        let seen = state.table("seen").get(&title.name).and_then(Value::as_object).cloned().unwrap_or_default();
        publish(Path::new(&title.latest_file), &found(&seen, now).to_string())?;
    }
    state.table("lists").retain(|url, _| looked.contains(&url.as_str()));
    state.table("seen").retain(|name, _| titles.get(name.as_bytes()).is_some());
    state.save()
}

/// Reads one list into the table, as `{"etag": .., "releases": {VERSION: [FILE, ..]}}`.
fn read(url: &str, lists: &mut Map<String, Value>) -> Result<()> {
    let known = lists.get(url).filter(|list| list.get("releases").is_some_and(Value::is_object));
    let etag = known.and_then(|list| list.get("etag")?.as_str()).unwrap_or_default();
    let Some((data, etag)) = feed::fetch_changed(url, 4 << 20, 60, etag)? else { return Ok(()) };
    let mut releases = Map::new();
    for entry in feed::releases(&data)? {
        let files: Vec<String> = entry.files.into_iter().map(|(name, _)| name).collect();
        releases.insert(entry.version.to_string(), files.into());
    }
    lists.insert(url.into(), json!({ "etag": etag, "releases": releases }));
    Ok(())
}

/// Keeps when each release that counts for the title was first seen; one that was taken back is forgotten.
fn note(title: &Title, releases: &Map<String, Value>, seen: &mut Map<String, Value>, now: i64) {
    let before = seen.get(&title.name).and_then(Value::as_object).cloned().unwrap_or_default();
    let counts = |files: &Value| {
        let mut files = files.as_array().into_iter().flatten();
        title.release_file.is_empty() || files.any(|file| file.as_str() == Some(&title.release_file))
    };
    let mut after = Map::new();
    for (version, _) in releases.iter().filter(|(_, files)| counts(files)) {
        let since = before.get(version).and_then(Value::as_i64).map_or(now, |since| since.min(now));
        after.insert(version.clone(), since.into());
    }
    for version in after.keys().filter(|version| !before.contains_key(*version)) {
        say(&format!("{}: release {version} is out", title.name));
    }
    for version in before.keys().filter(|version| !after.contains_key(*version)) {
        say(&format!("{}: release {version} is gone", title.name));
    }
    seen.insert(title.name.clone(), after.into());
}

/// What the server reads.
fn found(seen: &Map<String, Value>, now: i64) -> Value {
    let releases: Vec<Value> =
        seen.iter().map(|(version, since)| json!({ "version": version, "since": since })).collect();
    let latest = newest(seen).map(|version| version.to_string());
    json!({ "latest": latest, "tag": "", "checked": now, "releases": releases })
}

fn newest(seen: &Map<String, Value>) -> Option<Version> {
    seen.keys().filter_map(|version| Version::parse(version)).max()
}

/// The newest release of every title that is looked after, for `--check-only`.
pub fn newest_known(folder: &Path) -> Vec<(String, String)> {
    let mut state = State::load(folder.join("titles.json"));
    let shown = |seen: &Value| newest(seen.as_object()?).map(|version| version.to_string());
    let seen = state.table("seen").iter();
    seen.map(|(title, seen)| (title.clone(), shown(seen).unwrap_or_else(|| "none".into()))).collect()
}
