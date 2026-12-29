// SPDX-License-Identifier: MIT
//! The friends list and game invites. Every call takes numbers of accounts of the same realm.

use crate::Result;
use crate::core::store::Store;
use crate::core::{clock, random};
use rusqlite::{OptionalExtension, params};

/// `friends.state`, one row per direction: the account asked the other, both are friends (two rows), or the account
/// refuses requests and invites from the other.
const REQUEST: i64 = 1;
const FRIEND: i64 = 2;
const BLOCK: i64 = 3;

/// The entries a friends list holds: friends and requests both ways (the original game's list has 100).
pub const MAX_FRIENDS: i64 = 100;

/// How a listed player relates to the list's owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    Friend,
    /// The owner asked.
    Sent,
    /// The other asked.
    Received,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestResult {
    /// Asked, already asked, already friends, or friends now because the other had asked first.
    Ok,
    /// Blocked, or a request to oneself.
    Denied,
    Full,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invite {
    pub from: i64,
    pub to: i64,
    pub room: String,
    /// 0 open, 1 accepted, 2 declined.
    pub answer: i64,
}

impl Store {
    fn relation(&self, account: i64, other: i64) -> Result<i64> {
        let mut query = self.db.prepare_cached("SELECT state FROM friends WHERE account=? AND other=?")?;
        Ok(query.query_row([account, other], |row| row.get(0)).optional()?.unwrap_or(0))
    }

    /// Entries on the account's list: friends and requests either way.
    pub fn friend_count(&self, account: i64) -> Result<i64> {
        let mut query = self.db.prepare_cached(
            "SELECT COUNT(*) FROM (SELECT other FROM friends WHERE account=?1 AND state IN (?2,?3) \
             UNION SELECT account FROM friends WHERE other=?1 AND state=?2)",
        )?;
        Ok(query.query_row([account, REQUEST, FRIEND], |row| row.get(0))?)
    }

    /// The list, oldest entries first. Blocked players are not on it.
    pub fn friend_list(&self, account: i64) -> Result<Vec<(i64, String, Relation)>> {
        let mut query = self.db.prepare_cached(
            "SELECT a.id, a.nick, f.state, f.since, 0 FROM friends f JOIN accounts a ON a.id = f.other \
             WHERE f.account=?1 AND f.state IN (?2,?3) \
             UNION ALL SELECT a.id, a.nick, f.state, f.since, 1 FROM friends f JOIN accounts a ON a.id = f.account \
             WHERE f.other=?1 AND f.state=?2 AND NOT EXISTS (SELECT 1 FROM friends b WHERE b.account=?1 \
             AND b.other=f.account AND b.state=?4) ORDER BY 4, 1",
        )?;
        let rows = query.query_map([account, REQUEST, FRIEND, BLOCK], |row| {
            let (state, incoming): (i64, bool) = (row.get(2)?, row.get(4)?);
            let relation = match (state, incoming) {
                (FRIEND, _) => Relation::Friend,
                (_, true) => Relation::Received,
                (_, false) => Relation::Sent,
            };
            Ok((row.get(0)?, row.get(1)?, relation))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Whether one of the two refuses the other.
    pub fn blocked(&self, account: i64, other: i64) -> Result<bool> {
        Ok(self.relation(account, other)? == BLOCK || self.relation(other, account)? == BLOCK)
    }

    /// The players an account refuses, by name.
    pub fn refused_by(&self, account: i64) -> Result<Vec<(i64, String)>> {
        let mut query = self.db.prepare_cached(
            "SELECT a.id, a.nick FROM friends f JOIN accounts a ON a.id = f.other \
             WHERE f.account=? AND f.state=? ORDER BY a.nick",
        )?;
        let rows = query.query_map([account, BLOCK], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Takes a refusal back; false when there was none.
    pub fn unblock(&mut self, account: i64, other: i64) -> Result<bool> {
        let sql = "DELETE FROM friends WHERE account=? AND other=? AND state=?";
        Ok(self.db.execute(sql, [account, other, BLOCK])? > 0)
    }

    pub fn are_friends(&self, account: i64, other: i64) -> Result<bool> {
        Ok(self.relation(account, other)? == FRIEND)
    }

    /// The accounts whose list shows `account`.
    pub fn watchers(&self, account: i64) -> Result<Vec<i64>> {
        let mut query = self.db.prepare_cached(
            "SELECT other FROM friends WHERE account=?1 AND state IN (?2,?3) \
             UNION SELECT account FROM friends WHERE other=?1 AND state IN (?2,?3)",
        )?;
        let rows = query.query_map([account, REQUEST, FRIEND], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The accounts that are friends with `account`.
    pub fn friends_of(&self, account: i64) -> Result<Vec<i64>> {
        let mut query = self.db.prepare_cached("SELECT other FROM friends WHERE account=? AND state=?")?;
        let rows = query.query_map([account, FRIEND], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    fn befriend(&mut self, account: i64, other: i64) -> Result<()> {
        let change = self.db.transaction()?;
        for (one, two) in [(account, other), (other, account)] {
            change
                .execute("INSERT OR REPLACE INTO friends VALUES(?,?,?,?)", params![one, two, FRIEND, clock::unix()])?;
        }
        change.commit()?;
        Ok(())
    }

    pub fn request_friend(&mut self, account: i64, other: i64) -> Result<RequestResult> {
        if account == other {
            return Ok(RequestResult::Denied);
        }
        let (mine, theirs) = (self.relation(account, other)?, self.relation(other, account)?);
        match (mine, theirs) {
            (FRIEND, _) => return Ok(RequestResult::Ok),
            (BLOCK, _) | (_, BLOCK) => return Ok(RequestResult::Denied),
            (_, REQUEST) => {
                self.befriend(account, other)?;
                return Ok(RequestResult::Ok);
            }
            (REQUEST, _) => return Ok(RequestResult::Ok),
            _ => {}
        }
        if self.friend_count(account)? >= MAX_FRIENDS || self.friend_count(other)? >= MAX_FRIENDS {
            return Ok(RequestResult::Full);
        }
        self.db.execute("INSERT INTO friends VALUES(?,?,?,?)", params![account, other, REQUEST, clock::unix()])?;
        Ok(RequestResult::Ok)
    }

    /// Accepts the other's request; false without one.
    pub fn accept_friend(&mut self, account: i64, other: i64) -> Result<bool> {
        let asked = self.relation(other, account)? == REQUEST;
        if asked {
            self.befriend(account, other)?;
        }
        Ok(asked)
    }

    /// Declines the other's request; `block` also refuses its future requests and invites. Blocking works on any
    /// player and ends a friendship.
    pub fn reject_friend(&mut self, account: i64, other: i64, block: bool) -> Result<bool> {
        if !block && self.relation(other, account)? != REQUEST {
            return Ok(false);
        }
        let change = self.db.transaction()?;
        change.execute(
            "DELETE FROM friends WHERE account=? AND other=? AND state IN (?,?)",
            [other, account, REQUEST, FRIEND],
        )?;
        change.execute(FORGET_INVITES, [account, other])?;
        if block {
            change.execute(
                "INSERT OR REPLACE INTO friends VALUES(?,?,?,?)",
                params![account, other, BLOCK, clock::unix()],
            )?;
        }
        change.commit()?;
        Ok(true)
    }

    /// Withdraws a sent request or ends a friendship on both sides.
    pub fn remove_friend(&mut self, account: i64, other: i64) -> Result<bool> {
        let mine = self.relation(account, other)?;
        if mine != REQUEST && mine != FRIEND {
            return Ok(false);
        }
        let change = self.db.transaction()?;
        change.execute(
            "DELETE FROM friends WHERE account=? AND other=? AND state IN (?,?)",
            [account, other, REQUEST, FRIEND],
        )?;
        if mine == FRIEND {
            change.execute("DELETE FROM friends WHERE account=? AND other=? AND state=?", [other, account, FRIEND])?;
        }
        change.execute(FORGET_INVITES, [account, other])?;
        change.commit()?;
        Ok(true)
    }

    /// Invites a friend into a room (one invite per pair, a new one replaces the old). False when they are not
    /// friends or the other blocks the account.
    pub fn invite(&mut self, account: i64, other: i64, room: &str, seconds: u64) -> Result<bool> {
        if self.relation(account, other)? != FRIEND || self.relation(other, account)? == BLOCK {
            return Ok(false);
        }
        let expires = clock::unix().saturating_add_unsigned(seconds);
        self.db.execute(
            "INSERT OR REPLACE INTO invites(token,account,other,room,expires,answer) VALUES(?,?,?,?,?,0)",
            params![random::bytes::<12>(), account, other, room, expires],
        )?;
        Ok(true)
    }

    pub fn revoke_invite(&mut self, account: i64, other: i64) -> Result<bool> {
        Ok(self.db.execute("DELETE FROM invites WHERE account=? AND other=?", [account, other])? > 0)
    }

    /// Ends every invite into a room that the account sent (it left the room); the invited accounts.
    pub fn revoke_invites(&mut self, account: i64, room: &str) -> Result<Vec<i64>> {
        self.end_invites("DELETE FROM invites WHERE account=? AND room=? RETURNING other", account, room)
    }

    /// Ends every invite into a room that the account got; the accounts that sent them.
    pub fn forget_invites_into(&mut self, account: i64, room: &str) -> Result<Vec<i64>> {
        self.end_invites("DELETE FROM invites WHERE other=? AND room=? RETURNING account", account, room)
    }

    fn end_invites(&mut self, statement: &str, account: i64, room: &str) -> Result<Vec<i64>> {
        let mut query = self.db.prepare_cached(statement)?;
        Ok(query.query_map(params![account, room], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?)
    }

    /// The live invites from or to the account.
    pub fn invites_for(&mut self, account: i64) -> Result<Vec<Invite>> {
        self.db.execute("DELETE FROM invites WHERE expires < ?", [clock::unix()])?;
        let mut query =
            self.db.prepare_cached("SELECT account, other, room, answer FROM invites WHERE account=?1 OR other=?1")?;
        let rows = query.query_map([account], |row| {
            Ok(Invite { from: row.get(0)?, to: row.get(1)?, room: row.get(2)?, answer: row.get(3)? })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Answers an invite; its token and room, or `None` when it is gone.
    pub fn answer_invite(&mut self, account: i64, from: i64, accept: bool) -> Result<Option<(Vec<u8>, String)>> {
        let invite = self
            .db
            .query_row(
                "SELECT token, room FROM invites WHERE account=? AND other=? AND expires >= ?",
                [from, account, clock::unix()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        if invite.is_some() {
            self.db.execute(
                "UPDATE invites SET answer=? WHERE account=? AND other=?",
                [if accept { 1 } else { 2 }, from, account],
            )?;
        }
        Ok(invite)
    }

    /// Whether the token invites the account into the room.
    pub fn invite_admits(&self, token: &[u8], account: i64, room: &str) -> Result<bool> {
        let mut query =
            self.db.prepare_cached("SELECT 1 FROM invites WHERE token=? AND other=? AND room=? AND expires >= ?")?;
        Ok(query.exists(params![token, account, room, clock::unix()])?)
    }
}

const FORGET_INVITES: &str = "DELETE FROM invites WHERE (account=?1 AND other=?2) OR (account=?2 AND other=?1)";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;

    fn players(count: usize) -> (Store, Vec<i64>) {
        let mut store = test_store();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let ids = (0..count)
            .map(|i| store.create("fsw", &format!("P{i}"), &verifier, Letters::AnyCase).unwrap().unwrap())
            .collect();
        (store, ids)
    }

    fn list(store: &Store, id: i64) -> Vec<(i64, Relation)> {
        store.friend_list(id).unwrap().into_iter().map(|(other, _, relation)| (other, relation)).collect()
    }

    #[test]
    fn requests() {
        let (mut store, ids) = players(3);
        let [a, b, c] = ids[..] else { panic!() };
        assert_eq!(store.request_friend(a, a).unwrap(), RequestResult::Denied);
        assert_eq!(store.request_friend(a, b).unwrap(), RequestResult::Ok);
        assert_eq!((list(&store, a), list(&store, b)), (vec![(b, Relation::Sent)], vec![(a, Relation::Received)]));
        assert!(store.reject_friend(b, a, false).unwrap() && !store.reject_friend(b, a, false).unwrap());
        assert!(list(&store, a).is_empty());
        store.request_friend(a, b).unwrap();
        assert!(!store.accept_friend(a, b).unwrap() && store.accept_friend(b, a).unwrap());
        assert_eq!((list(&store, a), list(&store, b)), (vec![(b, Relation::Friend)], vec![(a, Relation::Friend)]));
        // both ask: friends at once
        store.request_friend(a, c).unwrap();
        store.request_friend(c, a).unwrap();
        assert_eq!(list(&store, c), [(a, Relation::Friend)]);
        assert_eq!(store.watchers(a).unwrap(), [b, c]);
        assert!(store.remove_friend(a, b).unwrap() && !store.remove_friend(b, a).unwrap());
        // block: ends the friendship and refuses requests both ways
        assert!(store.reject_friend(c, a, true).unwrap());
        assert!(list(&store, a).is_empty() == list(&store, c).is_empty());
        assert_eq!(store.request_friend(a, c).unwrap(), RequestResult::Denied);
        assert_eq!(store.request_friend(c, a).unwrap(), RequestResult::Denied);
    }

    #[test]
    fn the_list_is_bounded() {
        let (mut store, ids) = players(MAX_FRIENDS as usize + 2);
        for &other in &ids[1..=MAX_FRIENDS as usize] {
            assert_eq!(store.request_friend(ids[0], other).unwrap(), RequestResult::Ok);
        }
        let last = ids[MAX_FRIENDS as usize + 1];
        assert_eq!(store.request_friend(ids[0], last).unwrap(), RequestResult::Full);
        assert_eq!(store.request_friend(last, ids[0]).unwrap(), RequestResult::Full);
        assert_eq!(store.friend_count(ids[0]).unwrap(), MAX_FRIENDS);
    }

    #[test]
    fn invites() {
        let (mut store, ids) = players(3);
        let [a, b, c] = ids[..] else { panic!() };
        assert!(!store.invite(a, b, "room", 60).unwrap());
        store.befriend(a, b).unwrap();
        assert!(store.invite(a, b, "old", 60).unwrap() && store.invite(a, b, "room", 60).unwrap());
        let live = store.invites_for(b).unwrap();
        assert_eq!(live, [Invite { from: a, to: b, room: "room".into(), answer: 0 }]);
        let (token, room) = store.answer_invite(b, a, true).unwrap().unwrap();
        assert_eq!(room, "room");
        assert_eq!(store.invites_for(a).unwrap()[0].answer, 1);
        assert!(store.invite_admits(&token, b, "room").unwrap());
        assert!(!store.invite_admits(&token, c, "room").unwrap() && !store.invite_admits(&token, b, "old").unwrap());
        assert!(
            store.revoke_invites(a, "old").unwrap().is_empty()
                && store.forget_invites_into(b, "old").unwrap().is_empty()
        );
        assert_eq!(store.revoke_invites(a, "room").unwrap(), [b]);
        assert_eq!(store.answer_invite(b, a, true).unwrap(), None);
        store.invite(a, b, "room", 60).unwrap();
        assert_eq!(store.forget_invites_into(b, "room").unwrap(), [a]);
        assert!(store.invites_for(b).unwrap().is_empty());
        store.invite(a, b, "room", 60).unwrap();
        store.db.execute("UPDATE invites SET expires = 1", []).unwrap();
        assert!(store.answer_invite(b, a, true).unwrap().is_none() && store.invites_for(b).unwrap().is_empty());
        store.invite(a, b, "room", 60).unwrap();
        store.remove_friend(b, a).unwrap();
        assert!(!store.revoke_invite(a, b).unwrap());
    }
}
