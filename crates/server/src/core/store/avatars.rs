// SPDX-License-Identifier: MIT
//! The picture a player chose in a title: a number, no more. The pictures are the game's own, and so is the decision
//! which numbers have one; whatever is not a number from 1 to 255 is the first. Only games of the same title get it,
//! for the players on the friends list, and the website never shows it.

use crate::Result;
use crate::core::store::{Relation, Store};
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;

/// Whoever chose nothing has this one.
pub const FIRST: u8 = 1;

pub fn valid(number: i64) -> u8 {
    u8::try_from(number).ok().filter(|&number| number != 0).unwrap_or(FIRST)
}

impl Store {
    pub fn avatar(&self, account: i64, title: &str) -> Result<u8> {
        let mut query = self.db.prepare_cached("SELECT avatar FROM title_avatars WHERE account=? AND title=?")?;
        let number: Option<i64> = query.query_row(params![account, title], |row| row.get(0)).optional()?;
        Ok(number.map_or(FIRST, valid))
    }

    /// Whether that changed anything.
    pub fn set_avatar(&mut self, account: i64, title: &str, avatar: u8) -> Result<bool> {
        if self.avatar(account, title)? == avatar {
            return Ok(false);
        }
        self.db.execute(
            "INSERT INTO title_avatars(account, title, avatar) VALUES(?,?,?) \
             ON CONFLICT(account, title) DO UPDATE SET avatar=excluded.avatar",
            params![account, title, avatar],
        )?;
        Ok(true)
    }

    /// The avatars of the friends of `account` and of who asks to become one. Those with the first are not in it.
    pub fn listed_avatars(&self, account: i64, title: &str) -> Result<HashMap<i64, u8>> {
        let mut avatars = HashMap::new();
        for (other, _, relation) in self.friend_list(account)? {
            if relation != Relation::Sent {
                let avatar = self.avatar(other, title)?;
                if avatar != FIRST {
                    avatars.insert(other, avatar);
                }
            }
        }
        Ok(avatars)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;

    #[test]
    fn numbers() {
        for (number, avatar) in [(1, 1), (255, 255), (0, 1), (-1, 1), (256, 1), (i64::MAX, 1), (257, 1)] {
            assert_eq!(valid(number), avatar, "{number}");
        }
    }

    #[test]
    fn who_sees_whose() {
        let mut store = test_store();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let mut add = |nick: &str| store.create("fsw", nick, &verifier, Letters::AnyCase).unwrap().unwrap();
        let [own, friend, asks, asked, blocked] = ["Own", "Friend", "Asks", "Asked", "Blocked"].map(&mut add);
        for (at, id) in [own, friend, asks, asked, blocked].into_iter().enumerate() {
            assert_eq!(store.avatar(id, "one").unwrap(), FIRST);
            assert!(store.set_avatar(id, "one", at as u8 + 2).unwrap());
            assert!(!store.set_avatar(id, "one", at as u8 + 2).unwrap());
        }
        store.request_friend(own, friend).unwrap();
        store.accept_friend(friend, own).unwrap();
        store.request_friend(asks, own).unwrap();
        store.request_friend(own, asked).unwrap();
        store.request_friend(blocked, own).unwrap();
        store.reject_friend(own, blocked, true).unwrap();
        assert_eq!(store.listed_avatars(own, "one").unwrap(), HashMap::from([(friend, 3), (asks, 4)]));
        assert!(store.listed_avatars(own, "two").unwrap().is_empty(), "each title has its own");
        assert!(store.set_avatar(friend, "one", FIRST).unwrap());
        assert_eq!(store.listed_avatars(own, "one").unwrap(), HashMap::from([(asks, 4)]));
        // Whatever a later server may write there.
        store.connection().execute("UPDATE title_avatars SET avatar=-300", []).unwrap();
        assert_eq!((store.avatar(asks, "one").unwrap(), store.listed_avatars(own, "one").unwrap().len()), (FIRST, 0));
    }
}
