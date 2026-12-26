// SPDX-License-Identifier: MIT
//! Cross-save: one profile bundle per account and title, zlib-compressed, with the SHA-256 of the plain bundle.
//!
//! The title an account was made for uses the table the first server knows (`cloud`); a title that shares another
//! title's accounts has its profiles in `title_cloud`.

use crate::core::clock;
use crate::core::store::Store;
use crate::{Error, Result};
use flate2::read::ZlibDecoder;
use rusqlite::{OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::io::Read;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloudInfo {
    /// Bytes of the plain bundle.
    pub size: i64,
    pub sha: Vec<u8>,
    pub uploaded: i64,
    pub platform: String,
    pub version: String,
    pub profile: String,
    /// The profile's newest file on the device that uploaded it.
    pub saved: i64,
}

/// A stored profile back to its bundle, checked against its size and SHA-256.
pub fn unpack(packed: &[u8], size: i64, sha: &[u8]) -> Result<Vec<u8>> {
    let damaged = || Error::Damaged("a stored cross-save is damaged");
    let size = usize::try_from(size).map_err(|_| damaged())?;
    let mut data = Vec::new();
    ZlibDecoder::new(packed).take(size as u64 + 1).read_to_end(&mut data).map_err(|_| damaged())?;
    if data.len() != size || Sha256::digest(&data).as_slice() != sha {
        return Err(damaged());
    }
    Ok(data)
}

/// The rows of one title: the table, and for the shared table the title it belongs to.
fn table(home: bool) -> (&'static str, &'static str) {
    if home { ("cloud", "account=?1 AND ?2=?2") } else { ("title_cloud", "account=?1 AND title=?2") }
}

impl Store {
    /// `home`: `title` is the one the account was made for.
    pub fn cloud_info(&self, account: i64, title: &str, home: bool) -> Result<Option<CloudInfo>> {
        let (table, filter) = table(home);
        let mut query = self.db.prepare_cached(&format!(
            "SELECT size, sha, uploaded, platform, version, profile, saved FROM {table} WHERE {filter}"
        ))?;
        let found = query.query_row(params![account, title], |row| {
            Ok(CloudInfo {
                size: row.get(0)?,
                sha: row.get(1)?,
                uploaded: row.get(2)?,
                platform: row.get(3)?,
                version: row.get(4)?,
                profile: row.get(5)?,
                saved: row.get(6)?,
            })
        });
        Ok(found.optional()?)
    }

    /// The compressed bundle.
    pub fn cloud_data(&self, account: i64, title: &str, home: bool) -> Result<Option<Vec<u8>>> {
        let (table, filter) = table(home);
        let mut query = self.db.prepare_cached(&format!("SELECT data FROM {table} WHERE {filter}"))?;
        Ok(query.query_row(params![account, title], |row| row.get(0)).optional()?)
    }

    /// Stores a profile in place of the account's old one; `info.uploaded` is set to now.
    pub fn cloud_put(&mut self, account: i64, title: &str, home: bool, info: &CloudInfo, packed: &[u8]) -> Result<()> {
        let insert = if home {
            "INSERT OR REPLACE INTO cloud(account,data,size,sha,uploaded,saved,platform,version,profile) \
             VALUES(?1,?3,?4,?5,?6,?7,?8,?9,?10)"
        } else {
            "INSERT OR REPLACE INTO title_cloud(account,title,data,size,sha,uploaded,saved,platform,version,profile) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)"
        };
        let title = if home { None } else { Some(title) };
        self.db.execute(
            insert,
            params![
                account,
                title,
                packed,
                info.size,
                info.sha,
                clock::unix(),
                info.saved,
                info.platform,
                info.version,
                info.profile
            ],
        )?;
        Ok(())
    }

    pub fn cloud_delete(&mut self, account: i64, title: &str, home: bool) -> Result<bool> {
        let (table, filter) = table(home);
        Ok(self.db.execute(&format!("DELETE FROM {table} WHERE {filter}"), params![account, title])? > 0)
    }

    /// Compressed bytes stored for all accounts.
    pub fn cloud_total(&self) -> Result<u64> {
        let total: i64 = self.db.query_row(
            "SELECT (SELECT COALESCE(SUM(length(data)),0) FROM cloud) + \
             (SELECT COALESCE(SUM(length(data)),0) FROM title_cloud)",
            [],
            |row| row.get(0),
        )?;
        Ok(total.max(0) as u64)
    }
}

/// A bundle as it is stored.
pub fn pack(data: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write;
    let mut out = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    out.write_all(data)?;
    Ok(out.finish()?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;

    #[test]
    fn slots_are_per_account_and_title() {
        let mut store = test_store();
        let id =
            store.create("fsw", "KILO", &Verifier::new(b"x", scheme(1)).unwrap(), Letters::AnyCase).unwrap().unwrap();
        let data = b"profile ".repeat(1000);
        let packed = pack(&data).unwrap();
        assert!(packed.len() < 200);
        let info = CloudInfo {
            size: data.len() as i64,
            sha: Sha256::digest(&data).to_vec(),
            uploaded: 0,
            platform: "Linux".into(),
            version: "0.1.3".into(),
            profile: "ALPHA".into(),
            saved: 7,
        };
        store.cloud_put(id, "fsw", true, &info, &packed).unwrap();
        store.cloud_put(id, "fsw", true, &info, &packed).unwrap();
        assert!(store.cloud_info(id, "fsw2", false).unwrap().is_none());
        store.cloud_put(id, "fsw2", false, &CloudInfo { profile: "TH".into(), ..info.clone() }, &packed).unwrap();
        let stored = store.cloud_info(id, "fsw", true).unwrap().unwrap();
        assert!(stored.uploaded > 0);
        assert_eq!(CloudInfo { uploaded: 0, ..stored.clone() }, info);
        assert_eq!(store.cloud_info(id, "fsw2", false).unwrap().unwrap().profile, "TH");
        assert_eq!(store.cloud_total().unwrap(), 2 * packed.len() as u64);
        let raw = store.cloud_data(id, "fsw", true).unwrap().unwrap();
        assert_eq!(unpack(&raw, stored.size, &stored.sha).unwrap(), data);
        assert!(unpack(&raw, stored.size - 1, &stored.sha).is_err() && unpack(&raw, stored.size, &[0; 32]).is_err());
        assert!(store.cloud_delete(id, "fsw", true).unwrap() && !store.cloud_delete(id, "fsw", true).unwrap());
        assert!(store.cloud_info(id, "fsw2", false).unwrap().is_some());
    }
}
