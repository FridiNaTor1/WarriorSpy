// SPDX-License-Identifier: MIT
//! Everything that belongs to one account, whatever table it is in: a copy of it for the player, and its end.

use crate::Result;
use crate::core::store::Store;
use crate::core::{clock, random};
use rusqlite::types::ValueRef;
use rusqlite::{Connection, params};
use serde_json::{Map, Value};

/// What a copy leaves out: secrets, and the saves themselves, which the games load.
const SECRET: [(&str, &str); 8] = [
    ("sessions", "id"),
    ("sessions", "csrf"),
    ("invites", "token"),
    ("title_devices", "id"),
    ("title_passwords", "salt"),
    ("cloud", "data"),
    ("title_cloud", "data"),
    ("accounts", "game"),
];

/// The tables that refer to accounts, each with the columns that do.
fn owned(db: &Connection) -> Result<Vec<(String, String)>> {
    let mut query = db.prepare(
        "SELECT t.name, f.\"from\" FROM sqlite_master t, pragma_foreign_key_list(t.name) f \
         WHERE t.type='table' AND f.\"table\"='accounts' ORDER BY t.name, f.\"from\"",
    )?;
    let rows = query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// A value for the copy: bytes that are text as text, others in hexadecimal.
fn value(from: ValueRef<'_>) -> Value {
    match from {
        ValueRef::Null => Value::Null,
        ValueRef::Integer(number) => number.into(),
        ValueRef::Real(number) => number.into(),
        ValueRef::Text(text) => String::from_utf8_lossy(text).into(),
        ValueRef::Blob(bytes) => match std::str::from_utf8(bytes) {
            Ok(text) if !text.contains('\0') => text.into(),
            _ => random::hex(bytes).into(),
        },
    }
}

fn rows(db: &Connection, table: &str, sql: &str, account: i64) -> Result<Vec<Value>> {
    let mut query = db.prepare(sql)?;
    let names: Vec<String> = query.column_names().map(ToString::to_string).collect();
    let mut found = query.query([account])?;
    let mut out = Vec::new();
    while let Some(row) = found.next()? {
        let mut one = Map::new();
        for (at, name) in names.iter().enumerate().filter(|(_, name)| !SECRET.contains(&(table, name.as_str()))) {
            one.insert(name.clone(), value(row.get_ref(at)?));
        }
        out.push(Value::Object(one));
    }
    Ok(out)
}

impl Store {
    /// All that is stored about an account, by table. Times are Unix seconds.
    pub fn copy_of(&self, account: i64) -> Result<Value> {
        let mut out = Map::new();
        let own = "SELECT id, nick, created, nick_changed, password_changed, admin FROM accounts WHERE id=?";
        out.insert("accounts".into(), rows(&self.db, "accounts", own, account)?.into());
        // What stands in another player's row is that player's: who blocked this one, for example.
        for (table, column) in owned(&self.db)?.into_iter().filter(|(_, column)| column == "account") {
            let found = rows(&self.db, &table, &format!("SELECT * FROM \"{table}\" WHERE \"{column}\"=?"), account)?;
            if !found.is_empty() {
                out.insert(table, found.into());
            }
        }
        Ok(out.into())
    }

    /// Takes everything of an account away. Its number stays used, in an empty row with a name that nobody can have;
    /// the name it had is kept from others for `keep` seconds, so that nobody poses as the player right away.
    pub fn delete_account(&mut self, account: i64, keep: i64) -> Result<()> {
        let change = self.db.transaction()?;
        let (realm, nick): (Vec<u8>, String) =
            change.query_row("SELECT game, nick FROM accounts WHERE id=?", [account], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        for (table, column) in owned(&change)? {
            change.execute(&format!("DELETE FROM \"{table}\" WHERE \"{column}\"=?"), [account])?;
        }
        change.execute(
            "UPDATE accounts SET nick='#' || id, salt=randomblob(length(salt)), \
             verifier=randomblob(length(verifier)), created=0, nick_changed=0, password_changed=0, email=NULL, admin=0, \
             disabled=1 WHERE id=?",
            [account],
        )?;
        if keep > 0 {
            change.execute(
                "INSERT OR REPLACE INTO title_names(game,nick,account,until) VALUES(?,?,?,?)",
                params![realm, nick, account, clock::unix() + keep],
            )?;
        }
        change.commit()?;
        self.forget_order();
        Ok(())
    }
}

/// Whether the account's player deleted it: no name begins so.
pub fn is_deleted(nick: &str) -> bool {
    nick.starts_with('#')
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::scores::Rule;
    use crate::core::store::{Audience, CloudInfo, NewScore, Replaces, pack, test_store};
    use serde_json::json;

    #[test]
    fn a_copy_and_the_end() {
        let mut store = test_store();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let mut add = |nick: &str| store.create("fsw", nick, &verifier, Letters::Small).unwrap().unwrap();
        let [own, friend] = ["Kilo", "Lima"].map(&mut add);
        store.request_friend(own, friend).unwrap();
        store.accept_friend(friend, own).unwrap();
        store.open_session(own, "10.0.0.1").unwrap();
        store.set_audience(own, Audience::Everybody).unwrap();
        let info = CloudInfo {
            size: 4,
            sha: vec![200; 32],
            uploaded: 0,
            platform: "linux".into(),
            version: "0.6".into(),
            profile: "Slot 1".into(),
            saved: 1,
        };
        for (title, home) in [("fsw", true), ("sly1", false)] {
            let packed = pack(b"data").unwrap();
            store.cloud_replace((own, title, home), &info, &packed, b"{\"a\":1}", &Replaces::Any).unwrap();
        }
        let rule = Rule { least: false, limits: (0, 9) };
        store.hand_in_score("sly1", "A", rule, own, &NewScore { value: 7, ..NewScore::default() }, 1).unwrap();

        let copy = store.copy_of(own).unwrap();
        assert_eq!(copy["accounts"][0]["nick"], "Kilo");
        assert_eq!(
            (&copy["title_board_scores"][0]["value"], copy["friends"].as_array().unwrap().len()),
            (&json!(7), 1)
        );
        assert_eq!(copy["title_saves"][1]["description"], "{\"a\":1}");
        assert_eq!(copy["title_cloud"][0]["sha"], "c8".repeat(32));
        let text = copy.to_string();
        for secret in ["\"data\"", "csrf", "salt", "verifier"] {
            assert!(!text.contains(secret), "{secret}");
        }

        store.delete_account(own, 1000).unwrap();
        let left = store.copy_of(own).unwrap();
        assert_eq!(left.as_object().unwrap().keys().collect::<Vec<_>>(), ["accounts", "title_names"]);
        let row = store.account(own).unwrap().unwrap();
        assert!(row.disabled && is_deleted(&row.nick) && row.verifier.hash != verifier.hash);
        assert!(!is_deleted("Kilo"));
        assert_eq!(store.friend_list(friend).unwrap().len(), 0);
        assert_eq!(store.create("fsw", "kilo", &verifier, Letters::Small).unwrap(), None);
        store.db.execute("UPDATE title_names SET until=1", []).unwrap();
        assert!(store.create("fsw", "kilo", &verifier, Letters::Small).unwrap().unwrap() > friend);
        assert!(crate::core::store::schema::inspect(store.connection()).unwrap().problems.is_empty());
    }
}
