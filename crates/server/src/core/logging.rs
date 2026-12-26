// SPDX-License-Identifier: MIT
//! The log: standard error (the journal), an optional file with rotation and the newest lines in memory for the
//! admin panel. Lines are `2026-12-17 09:05:07,123 INFO message` in UTC.

use crate::core::clock;
use crate::core::ini::Section;
use crate::{Error, Result, lock};
use log::{Level, LevelFilter, Log, Metadata, Record};
use std::collections::{BTreeMap, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// One line for the admin panel.
#[derive(Clone, Debug)]
pub struct Line {
    pub unix: i64,
    pub level: &'static str,
    pub message: String,
}

const RECENT: usize = 2000;

struct Rotating {
    path: PathBuf,
    file: File,
    size: u64,
    limit: u64,
    keep: u64,
}

impl Rotating {
    fn open(path: &Path, limit: u64, keep: u64) -> std::io::Result<Self> {
        let file = OpenOptions::new().append(true).create(true).mode(0o600).open(path)?;
        let size = file.metadata()?.len();
        Ok(Self { path: path.into(), file, size, limit, keep })
    }

    fn numbered(&self, number: u64) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(format!(".{number}"));
        name.into()
    }

    fn rotate(&mut self) -> std::io::Result<()> {
        for number in (1..self.keep).rev() {
            let _ = std::fs::rename(self.numbered(number), self.numbered(number + 1));
        }
        std::fs::rename(&self.path, self.numbered(1))?;
        *self = Self::open(&self.path, self.limit, self.keep)?;
        Ok(())
    }

    fn write(&mut self, line: &str) {
        if self.limit > 0 && self.keep > 0 && self.size > 0 && self.size + line.len() as u64 >= self.limit {
            // When it cannot rotate (a full disk) the log goes on in the old file.
            let _ = self.rotate();
        }
        if self.file.write_all(line.as_bytes()).is_ok() {
            self.size += line.len() as u64;
        }
    }
}

struct Logger {
    file: Mutex<Option<Rotating>>,
    recent: Mutex<VecDeque<Line>>,
}

static LOGGER: Logger = Logger { file: Mutex::new(None), recent: Mutex::new(VecDeque::new()) };

fn level_name(level: Level) -> &'static str {
    match level {
        Level::Error => "ERROR",
        Level::Warn => "WARNING",
        Level::Info => "INFO",
        Level::Debug | Level::Trace => "DEBUG",
    }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // Only this server's own lines: a library's could name what a player sent.
        metadata.target().starts_with("warriorspy")
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let millis = clock::unix_millis();
        let level = level_name(record.level());
        // One line per message, whatever a client managed to put into it.
        let message: String = record.args().to_string().chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let line = format!("{} {level} {message}\n", clock::log_stamp(millis));
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
        if let Some(file) = lock(&self.file).as_mut() {
            file.write(&line);
        }
        let mut recent = lock(&self.recent);
        if recent.len() == RECENT {
            recent.pop_front();
        }
        recent.push_back(Line { unix: millis / 1000, level, message });
    }

    fn flush(&self) {}
}

/// Starts logging as `[server]` says (`log`, `log_bytes`, `log_files`, `log_level`).
pub fn start(server: &Section) -> Result<()> {
    let level = match server.text("log_level", "INFO").to_ascii_uppercase().as_str() {
        "DEBUG" => LevelFilter::Debug,
        "INFO" => LevelFilter::Info,
        "WARNING" | "WARN" => LevelFilter::Warn,
        "ERROR" | "CRITICAL" => LevelFilter::Error,
        other => return Err(Error::Config(format!("[server] log_level={other}: unknown level"))),
    };
    let path = server.text("log", "");
    if !path.is_empty() {
        let limit = server.number("log_bytes", 10 * 1024 * 1024)?.max(0) as u64;
        let keep = server.number("log_files", 5)?.max(0) as u64;
        let file = Rotating::open(Path::new(path), limit, keep)
            .map_err(|error| Error::Config(format!("Cannot write the log {path}: {error}")))?;
        *lock(&LOGGER.file) = Some(file);
    }
    let _ = log::set_logger(&LOGGER);
    log::set_max_level(level);
    Ok(())
}

/// How long an address that was named for a refusal is only counted.
const QUIET: Duration = Duration::from_secs(60);
/// The most addresses and reasons that are named within that time.
const NAMED: usize = 200;

/// Refused clients. A client that goes on would otherwise write the log full: the disk, and the older lines are gone.
#[derive(Default)]
struct Refusals {
    /// What was named, when, and how often it happened since.
    named: BTreeMap<(&'static str, &'static str, IpAddr), (Instant, u64)>,
    /// Refusals of addresses that had no room in the list.
    others: u64,
}

impl Refusals {
    /// The line to write, if any.
    fn add(&mut self, ip: IpAddr, what: &'static str, why: &'static str, now: Instant) -> Option<String> {
        if let Some((since, more)) = self.named.get_mut(&(what, why, ip)) {
            *more += 1;
            if now.duration_since(*since) < QUIET {
                return None;
            }
            let count = std::mem::replace(more, 0);
            *since = now;
            return Some(format!("{what} from {ip} refused: {why} ({count} times)"));
        }
        if self.named.len() >= NAMED {
            self.others += 1;
            return None;
        }
        self.named.insert((what, why, ip), (now, 0));
        Some(format!("{what} from {ip} refused: {why}"))
    }

    /// Forgets the addresses that were quiet; lines for what was only counted.
    fn tidy(&mut self, now: Instant) -> Vec<String> {
        let mut lines = Vec::new();
        self.named.retain(|(what, why, ip), (since, more)| {
            let over = now.duration_since(*since) >= QUIET;
            if over && *more > 0 {
                lines.push(format!("{what} from {ip} refused: {why} ({more} times)"));
            }
            !over
        });
        if self.others > 0 {
            lines.push(format!("clients of other addresses refused: {} times", std::mem::take(&mut self.others)));
        }
        lines
    }
}

static REFUSALS: Mutex<Refusals> = Mutex::new(Refusals { named: BTreeMap::new(), others: 0 });

/// A warning that a client was refused: at once the first time, then at most once a minute with their number.
pub fn refused(ip: IpAddr, what: &'static str, why: &'static str) {
    let line = lock(&REFUSALS).add(ip, what, why, Instant::now());
    if let Some(line) = line {
        log::warn!("{line}");
    }
}

/// Run with the status line.
pub fn tidy() {
    let lines = lock(&REFUSALS).tidy(Instant::now());
    lines.iter().for_each(|line| log::warn!("{line}"));
}

/// The newest lines, oldest first.
pub fn recent() -> Vec<Line> {
    lock(&LOGGER.recent).iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotates_and_keeps_the_newest_files() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("server.log");
        let mut log = Rotating::open(&path, 20, 2).unwrap();
        for number in 0..5 {
            log.write(&format!("line number {number}\n"));
        }
        let read = |name: &str| std::fs::read_to_string(work.path().join(name)).unwrap();
        assert_eq!(read("server.log"), "line number 4\n");
        assert_eq!(read("server.log.1"), "line number 3\n");
        assert_eq!(read("server.log.2"), "line number 2\n");
        assert!(!work.path().join("server.log.3").exists());
        // an existing file goes on where it was
        let mut log = Rotating::open(&path, 200, 2).unwrap();
        log.write("more\n");
        assert_eq!(read("server.log"), "line number 4\nmore\n");
    }

    #[test]
    fn refusals_are_named_once_and_counted() {
        let mut refusals = Refusals::default();
        let (one, start) = (IpAddr::from([10, 0, 0, 1]), Instant::now());
        let line = refusals.add(one, "connection", "connection limit", start).unwrap();
        assert_eq!(line, "connection from 10.0.0.1 refused: connection limit");
        assert!((0..99).all(|_| refusals.add(one, "connection", "connection limit", start).is_none()));
        assert!(refusals.add(one, "connection", "line rate", start).is_some(), "another reason");
        let later = start + QUIET;
        let line = refusals.add(one, "connection", "connection limit", later).unwrap();
        assert_eq!(line, "connection from 10.0.0.1 refused: connection limit (100 times)");
        assert!(refusals.add(one, "connection", "connection limit", later).is_none());
        let named = (0..=255).filter(|&n| refusals.add([10, 0, 1, n].into(), "x", "y", later).is_some()).count();
        assert_eq!(named, NAMED - 2);
        let lines = refusals.tidy(later + QUIET);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].ends_with("(1 times)") && lines[1].contains(": 58 times"), "{lines:?}");
        assert!(refusals.named.is_empty() && refusals.tidy(later).is_empty());
    }
}
