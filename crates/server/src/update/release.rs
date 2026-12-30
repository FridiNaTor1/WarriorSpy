// SPDX-License-Identifier: MIT
//! The release archive `warriorspy-server-VERSION.tar.gz`: one folder with the programs (`bin/warriorspy-ARCH`,
//! `bin/warriorspy-content-ARCH`), an installer for each, the systemd units, the documents and `VERSION` (JSON).

use crate::core::random;
use crate::core::versions::Version;
use crate::update::signature::{self, RELEASE_KEYS};
use crate::{Error, Result, VERSION};
use ed25519_dalek::SigningKey;
use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use zeroize::Zeroizing;

/// The largest archive a server downloads (the first server's updater has the same limit).
pub const MAX_ARCHIVE: usize = 32 << 20;
/// The most an archive may unpack to.
const MAX_UNPACKED: u64 = 256 << 20;

/// What a release holds besides the programs: the path in the archive, the path in the sources, executable or not.
const FILES: [(&str, &str, bool); 19] = [
    ("CONTENT.md", "docs/CONTENT.md", false),
    ("DEPLOY.md", "docs/DEPLOY.md", false),
    ("LICENSE", "LICENSE", false),
    ("README.md", "README.md", false),
    ("THIRD-PARTY.md", "docs/THIRD-PARTY.md", false),
    ("content.example.ini", "deploy/content.example.ini", false),
    ("install-content.sh", "deploy/install-content.sh", true),
    ("install.sh", "deploy/install.sh", true),
    ("server.example.ini", "deploy/server.example.ini", false),
    ("warriorspy-content-health.service", "deploy/warriorspy-content-health.service", false),
    ("warriorspy-content-health.timer", "deploy/warriorspy-content-health.timer", false),
    ("warriorspy-content-update.service", "deploy/warriorspy-content-update.service", false),
    ("warriorspy-content-update.timer", "deploy/warriorspy-content-update.timer", false),
    ("warriorspy-content.service", "deploy/warriorspy-content.service", false),
    ("warriorspy-health.service", "deploy/warriorspy-health.service", false),
    ("warriorspy-health.timer", "deploy/warriorspy-health.timer", false),
    ("warriorspy-update.service", "deploy/warriorspy-update.service", false),
    ("warriorspy-update.timer", "deploy/warriorspy-update.timer", false),
    ("warriorspy.service", "deploy/warriorspy.service", false),
];

pub fn folder_name(version: &str) -> String {
    format!("warriorspy-server-{version}")
}

pub fn archive_name(version: &str) -> String {
    format!("{}.tar.gz", folder_name(version))
}

/// The version in an archive's name.
pub fn archive_version(name: &str) -> Option<&str> {
    let version = name.strip_prefix("warriorspy-server-")?.strip_suffix(".tar.gz")?;
    is_version(version).then_some(version)
}

fn is_version(text: &str) -> bool {
    (1..=32).contains(&text.len())
        && text.bytes().all(|c| c.is_ascii_alphanumeric() || b".+-".contains(&c))
        && Version::parse(text).is_some()
}

/// What `VERSION` says.
#[derive(Debug, PartialEq, Eq)]
pub struct Manifest {
    /// The version in the archive's name.
    pub version: String,
    /// The server's own version, when the archive is numbered as another project's release.
    pub server: Option<String>,
    /// It mends something that cannot wait for running games.
    pub urgent: bool,
}

impl Manifest {
    pub fn read(folder: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(folder.join("VERSION"))?;
        let value: Value = serde_json::from_str(&text).map_err(|_| Error::Damaged("VERSION is not JSON"))?;
        let field = |name: &str| value.get(name).and_then(Value::as_str).map(str::to_owned);
        let version = field("version").ok_or(Error::Damaged("VERSION names no version"))?;
        let urgent = value.get("urgent").and_then(Value::as_bool).unwrap_or(false);
        Ok(Self { version, server: field("server"), urgent })
    }
}

/// The server version installed in a release folder, if it says so.
pub fn installed_version(folder: &Path) -> Option<Version> {
    let manifest = Manifest::read(folder).ok()?;
    Version::parse(manifest.server.as_deref().unwrap_or(&manifest.version))
}

/// What goes into an archive.
pub struct Contents<'a> {
    /// The archive's version.
    pub version: &'a str,
    pub commit: &'a str,
    pub urgent: bool,
    /// The repository.
    pub sources: &'a Path,
    /// Architecture (`x86_64`, `aarch64`) and program; `content-x86_64`: the content server's.
    pub programs: &'a [(String, PathBuf)],
}

/// The archive's bytes: the same for the same input (fixed times, owners and order).
pub fn build(contents: &Contents<'_>) -> Result<Vec<u8>> {
    let version = contents.version;
    if !is_version(version) {
        return Err(Error::Config(format!("Not a release version: {version}")));
    }
    let mut manifest = serde_json::json!({ "version": version, "server": VERSION, "commit": contents.commit });
    if contents.urgent {
        manifest["urgent"] = Value::Bool(true);
    }
    let mut files = vec![("VERSION".to_owned(), format!("{manifest:#}\n").into_bytes(), false)];
    let read = |path: &Path| {
        std::fs::read(path).map_err(|error| Error::Config(format!("Cannot read {}: {error}", path.display())))
    };
    for (name, source, executable) in FILES {
        files.push((name.into(), read(&contents.sources.join(source))?, executable));
    }
    for (architecture, program) in contents.programs {
        files.push((format!("bin/warriorspy-{architecture}"), read(program)?, true));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut tar = tar::Builder::new(flate2::GzBuilder::new().mtime(0).write(Vec::new(), flate2::Compression::best()));
    for (name, data, executable) in files {
        let mut header = tar::Header::new_ustar();
        header.set_size(data.len() as u64);
        header.set_mode(if executable { 0o755 } else { 0o644 });
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        header.set_username("root")?;
        header.set_groupname("root")?;
        tar.append_data(&mut header, format!("{}/{name}", folder_name(version)), data.as_slice())?;
    }
    let archive = tar.into_inner()?.finish()?;
    if archive.len() > MAX_ARCHIVE {
        return Err(Error::Config(format!("The archive has {} bytes; servers take {MAX_ARCHIVE}.", archive.len())));
    }
    Ok(archive)
}

/// Unpacks an archive into `into`: only plain files and folders inside its one folder, whose path is returned.
pub fn unpack(archive: &[u8], into: &Path, version: &str) -> Result<PathBuf> {
    let top = folder_name(version);
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(archive).take(MAX_UNPACKED));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let plain = path.components().all(|part| matches!(part, Component::Normal(_)));
        if !plain || path.components().next().is_none_or(|first| first.as_os_str() != top.as_str()) {
            return Err(Error::Damaged("the archive has a file outside its folder"));
        }
        let target = into.join(&path);
        match entry.header().entry_type() {
            tar::EntryType::Directory => std::fs::create_dir_all(&target)?,
            tar::EntryType::Regular => {
                std::fs::create_dir_all(target.parent().unwrap_or(into))?;
                let mode = if entry.header().mode()? & 0o100 != 0 { 0o755 } else { 0o644 };
                let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&target)?;
                std::io::copy(&mut entry, &mut file)?;
                file.set_permissions(std::fs::Permissions::from_mode(mode))?;
            }
            _ => return Err(Error::Damaged("the archive has something other than files and folders")),
        }
    }
    let folder = into.join(top);
    if Manifest::read(&folder)?.version != version {
        return Err(Error::Damaged("VERSION names another version than the archive"));
    }
    Ok(folder)
}

/// The signing key from `WARRIORSPY_SIGNING_KEY` (64 hexadecimal digits) or the file named by
/// `WARRIORSPY_SIGNING_KEY_FILE`.
fn signing_key() -> Result<SigningKey> {
    let mut text = Zeroizing::new(std::env::var("WARRIORSPY_SIGNING_KEY").unwrap_or_default());
    if text.is_empty()
        && let Some(path) = std::env::var_os("WARRIORSPY_SIGNING_KEY_FILE")
    {
        text = Zeroizing::new(std::fs::read_to_string(path)?);
    }
    let bytes = random::unhex(text.trim()).map(Zeroizing::new);
    let secret = bytes.and_then(|bytes| <[u8; 32]>::try_from(bytes.as_slice()).ok()).map(Zeroizing::new);
    let secret = secret.ok_or_else(|| {
        Error::Config("Set WARRIORSPY_SIGNING_KEY (64 hexadecimal digits) or WARRIORSPY_SIGNING_KEY_FILE.".into())
    })?;
    Ok(SigningKey::from_bytes(&secret))
}

fn beside(archive: &Path, end: &str) -> PathBuf {
    let mut name = archive.as_os_str().to_owned();
    name.push(end);
    name.into()
}

/// Writes `NAME.sha256` and `NAME.sig` next to an archive; the public key that signed it.
pub fn sign(archive: &Path) -> Result<String> {
    let name = archive.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let version = archive_version(name)
        .ok_or_else(|| Error::Config(format!("{name} is not the name of a server release archive")))?;
    let (key, data) = (signing_key()?, std::fs::read(archive)?);
    std::fs::write(beside(archive, ".sha256"), format!("{}  {name}\n", signature::digest(&data)))?;
    std::fs::write(beside(archive, ".sig"), format!("{}\n", signature::sign(&key, name, version, &data)))?;
    let public = random::hex(&key.verifying_key().to_bytes());
    if !RELEASE_KEYS.contains(&public.as_str()) {
        eprintln!("warning: servers do not know the key {public} and will refuse this release");
    }
    Ok(public)
}

/// Checks an archive against the files next to it, with the keys servers know or `key`.
pub fn verify(archive: &Path, key: Option<&str>) -> Result<()> {
    let name = archive.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let version = archive_version(name)
        .ok_or_else(|| Error::Config(format!("{name} is not the name of a server release archive")))?;
    let keys: Vec<String> =
        key.map_or_else(|| RELEASE_KEYS.iter().map(|&key| key.into()).collect(), |key| vec![key.into()]);
    let read = |end: &str| std::fs::read_to_string(beside(archive, end));
    signature::verify(name, version, &std::fs::read(archive)?, &read(".sha256")?, &read(".sig")?, &keys)
        .map_err(|why| Error::Config(why.into()))
}

/// Makes a signing key (hexadecimal, readable by its owner only); its public key.
pub fn keygen(path: &Path) -> Result<String> {
    let secret = Zeroizing::new(random::bytes::<32>());
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?;
    writeln!(file, "{}", *Zeroizing::new(random::hex(&*secret)))?;
    file.sync_all()?;
    Ok(random::hex(&SigningKey::from_bytes(&secret).verifying_key().to_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(entries: &[(&str, tar::EntryType, &[u8])]) -> Vec<u8> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast()));
        for (name, kind, data) in entries {
            let mut header = tar::Header::new_ustar();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(*kind);
            // The library refuses unsafe names, so they are written directly.
            header.as_ustar_mut().unwrap().name[..name.len()].copy_from_slice(name.as_bytes());
            if *kind == tar::EntryType::Symlink {
                header.set_link_name("/etc/passwd").unwrap();
            }
            header.set_cksum();
            tar.append(&header, *data).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    #[test]
    fn unpacks_only_its_own_folder() {
        use tar::EntryType::{Regular, Symlink};
        let version = br#"{"version":"1.2.3","server":"1.0.0"}"#.as_slice();
        let good = ("warriorspy-server-1.2.3/VERSION", Regular, version);
        let into = tempfile::tempdir().unwrap();
        let folder = unpack(&packed(&[good]), into.path(), "1.2.3").unwrap();
        assert_eq!(installed_version(&folder), Version::parse("1.0.0"));
        for bad in [
            ("/etc/x", Regular, b"x".as_slice()),
            ("warriorspy-server-1.2.3/../x", Regular, b"x"),
            ("other/x", Regular, b"x"),
            ("warriorspy-server-1.2.3/link", Symlink, b""),
        ] {
            let into = tempfile::tempdir().unwrap();
            assert!(unpack(&packed(&[good, bad]), into.path(), "1.2.3").is_err(), "{}", bad.0);
        }
        let into = tempfile::tempdir().unwrap();
        let other = ("warriorspy-server-1.2.3/VERSION", Regular, br#"{"version":"1.2.4"}"#.as_slice());
        assert!(unpack(&packed(&[other]), into.path(), "1.2.3").is_err());
    }

    #[test]
    fn names() {
        assert_eq!(archive_version(&archive_name("1.0.0-rc1")), Some("1.0.0-rc1"));
        for name in ["warriorspy-server-.tar.gz", "warriorspy-server-x.tar.gz", "other-1.0.0.tar.gz"] {
            assert_eq!(archive_version(name), None, "{name}");
        }
    }
}
