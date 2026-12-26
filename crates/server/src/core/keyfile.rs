// SPDX-License-Identifier: MIT
//! The server's static X25519 key: 32 bytes in a file. Clients pin its public half, so losing it locks every
//! player out until they update; it is written once, completely, before anything uses it.

use crate::core::random;
use crate::{Error, Result};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;
use zeroize::Zeroizing;

pub type Secret = Zeroizing<[u8; 32]>;

/// Reads the key.
pub fn read(path: &Path) -> Result<Secret> {
    let bytes = Zeroizing::new(
        std::fs::read(path)
            .map_err(|error| Error::Config(format!("Cannot read the account key {}: {error}", path.display())))?,
    );
    let key: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| Error::Config(format!("{} is not a 32-byte X25519 key", path.display())))?;
    Ok(Zeroizing::new(key))
}

/// Reads the key, or creates it on the first start.
pub fn load(path: &Path) -> Result<Secret> {
    match std::fs::exists(path) {
        Ok(false) => create(path)?,
        Ok(true) => {}
        Err(error) => return Err(Error::Config(format!("Cannot look for {}: {error}", path.display()))),
    }
    read(path)
}

fn create(path: &Path) -> Result<()> {
    let folder = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".new");
    let secret = Zeroizing::new(random::bytes::<32>());
    let _ = std::fs::remove_file(&temporary); // left by a start that was cut off
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
    file.write_all(&*secret)?;
    file.sync_all()?;
    // A link, not a rename: it fails instead of replacing a key that appeared meanwhile.
    std::fs::hard_link(&temporary, path)?;
    std::fs::remove_file(&temporary)?;
    File::open(folder)?.sync_all()?;
    log::info!("created the account key {}", path.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn created_once_and_kept() {
        let work = tempfile::tempdir().unwrap();
        let path = work.path().join("account.key");
        assert!(read(&path).is_err());
        std::fs::write(work.path().join("account.key.new"), b"cut off").unwrap();
        let first = load(&path).unwrap();
        assert_eq!(*load(&path).unwrap(), *first);
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 1);
        std::fs::write(&path, b"short").unwrap();
        assert!(load(&path).is_err());
    }
}
