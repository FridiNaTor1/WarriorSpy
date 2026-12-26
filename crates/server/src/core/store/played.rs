// SPDX-License-Identifier: MIT
//! Which titles an account played on this server: when first, when last and for how long. Only time signed in to the
//! chat service counts, by this server's clock ([`crate::services::hub::Hub::take_played`]).

use crate::Result;
use crate::core::store::Store;
use crate::services::hub::PlayTimes;
use rusqlite::params;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    pub title: String,
    pub first: i64,
    pub last: i64,
    pub seconds: i64,
}

impl Store {
    /// Adds time to titles; the first time for a title starts its record. All together are one write to the disk.
    pub fn add_played(&mut self, played: &PlayTimes) -> Result<()> {
        let change = self.db.transaction()?;
        for ((account, title), time) in played {
            // The account may be gone by now.
            change
                .prepare_cached(
                    "INSERT INTO title_played(account,title,first,last,seconds) \
                     SELECT id, ?2, ?3, ?4, ?5 FROM accounts WHERE id=?1 \
                     ON CONFLICT(account,title) DO UPDATE SET last=excluded.last, seconds=seconds+excluded.seconds",
                )?
                .execute(params![account, title, time.first, time.last, time.seconds.cast_signed()])?;
        }
        change.commit()?;
        Ok(())
    }

    /// An account's titles, the latest first. Who may see them is [`crate::services::activity`]'s to say.
    pub fn played(&self, account: i64) -> Result<Vec<Record>> {
        let mut query = self.db.prepare_cached(
            "SELECT title, first, last, seconds FROM title_played WHERE account=? ORDER BY last DESC, title",
        )?;
        let rows = query.query_map([account], |row| {
            Ok(Record { title: row.get(0)?, first: row.get(1)?, last: row.get(2)?, seconds: row.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }
}

#[cfg(test)]
mod tests {
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::Store;
    use crate::services::hub::{PlayTime, PlayTimes};

    #[test]
    fn many_players_are_one_write() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("accounts.sqlite3");
        let mut store = Store::open(&path).unwrap();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let ids: Vec<i64> = (0..50)
            .map(|n| store.create("fsw", &format!("Player{n}"), &verifier, Letters::AnyCase).unwrap().unwrap())
            .collect();
        // SQLite counts the writes in the file's header.
        let writes = || u32::from_be_bytes(std::fs::read(&path).unwrap()[24..28].try_into().unwrap());
        let before = writes();
        let time = |first, seconds| PlayTime { first, last: first + 50, seconds };
        let of = |time: PlayTime| ids.iter().map(|&id| ((id, "one".to_owned()), time)).collect::<PlayTimes>();
        store.add_played(&of(time(100, 0))).unwrap();
        assert_eq!(writes(), before + 1);
        store.add_played(&of(time(200, 40))).unwrap();
        let record = &store.played(ids[7]).unwrap()[0];
        assert_eq!((record.first, record.last, record.seconds), (100, 250, 40));
        store.add_played(&PlayTimes::from([((999, "one".into()), time(1, 1))])).unwrap(); // no such account
        assert!(store.played(999).unwrap().is_empty());
    }
}
