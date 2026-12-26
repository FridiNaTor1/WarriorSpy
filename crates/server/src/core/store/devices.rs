// SPDX-License-Identifier: MIT
//! Device keys: what a game keeps instead of the password. A key is random, belongs to one account on one device, and
//! only its hash is stored. It ends when the player gives it back or signs the device out, when it was not used for a
//! long time, and with the password it was made for.

use crate::Result;
use crate::core::clock;
use crate::core::store::{Account, Store};
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};

/// Names a device: the hash of its key.
pub type DeviceId = [u8; 32];

pub fn device_id(key: &[u8; 32]) -> DeviceId {
    Sha256::digest(key).into()
}

/// A device that is signed in, for its owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub id: DeviceId,
    pub name: String,
    pub platform: String,
    pub created: i64,
    pub used: i64,
}

impl Store {
    /// Notes a new key of `account`, as it was when the password was checked. Beyond `most` keys the ones that were
    /// not used for the longest time end.
    pub fn add_device(
        &mut self,
        account: &Account,
        id: &DeviceId,
        name: &str,
        platform: &str,
        most: u64,
    ) -> Result<()> {
        let now = clock::unix();
        let change = self.db.transaction()?;
        change.execute(
            "INSERT INTO title_devices(id,account,name,platform,created,used,password_changed) VALUES(?,?,?,?,?,?,?)",
            params![id, account.id, name, platform, now, now, account.password_changed],
        )?;
        change.execute(
            "DELETE FROM title_devices WHERE account=?1 AND id NOT IN \
             (SELECT id FROM title_devices WHERE account=?1 ORDER BY used DESC, rowid DESC LIMIT ?2)",
            params![account.id, most.max(1).cast_signed()],
        )?;
        change.commit()?;
        Ok(())
    }

    /// The account a key signs in to, unless the key ended. Using it renews it.
    pub fn use_device(&mut self, id: &DeviceId, days: u64) -> Result<Option<Account>> {
        let found = self
            .db
            .prepare_cached("SELECT account, used, password_changed FROM title_devices WHERE id=?")?
            .query_row([id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)))
            .optional()?;
        let Some((account, used, password)) = found else { return Ok(None) };
        let now = clock::unix();
        let account = self.account(account)?.filter(|account| account.password_changed == password);
        if account.is_none() || used < now - lifetime(days) {
            self.end_device(id)?;
            return Ok(None);
        }
        // Once an hour is enough, and saves a write for each player when all come back after a restart.
        if now - used >= 3600 {
            self.db.execute("UPDATE title_devices SET used=? WHERE id=?", params![now, id])?;
        }
        Ok(account)
    }

    pub fn has_device(&self, id: &DeviceId) -> Result<bool> {
        let mut query = self.db.prepare_cached("SELECT 1 FROM title_devices WHERE id=?")?;
        Ok(query.exists([id])?)
    }

    /// An account's devices, the one used last first.
    pub fn devices(&self, account: i64) -> Result<Vec<Device>> {
        let mut query = self.db.prepare_cached(
            "SELECT d.id, d.name, d.platform, d.created, d.used FROM title_devices d JOIN accounts a ON a.id=d.account \
             WHERE a.id=? AND d.password_changed=a.password_changed ORDER BY d.used DESC, d.rowid DESC",
        )?;
        let rows = query.query_map([account], |row| {
            Ok(Device {
                id: row.get(0)?,
                name: row.get(1)?,
                platform: row.get(2)?,
                created: row.get(3)?,
                used: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn end_device(&mut self, id: &DeviceId) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM title_devices WHERE id=?", [id])? > 0)
    }

    pub fn end_devices(&mut self, account: i64) -> Result<usize> {
        Ok(self.db.execute("DELETE FROM title_devices WHERE account=?", [account])?)
    }

    pub fn expire_devices(&mut self, days: u64) -> Result<()> {
        self.db.execute("DELETE FROM title_devices WHERE used < ?", [clock::unix() - lifetime(days)])?;
        Ok(())
    }
}

fn lifetime(days: u64) -> i64 {
    days.min(36_500).cast_signed() * 86_400
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;

    fn verifier() -> Verifier {
        Verifier::new(b"x", scheme(1)).unwrap()
    }

    fn account(store: &mut Store, nick: &str) -> Account {
        let id = store.create("fsw", nick, &verifier(), Letters::AnyCase).unwrap().unwrap();
        store.account(id).unwrap().unwrap()
    }

    fn names(store: &Store, account: &Account) -> Vec<String> {
        store.devices(account.id).unwrap().into_iter().map(|device| device.name).collect()
    }

    #[test]
    fn a_key_signs_in_until_it_ends() {
        let mut store = test_store();
        let (kilo, lima) = (account(&mut store, "Kilo"), account(&mut store, "Lima"));
        store.add_device(&kilo, &[1; 32], "PC", "linux", 10).unwrap();
        store.add_device(&kilo, &[2; 32], "Vita", "vita", 10).unwrap();
        store.add_device(&lima, &[3; 32], "PC", "windows", 10).unwrap();
        assert_eq!(store.use_device(&[1; 32], 180).unwrap().unwrap().id, kilo.id);
        assert!(store.use_device(&[9; 32], 180).unwrap().is_none());
        assert_eq!(names(&store, &kilo), ["Vita", "PC"]);
        assert!(store.end_device(&[2; 32]).unwrap() && !store.end_device(&[2; 32]).unwrap());
        assert!(store.use_device(&[2; 32], 180).unwrap().is_none());
        assert_eq!((store.end_devices(kilo.id).unwrap(), names(&store, &lima).len()), (1, 1));
    }

    #[test]
    fn a_key_ends_unused_and_is_renewed_by_use() {
        let mut store = test_store();
        let kilo = account(&mut store, "Kilo");
        store.add_device(&kilo, &[1; 32], "PC", "linux", 10).unwrap();
        for _ in 0..3 {
            store.db.execute("UPDATE title_devices SET used = used - 9 * 86400", []).unwrap();
            assert!(store.use_device(&[1; 32], 10).unwrap().is_some());
        }
        store.db.execute("UPDATE title_devices SET used = used - 11 * 86400", []).unwrap();
        assert!(store.use_device(&[1; 32], 10).unwrap().is_none());
        assert!(!store.has_device(&[1; 32]).unwrap());
        store.add_device(&kilo, &[2; 32], "PC", "linux", 10).unwrap();
        store.expire_devices(10).unwrap();
        assert!(store.has_device(&[2; 32]).unwrap());
        store.db.execute("UPDATE title_devices SET used = used - 11 * 86400", []).unwrap();
        store.expire_devices(10).unwrap();
        assert!(!store.has_device(&[2; 32]).unwrap());
    }

    #[test]
    fn keys_end_with_the_password_and_not_with_the_name() {
        let mut store = test_store();
        let kilo = account(&mut store, "Kilo");
        store.add_device(&kilo, &[1; 32], "PC", "linux", 10).unwrap();
        store.rename(kilo.id, "Mike", true, 0).unwrap();
        assert_eq!(store.use_device(&[1; 32], 180).unwrap().unwrap().nick, "Mike");
        store.set_password(kilo.id, &verifier(), Letters::AnyCase).unwrap();
        assert!(!store.has_device(&[1; 32]).unwrap());
        // Also when the first server changed it, which knows nothing of keys.
        let kilo = store.account(kilo.id).unwrap().unwrap();
        store.add_device(&kilo, &[2; 32], "PC", "linux", 10).unwrap();
        store.db.execute("UPDATE accounts SET password_changed = password_changed + 5", []).unwrap();
        assert!(names(&store, &kilo).is_empty());
        assert!(store.use_device(&[2; 32], 180).unwrap().is_none());
        // And when it changes between the check of the password and the key.
        store.add_device(&kilo, &[3; 32], "PC", "linux", 10).unwrap();
        assert!(store.use_device(&[3; 32], 180).unwrap().is_none());
    }

    #[test]
    fn the_least_used_key_makes_room() {
        let mut store = test_store();
        let kilo = account(&mut store, "Kilo");
        for n in 1..=3 {
            store.add_device(&kilo, &[n; 32], &n.to_string(), "linux", 3).unwrap();
        }
        store.db.execute("UPDATE title_devices SET used = used - 100 WHERE name='2'", []).unwrap();
        store.add_device(&kilo, &[4; 32], "4", "linux", 3).unwrap();
        assert_eq!(names(&store, &kilo), ["4", "3", "1"]);
    }
}
