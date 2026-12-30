// SPDX-License-Identifier: MIT
//! The files of the content server. Everything is found by a hash; no name from a player becomes a path.
//!
//! ```text
//! pieces/AB/CDEF...   a piece, by its SHA-256; its time is when it was last of use
//! packs/ID            the description of a pack that some room uses
//! rooms/NUMBER        a room: a line `ID ACCOUNT` for each pack; its time is when a player was last there
//! usage               a line `DAY ACCOUNT UP DOWN` for each account that sent or got something today
//! blocked             what an administrator blocked, see `blocks.rs`
//! orders/             what an administrator wants done once, until it is
//! incoming/           pieces that are being written
//! ```

use std::collections::HashMap;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use warriorspy::core::random::{hex, unhex};
use warriorspy_proto::content::{self, Hash, PIECE};

pub type RoomId = [u8; 16];

/// A room as the disk has it: when it was last used, its packs and the accounts that offered them.
pub type RoomFile = (RoomId, i64, Vec<(Hash, u64)>);

pub struct Disk {
    root: PathBuf,
    next: AtomicU64,
}

/// A piece as it was found at the start.
pub struct Found {
    pub hash: Hash,
    pub size: u32,
    pub used: i64,
}

fn seconds(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs() as i64)
}

fn named<const N: usize>(name: &str) -> Option<[u8; N]> {
    unhex(name)?.try_into().ok()
}

/// The names in a folder.
fn list(folder: &Path) -> io::Result<Vec<String>> {
    let names = fs::read_dir(folder)?.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    Ok(names.collect())
}

fn touch(path: &Path, now: i64) {
    let time = UNIX_EPOCH + Duration::from_secs(now.max(0).unsigned_abs());
    // Only a hint for the clean-up: a disk that refuses it does not matter.
    let _ = File::options().append(true).open(path).and_then(|file| file.set_modified(time));
}

impl Disk {
    pub fn open(root: &Path) -> io::Result<Self> {
        let disk = Self { root: root.into(), next: AtomicU64::new(0) };
        let _ = fs::remove_dir_all(disk.path("incoming")); // left by a stop in the middle
        for folder in ["pieces", "packs", "rooms", "orders", "incoming"] {
            fs::create_dir_all(disk.path(folder))?;
        }
        Ok(disk)
    }

    /// Only to read what a running server has.
    pub fn look(root: &Path) -> Self {
        Self { root: root.into(), next: AtomicU64::new(0) }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn piece(&self, hash: &Hash) -> PathBuf {
        let name = hex(hash);
        self.root.join("pieces").join(&name[..2]).join(&name[2..])
    }

    /// Bytes that this program may still write on the disk.
    pub fn free(&self) -> io::Result<u64> {
        let known = rustix::fs::statvfs(&self.root)?;
        Ok(known.f_bavail * known.f_frsize)
    }

    /// Writes a file in one step: it is there completely or not at all.
    fn replace(&self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        let temporary = self.path("incoming").join(self.next.fetch_add(1, Ordering::Relaxed).to_string());
        let done = fs::write(&temporary, bytes).and_then(|()| fs::rename(&temporary, path));
        if done.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        done
    }

    pub fn pieces(&self) -> io::Result<Vec<Found>> {
        let mut out = Vec::new();
        for start in list(&self.path("pieces"))? {
            for rest in list(&self.path("pieces").join(&start)).unwrap_or_default() {
                let path = self.path("pieces").join(&start).join(&rest);
                let Ok(known) = fs::metadata(&path) else { continue };
                match named(&format!("{start}{rest}")) {
                    Some(hash) if known.is_file() && (1..=PIECE as u64).contains(&known.len()) => {
                        let used = known.modified().map_or(0, seconds);
                        out.push(Found { hash, size: known.len() as u32, used });
                    }
                    _ => {
                        let _ = fs::remove_file(&path); // cut off by a power failure
                    }
                }
            }
        }
        Ok(out)
    }

    pub fn write_piece(&self, hash: &Hash, bytes: &[u8]) -> io::Result<()> {
        let path = self.piece(hash);
        if let Some(folder) = path.parent().filter(|folder| !folder.exists()) {
            fs::create_dir_all(folder)?;
        }
        self.replace(&path, bytes)
    }

    /// A piece; with `check` it must also still have its hash.
    pub fn read_piece(&self, hash: &Hash, check: bool) -> io::Result<Vec<u8>> {
        let bytes = fs::read(self.piece(hash))?;
        if check && content::hash(&bytes) != *hash {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(bytes)
    }

    /// Removes a piece, unless what is there under its name has another size.
    pub fn remove_piece(&self, (hash, size): &(Hash, u32)) {
        let path = self.piece(hash);
        if fs::metadata(&path).is_ok_and(|known| known.len() == u64::from(*size)) {
            let _ = fs::remove_file(path);
        }
    }

    pub fn touch_piece(&self, hash: &Hash, now: i64) {
        touch(&self.piece(hash), now);
    }

    pub fn write_pack(&self, id: &Hash, text: &[u8]) -> io::Result<()> {
        self.replace(&self.path("packs").join(hex(id)), text)
    }

    pub fn read_pack(&self, id: &Hash) -> io::Result<Vec<u8>> {
        let text = fs::read(self.path("packs").join(hex(id)))?;
        if content::hash(&text) == *id { Ok(text) } else { Err(io::ErrorKind::InvalidData.into()) }
    }

    pub fn packs(&self) -> io::Result<Vec<Hash>> {
        Ok(list(&self.path("packs"))?.iter().filter_map(|name| named(name)).collect())
    }

    pub fn remove_pack(&self, id: &Hash) {
        let _ = fs::remove_file(self.path("packs").join(hex(id)));
    }

    /// The rooms with the time they were last used, and their packs with who offered them.
    pub fn rooms(&self) -> io::Result<Vec<RoomFile>> {
        let mut out = Vec::new();
        for name in list(&self.path("rooms"))? {
            let path = self.path("rooms").join(&name);
            let (Some(room), Ok(text), Ok(known)) = (named(&name), fs::read_to_string(&path), fs::metadata(&path))
            else {
                continue;
            };
            let packs = text.lines().filter_map(|line| {
                let (id, account) = line.split_once(' ')?;
                Some((named(id)?, account.parse().ok()?))
            });
            out.push((room, known.modified().map_or(0, seconds), packs.collect()));
        }
        Ok(out)
    }

    /// Writes down a room's packs; without any the room is forgotten.
    pub fn write_room(&self, room: &RoomId, packs: &[(Hash, u64)]) -> io::Result<()> {
        let path = self.path("rooms").join(hex(room));
        if packs.is_empty() {
            let _ = fs::remove_file(path);
            return Ok(());
        }
        let lines: String = packs.iter().map(|(id, account)| format!("{} {account}\n", hex(id))).collect();
        self.replace(&path, lines.as_bytes())
    }

    pub fn touch_room(&self, room: &RoomId, now: i64) {
        touch(&self.path("rooms").join(hex(room)), now);
    }

    pub fn usage(&self, day: i64) -> HashMap<u64, (u64, u64)> {
        let text = fs::read_to_string(self.path("usage")).unwrap_or_default();
        let read = |line: &str| {
            let numbers: Vec<u64> = line.split(' ').map(|word| word.parse().ok()).collect::<Option<_>>()?;
            let &[of, account, up, down] = numbers.as_slice() else { return None };
            (of == day.unsigned_abs()).then_some((account, (up, down)))
        };
        text.lines().filter_map(read).collect()
    }

    pub fn write_usage(&self, day: i64, usage: &HashMap<u64, (u64, u64)>) -> io::Result<()> {
        let lines: String =
            usage.iter().map(|(account, (up, down))| format!("{day} {account} {up} {down}\n")).collect();
        self.replace(&self.path("usage"), lines.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_written_is_found_again() {
        let folder = tempfile::tempdir().unwrap();
        let disk = Disk::open(folder.path()).unwrap();
        let (bytes, room) = (b"some bytes".as_slice(), [5; 16]);
        let hash = content::hash(bytes);
        disk.write_piece(&hash, bytes).unwrap();
        disk.touch_piece(&hash, 1_000_000);
        disk.write_room(&room, &[(hash, 42)]).unwrap();
        disk.write_usage(7, &HashMap::from([(42, (1, 2))])).unwrap();
        fs::write(disk.path("incoming/1"), "cut off").unwrap();
        fs::write(disk.path("pieces").join(&hex(&hash)[..2]).join("nonsense"), "x").unwrap();

        let disk = Disk::open(folder.path()).unwrap();
        let found = disk.pieces().unwrap();
        assert_eq!((found.len(), found[0].hash, found[0].size, found[0].used), (1, hash, 10, 1_000_000));
        assert_eq!(disk.read_piece(&hash, true).unwrap(), bytes);
        let rooms = disk.rooms().unwrap();
        assert_eq!((rooms[0].0, rooms[0].2.as_slice()), (room, [(hash, 42)].as_slice()));
        assert_eq!(disk.usage(7), HashMap::from([(42, (1, 2))]));
        assert!(disk.usage(8).is_empty(), "another day");
        assert_eq!(list(&disk.path("incoming")).unwrap().len(), 0);

        fs::write(disk.piece(&hash), "some bytez").unwrap();
        assert!(disk.read_piece(&hash, true).is_err() && disk.read_piece(&hash, false).is_ok());
        disk.write_room(&room, &[]).unwrap();
        assert!(disk.rooms().unwrap().is_empty());
    }
}
