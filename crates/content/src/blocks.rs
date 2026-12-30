// SPDX-License-Identifier: MIT
//! What an administrator blocked: hashes (of a pack, a file or a piece) and accounts, which may offer nothing. A text
//! file, one entry on a line: `hash HEX REASON` or `account NUMBER REASON`. The running server reads it again when
//! it changes.

use std::collections::HashSet;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use warriorspy::core::random::{hex, unhex};
use warriorspy::{Error, Result};
use warriorspy_proto::content::Hash;

/// What an entry or an order is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subject {
    Hash(Hash),
    Account(u64),
}

impl Subject {
    /// 64 hexadecimal digits are a hash, a shorter number is an account.
    pub fn parse(text: &str) -> Result<Self> {
        if let Some(hash) = unhex(text).and_then(|bytes| bytes.try_into().ok()) {
            return Ok(Self::Hash(hash));
        }
        let account = text.parse().ok().filter(|&account| account > 0);
        account.map(Self::Account).ok_or_else(|| Error::Config(format!("{text}: neither a hash nor an account")))
    }

    pub fn line(&self) -> String {
        match self {
            Self::Hash(hash) => format!("hash {}", hex(hash)),
            Self::Account(account) => format!("account {account}"),
        }
    }

    fn of_line(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let (kind, value) = (words.next()?, words.next()?);
        let subject = Self::parse(value).ok()?;
        (kind == subject.line().split(' ').next()?).then_some(subject)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Blocks {
    pub hashes: HashSet<Hash>,
    pub accounts: HashSet<u64>,
}

/// The file as it is. The folder belongs to the service's user, whom root must not trust: a link there is an error, or
/// root would copy whatever it leads to into a file for everybody.
pub fn text(path: &Path) -> io::Result<String> {
    let links = rustix::fs::OFlags::NOFOLLOW.bits().cast_signed();
    match OpenOptions::new().read(true).custom_flags(links).open(path) {
        Ok(file) => io::read_to_string(file),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error),
    }
}

impl Blocks {
    pub fn read(path: &Path) -> io::Result<Self> {
        let mut out = Self::default();
        for line in text(path)?.lines().filter(|line| !line.trim().is_empty() && !line.starts_with('#')) {
            match Subject::of_line(line) {
                Some(Subject::Hash(hash)) => _ = out.hashes.insert(hash),
                Some(Subject::Account(account)) => _ = out.accounts.insert(account),
                None => log::warn!("{}: skipped a line that is no entry", path.display()),
            }
        }
        Ok(out)
    }
}

/// Adds an entry or, without a reason, takes it out; whether that changed anything.
pub fn change(path: &Path, subject: Subject, reason: Option<&str>) -> Result<bool> {
    let old = text(path)?;
    let is_other = |line: &&str| Subject::of_line(line) != Some(subject);
    let mut lines: Vec<String> = old.lines().filter(is_other).map(Into::into).collect();
    let known = lines.len() != old.lines().count();
    if let Some(reason) = reason {
        let reason: String = reason.chars().filter(|c| !c.is_control()).collect();
        lines.push(format!("{} {reason}", subject.line()).trim_end().into());
    }
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    // The folder belongs to the service's user, whom root must not trust: never through a link that waits there.
    if let Err(error) = std::fs::remove_file(&temporary)
        && error.kind() != io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o644).open(&temporary)?;
    file.write_all(lines.iter().map(|line| format!("{line}\n")).collect::<String>().as_bytes())?;
    std::fs::rename(&temporary, path)?;
    Ok(known != reason.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_come_and_go() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("blocked");
        assert_eq!(Blocks::read(&path).unwrap(), Blocks::default());
        let hash = Subject::parse(&"0c".repeat(32)).unwrap();
        assert!(change(&path, hash, Some("asked for by\nits author")).unwrap());
        assert!(!change(&path, hash, Some("again")).unwrap());
        assert!(change(&path, Subject::Account(7), Some("")).unwrap());
        std::fs::write(&path, format!("# by hand\n{}nonsense\n", std::fs::read_to_string(&path).unwrap())).unwrap();
        let blocks = Blocks::read(&path).unwrap();
        assert_eq!((blocks.hashes, blocks.accounts), (HashSet::from([[12; 32]]), HashSet::from([7])));
        assert!(change(&path, hash, None).unwrap() && !change(&path, hash, None).unwrap());
        assert!(Blocks::read(&path).unwrap().hashes.is_empty());
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("# by hand\n"));
        let secret = folder.path().join("secret");
        std::fs::write(&secret, "for root only\n").unwrap();
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(&secret, &path).unwrap();
        assert!(change(&path, hash, Some("")).is_err() && Blocks::read(&path).is_err());
        assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 2, "no copy of it");
        for wrong in ["", "0", "-1", "abc", "zz"] {
            assert!(Subject::parse(wrong).is_err(), "{wrong}");
        }
    }
}
