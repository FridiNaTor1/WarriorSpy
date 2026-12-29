// SPDX-License-Identifier: MIT
//! Accounts and website sessions.
//!
//! An account has a stable number (the profile id a game sees) and a nickname that may change; everything that
//! belongs to it refers to the number. It lives in a realm (the `game` column): the title it was made for, or the
//! title whose accounts another title shares.

use crate::Result;
use crate::core::password::{Letters, Verifier};
use crate::core::store::{Store, names};
use crate::core::{clock, random};
use rusqlite::{Connection, OptionalExtension, Row, params};
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub struct Account {
    pub id: i64,
    pub realm: Vec<u8>,
    pub nick: String,
    pub verifier: Verifier,
    /// How the password's letters count.
    pub letters: Letters,
    pub created: i64,
    pub nick_changed: i64,
    pub password_changed: i64,
    pub admin: bool,
    pub disabled: bool,
}

const COLUMNS: &str = "accounts.id, accounts.game, accounts.nick, accounts.salt, accounts.scheme, accounts.verifier, \
                       accounts.created, accounts.nick_changed, accounts.password_changed, accounts.admin, \
                       accounts.disabled, COALESCE((SELECT 1 + small FROM title_passwords typed \
                       WHERE typed.account = accounts.id AND typed.salt = accounts.salt), 0)";

fn account(row: &Row<'_>) -> rusqlite::Result<Account> {
    Ok(Account {
        id: row.get(0)?,
        realm: match row.get_ref(1)? {
            rusqlite::types::ValueRef::Blob(value) | rusqlite::types::ValueRef::Text(value) => value.to_vec(),
            _ => Vec::new(),
        },
        nick: row.get(2)?,
        verifier: Verifier { salt: row.get(3)?, scheme: row.get(4)?, hash: row.get(5)? },
        created: row.get(6)?,
        nick_changed: row.get(7)?,
        password_changed: row.get(8)?,
        admin: row.get(9)?,
        disabled: row.get(10)?,
        letters: match row.get(11)? {
            0 => Letters::AnyCase,
            1 => Letters::Capitals,
            _ => Letters::Small,
        },
    })
}

/// Whether a statement failed only because the name is taken.
pub(super) fn unless_taken<T>(result: rusqlite::Result<T>) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.sqlite_error_code() == Some(rusqlite::ErrorCode::ConstraintViolation) => Ok(None),
        Err(error) => Err(error.into()),
    }
}

/// How the letters of the password behind `verifier` count. The row names the verifier by its salt: a password that
/// the first server stored later is one in capitals again.
fn note_letters(db: &Connection, id: i64, verifier: &Verifier, letters: Letters) -> Result<()> {
    if letters == Letters::AnyCase {
        db.execute("DELETE FROM title_passwords WHERE account=?", [id])?;
    } else {
        db.execute(
            "INSERT OR REPLACE INTO title_passwords(account,salt,small) VALUES(?,?,?)",
            params![id, verifier.salt, letters == Letters::Small],
        )?;
    }
    Ok(())
}

/// A signed-in browser: its account and the session's own values.
#[derive(Clone)]
pub struct WebSession {
    pub account: Account,
    pub csrf: Vec<u8>,
    pub opened: i64,
}

impl Store {
    pub fn count(&self) -> Result<i64> {
        Ok(self.db.query_row("SELECT COUNT(*) FROM accounts", [], |row| row.get(0))?)
    }

    pub fn find(&self, realm: &str, nick: &str) -> Result<Option<Account>> {
        let mut query = self.db.prepare_cached(&format!("SELECT {COLUMNS} FROM accounts WHERE game=? AND nick=?"))?;
        Ok(query.query_row(params![realm.as_bytes(), nick], account).optional()?)
    }

    pub fn account(&self, id: i64) -> Result<Option<Account>> {
        let mut query = self.db.prepare_cached(&format!("SELECT {COLUMNS} FROM accounts WHERE id=?"))?;
        Ok(query.query_row([id], account).optional()?)
    }

    /// The new account's number, or `None` when the name is taken or looks like another player's.
    pub fn create(&mut self, realm: &str, nick: &str, verifier: &Verifier, letters: Letters) -> Result<Option<i64>> {
        let now = clock::unix();
        let change = self.db.transaction()?;
        if names::taken(&change, realm.as_bytes(), nick, None)? {
            return Ok(None);
        }
        let made = change.execute(
            "INSERT INTO accounts(game,nick,salt,verifier,scheme,created,password_changed) VALUES(?,?,?,?,?,?,?)",
            params![realm.as_bytes(), nick, verifier.salt, verifier.hash, verifier.scheme, now, now],
        );
        if unless_taken(made)?.is_none() {
            return Ok(None);
        }
        let id = change.last_insert_rowid();
        note_letters(&change, id, verifier, letters)?;
        change.commit()?;
        Ok(Some(id))
    }

    /// A new password. The keys that were made with the old one end.
    pub fn set_password(&mut self, id: i64, verifier: &Verifier, letters: Letters) -> Result<()> {
        let change = self.db.transaction()?;
        change.execute(
            "UPDATE accounts SET salt=?, verifier=?, scheme=?, password_changed=? WHERE id=?",
            params![verifier.salt, verifier.hash, verifier.scheme, clock::unix(), id],
        )?;
        note_letters(&change, id, verifier, letters)?;
        change.execute("DELETE FROM title_devices WHERE account=?", [id])?;
        change.commit()?;
        Ok(())
    }

    /// The same password with a verifier of another scheme.
    pub fn set_verifier(&mut self, account: &Account, verifier: &Verifier) -> Result<()> {
        let change = self.db.transaction()?;
        // Not over a password that was changed meanwhile.
        let done = change.execute(
            "UPDATE accounts SET salt=?, verifier=?, scheme=? WHERE id=? AND salt=?",
            params![verifier.salt, verifier.hash, verifier.scheme, account.id, account.verifier.salt],
        )?;
        if done > 0 {
            note_letters(&change, account.id, verifier, account.letters)?;
        }
        change.commit()?;
        Ok(())
    }

    pub fn set_admin(&mut self, id: i64, admin: bool) -> Result<()> {
        self.db.execute("UPDATE accounts SET admin=? WHERE id=?", params![admin, id])?;
        Ok(())
    }

    pub fn set_disabled(&mut self, id: i64, disabled: bool) -> Result<()> {
        self.db.execute("UPDATE accounts SET disabled=? WHERE id=?", params![disabled, id])?;
        self.forget_order();
        Ok(())
    }

    pub fn admins(&self) -> Result<Vec<Account>> {
        let mut query = self.db.prepare(&format!("SELECT {COLUMNS} FROM accounts WHERE admin=1 ORDER BY id"))?;
        Ok(query.query_map([], account)?.collect::<rusqlite::Result<_>>()?)
    }

    /// One page of the accounts whose name contains `query` or whose number it is, newest first, and how many there
    /// are. An empty query lists every account.
    pub fn search(&self, realm: &str, query: &str, limit: i64, offset: i64) -> Result<(Vec<Account>, i64)> {
        let query = query.trim();
        let escaped = query.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_");
        let pattern = format!("%{escaped}%");
        let number = if query.bytes().all(|c| c.is_ascii_digit()) { query.parse::<i64>().ok() } else { None };
        let filter = "game=?1 AND (nick LIKE ?2 ESCAPE '\\' OR id=?3)";
        let total = self.db.query_row(
            &format!("SELECT COUNT(*) FROM accounts WHERE {filter}"),
            params![realm.as_bytes(), pattern, number],
            |row| row.get(0),
        )?;
        let mut page = self
            .db
            .prepare(&format!("SELECT {COLUMNS} FROM accounts WHERE {filter} ORDER BY id DESC LIMIT ?4 OFFSET ?5"))?;
        let rows = page.query_map(params![realm.as_bytes(), pattern, number, limit, offset], account)?;
        Ok((rows.collect::<rusqlite::Result<_>>()?, total))
    }

    /// Opens a website session; the token for the cookie (the table keeps only its hash).
    pub fn open_session(&mut self, id: i64, ip: &str) -> Result<[u8; 32]> {
        let (token, csrf) = (random::bytes::<32>(), random::bytes::<32>());
        let now = clock::unix();
        self.db.execute(
            "INSERT INTO sessions(id,account,csrf,created,seen,ip) VALUES(?,?,?,?,?,?)",
            params![Sha256::digest(token).as_slice(), id, csrf, now, now, ip],
        )?;
        Ok(token)
    }

    /// The session of a cookie's token, unless it is unknown or older than `lifetime` or idle for longer than
    /// `idle` seconds. `renew`: somebody is there, so the idle time begins again.
    pub fn session(&mut self, token: &[u8], lifetime: i64, idle: i64, renew: bool) -> Result<Option<WebSession>> {
        if token.len() != 32 {
            return Ok(None);
        }
        let key = Sha256::digest(token);
        let found = self
            .db
            .prepare_cached(&format!(
                "SELECT {COLUMNS}, sessions.csrf, sessions.created, sessions.seen FROM sessions \
                 JOIN accounts ON accounts.id = sessions.account WHERE sessions.id=?"
            ))?
            .query_row([key.as_slice()], |row| {
                let session = WebSession { account: account(row)?, csrf: row.get(12)?, opened: row.get(13)? };
                Ok((session, row.get::<_, i64>(14)?))
            })
            .optional()?;
        let Some((session, seen)) = found else { return Ok(None) };
        let now = clock::unix();
        if now - session.opened > lifetime || now - seen > idle {
            self.close_session(token)?;
            return Ok(None);
        }
        if renew && now - seen >= 60 {
            self.db.execute("UPDATE sessions SET seen=? WHERE id=?", params![now, key.as_slice()])?;
        }
        Ok(Some(session))
    }

    pub fn close_session(&mut self, token: &[u8]) -> Result<()> {
        self.db.execute("DELETE FROM sessions WHERE id=?", [Sha256::digest(token).as_slice()])?;
        Ok(())
    }

    pub fn close_sessions(&mut self, id: i64) -> Result<()> {
        self.db.execute("DELETE FROM sessions WHERE account=?", [id])?;
        Ok(())
    }

    pub fn expire_sessions(&mut self, lifetime: i64, idle: i64) -> Result<()> {
        let now = clock::unix();
        self.db.execute("DELETE FROM sessions WHERE created < ? OR seen < ?", params![now - lifetime, now - idle])?;
        Ok(())
    }

    pub fn session_count(&self) -> Result<i64> {
        Ok(self.db.query_row("SELECT COUNT(*) FROM sessions", [], |row| row.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::{Renamed, test_store};

    #[test]
    fn names_are_unique_per_realm_in_any_case() {
        let mut store = test_store();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let id = store.create("fsw", "Kilo", &verifier, Letters::AnyCase).unwrap().unwrap();
        assert_eq!(store.create("fsw", "KILO", &verifier, Letters::AnyCase).unwrap(), None);
        let other = store.create("sly", "KILO", &verifier, Letters::AnyCase).unwrap().unwrap();
        assert_ne!(id, other);
        assert_eq!(store.find("fsw", "kilo").unwrap().unwrap().nick, "Kilo");
        assert!(store.find("fsw2", "kilo").unwrap().is_none());
        let lima = store.create("fsw", "Lima", &verifier, Letters::AnyCase).unwrap().unwrap();
        assert_eq!(store.rename(lima, "kILO", true, 0).unwrap(), Renamed::Taken);
        assert_eq!(store.rename(id, "Kilogram", true, 0).unwrap(), Renamed::Yes(0));
        assert_ne!(store.account(id).unwrap().unwrap().nick_changed, 0);
        assert_eq!(store.rename(lima, "Mike", false, 0).unwrap(), Renamed::Yes(0));
        assert_eq!(store.account(lima).unwrap().unwrap().nick_changed, 0);
    }

    #[test]
    fn a_password_stored_by_the_first_server_is_one_in_capitals() {
        let mut store = test_store();
        let verifier = |n: u8| Verifier { salt: vec![n; 16], ..Verifier::new(b"x", scheme(1)).unwrap() };
        let id = store.create("fsw", "Kilo", &verifier(1), Letters::Small).unwrap().unwrap();
        let letters = |store: &crate::core::store::Store| store.account(id).unwrap().unwrap().letters;
        assert_eq!(letters(&store), Letters::Small);
        store.db.execute("UPDATE accounts SET salt=zeroblob(16)", []).unwrap();
        assert_eq!(letters(&store), Letters::AnyCase);
        store.set_password(id, &verifier(2), Letters::Capitals).unwrap();
        assert_eq!(letters(&store), Letters::Capitals);
        let before = store.account(id).unwrap().unwrap();
        store.set_verifier(&before, &verifier(3)).unwrap();
        store.set_verifier(&before, &verifier(4)).unwrap(); // too late: it is another one by now
        let after = store.account(id).unwrap().unwrap();
        assert_eq!((after.letters, after.verifier.salt[0]), (Letters::Capitals, 3));
    }

    #[test]
    fn search() {
        let mut store = test_store();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        for nick in ["ALPHA", "BRAVO", "alpine", "under_score"] {
            store.create("fsw", nick, &verifier, Letters::AnyCase).unwrap();
        }
        let names = |query: &str| {
            let (rows, total) = store.search("fsw", query, 50, 0).unwrap();
            assert_eq!(rows.len() as i64, total);
            rows.into_iter().map(|account| account.nick).collect::<Vec<_>>()
        };
        assert_eq!(names("alp"), ["alpine", "ALPHA"]);
        assert_eq!(names("2"), ["BRAVO"]);
        assert_eq!(names("%"), [""; 0]);
        assert_eq!(names("r_s"), ["under_score"]);
        assert_eq!(names("").len(), 4);
        assert_eq!(store.search("fsw", "", 1, 1).unwrap().0[0].nick, "alpine");
    }

    #[test]
    fn sessions() {
        let mut store = test_store();
        let id =
            store.create("fsw", "KILO", &Verifier::new(b"x", scheme(1)).unwrap(), Letters::AnyCase).unwrap().unwrap();
        let token = store.open_session(id, "10.0.0.1").unwrap();
        assert_eq!(store.session(&token, 100, 100, true).unwrap().unwrap().account.id, id);
        assert!(store.session(&[0; 32], 100, 100, true).unwrap().is_none());
        assert!(store.session(b"short", 100, 100, true).unwrap().is_none());
        store.db.execute("UPDATE sessions SET seen = seen - 90", []).unwrap();
        let idle = |store: &crate::core::store::Store| -> i64 {
            let sql = "SELECT strftime('%s','now') - seen FROM sessions";
            store.db.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        assert!(store.session(&token, 100, 100, false).unwrap().is_some() && idle(&store) >= 90, "nobody did anything");
        assert!(store.session(&token, 100, 100, true).unwrap().is_some() && idle(&store) < 5, "seen was updated");
        store.db.execute("UPDATE sessions SET created = created - 101", []).unwrap();
        assert!(store.session(&token, 100, 100, true).unwrap().is_none());
        assert_eq!(store.session_count().unwrap(), 0);
    }
}
