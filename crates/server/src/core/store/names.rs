// SPDX-License-Identifier: MIT
//! Changes of a name. The former name stays the player's for a while: nobody else can take it and pose as them, a
//! game that remembers it still signs in, and the player can take it back. A new name must not look like another
//! player's either: `Kilo1` and `KiloI` are one.

use crate::Result;
use crate::core::clock;
use crate::core::store::accounts::unless_taken;
use crate::core::store::{Account, Store};
use rusqlite::{Connection, OptionalExtension, params};

/// How a change of a name ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Renamed {
    /// It is another name now; the former one is kept until then, 0 for not at all.
    Yes(i64),
    /// Only capitals and small letters differ, so there is no former name.
    CaseOnly,
    /// Another account has the name, or had it until lately.
    Taken,
}

/// The account that a name is kept for.
pub(super) fn kept_for(db: &Connection, realm: &[u8], nick: &str) -> Result<Option<i64>> {
    let mut query = db.prepare_cached("SELECT account FROM title_names WHERE game=? AND nick=? AND until>?")?;
    Ok(query.query_row(params![realm, nick, clock::unix()], |row| row.get(0)).optional()?)
}

/// Letters and digits that look alike in the games' fonts, as one: l, I and 1, and O and 0.
pub(super) const LOOKS: &str = "replace(replace(replace(lower(nick),'i','l'),'1','l'),'0','o')";

/// Whether another account than `id` has a name that is this one or looks like it, or had it until lately.
pub(super) fn taken(db: &Connection, realm: &[u8], nick: &str, id: Option<i64>) -> Result<bool> {
    let looks = nick.to_ascii_lowercase().replace(['i', '1'], "l").replace('0', "o");
    let mut query = db.prepare_cached(&format!(
        "SELECT 1 FROM accounts WHERE game=?1 AND {LOOKS}=?2 AND id IS NOT ?3 \
         UNION ALL SELECT 1 FROM title_names WHERE game=?1 AND {LOOKS}=?2 AND account IS NOT ?3 AND until>?4"
    ))?;
    Ok(query.exists(params![realm, looks, id, clock::unix()])?)
}

impl Store {
    /// Whether another account than `id` keeps this name, or one that looks like it, from being given.
    pub fn name_taken(&self, realm: &str, nick: &str, id: Option<i64>) -> Result<bool> {
        taken(&self.db, realm.as_bytes(), nick, id)
    }

    /// Gives an account another name. `own`: the player's change, which starts the wait until the next one; a change
    /// of capitals and small letters only never does. `keep`: seconds the former name stays reserved.
    pub fn rename(&mut self, id: i64, nick: &str, own: bool, keep: i64) -> Result<Renamed> {
        let change = self.db.transaction()?;
        let (realm, before): (Vec<u8>, String) =
            change
                .query_row("SELECT game, nick FROM accounts WHERE id=?", [id], |row| Ok((row.get(0)?, row.get(1)?)))?;
        if before.eq_ignore_ascii_case(nick) {
            change.execute("UPDATE accounts SET nick=? WHERE id=?", params![nick, id])?;
            change.commit()?;
            return Ok(Renamed::CaseOnly);
        }
        if taken(&change, &realm, nick, Some(id))? {
            return Ok(Renamed::Taken);
        }
        let now = clock::unix();
        let done = change.execute(
            "UPDATE accounts SET nick=?, nick_changed=CASE WHEN ? THEN ? ELSE nick_changed END WHERE id=?",
            params![nick, own, now, id],
        );
        if unless_taken(done)?.is_none() {
            return Ok(Renamed::Taken);
        }
        change.execute("DELETE FROM title_names WHERE game=? AND nick=?", params![realm, nick])?;
        let until = if keep > 0 { now + keep } else { 0 };
        if until > 0 {
            change.execute(
                "INSERT OR REPLACE INTO title_names(game,nick,account,until) VALUES(?,?,?,?)",
                params![realm, before, id, until],
            )?;
        }
        change.commit()?;
        Ok(Renamed::Yes(until))
    }

    /// The account that has the name, else the one that had it until lately.
    pub fn find_by_any_name(&self, realm: &str, nick: &str) -> Result<Option<Account>> {
        if let Some(account) = self.find(realm, nick)? {
            return Ok(Some(account));
        }
        match kept_for(&self.db, realm.as_bytes(), nick)? {
            Some(id) => self.account(id),
            None => Ok(None),
        }
    }

    /// The names that are kept for an account, and until when.
    pub fn former_names(&self, id: i64) -> Result<Vec<(String, i64)>> {
        let mut query =
            self.db.prepare_cached("SELECT nick, until FROM title_names WHERE account=? AND until>? ORDER BY until")?;
        let rows = query.query_map([id, clock::unix()], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn expire_names(&mut self) -> Result<()> {
        self.db.execute("DELETE FROM title_names WHERE until<=?", [clock::unix()])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;

    fn verifier() -> Verifier {
        Verifier::new(b"x", scheme(1)).unwrap()
    }

    fn account(store: &mut Store, nick: &str) -> Option<i64> {
        store.create("fsw", nick, &verifier(), Letters::AnyCase).unwrap()
    }

    #[test]
    fn a_former_name_stays_its_owners() {
        let mut store = test_store();
        let kilo = account(&mut store, "Kilo").unwrap();
        let lima = account(&mut store, "Lima").unwrap();
        let Renamed::Yes(until) = store.rename(kilo, "Mike", true, 1000).unwrap() else { panic!() };
        assert!((999..=1001).contains(&(until - clock::unix())));
        assert_eq!(store.rename(lima, "KILO", true, 1000).unwrap(), Renamed::Taken);
        assert_eq!(account(&mut store, "kilo"), None);
        assert!(store.create("sly", "Kilo", &verifier(), Letters::AnyCase).unwrap().is_some(), "another realm");
        assert!(store.find("fsw", "Kilo").unwrap().is_none());
        assert_eq!(store.find_by_any_name("fsw", "kilo").unwrap().unwrap().nick, "Mike");
        assert_eq!(store.former_names(kilo).unwrap(), [("Kilo".to_owned(), until)]);
        // Taken back, the other name is the one that is kept.
        assert!(matches!(store.rename(kilo, "kilo", false, 1000).unwrap(), Renamed::Yes(_)));
        assert_eq!(store.former_names(kilo).unwrap()[0].0, "Mike");
        assert_eq!(store.rename(lima, "mike", false, 1000).unwrap(), Renamed::Taken);
        store.db.execute("UPDATE title_names SET until = until - 1001", []).unwrap();
        assert!(store.find_by_any_name("fsw", "mike").unwrap().is_none());
        assert_eq!(store.rename(lima, "mike", false, 0).unwrap(), Renamed::Yes(0));
        assert!(store.former_names(lima).unwrap().is_empty());
        store.expire_names().unwrap();
        assert!(account(&mut store, "Lima").is_some());
    }

    #[test]
    fn a_new_name_does_not_look_like_another_players() {
        let mut store = test_store();
        let bill = account(&mut store, "Bill01").unwrap();
        for nick in ["bill01", "BiII01", "BILLO1", "BlllOl", "b1llo1"] {
            assert_eq!(account(&mut store, nick), None, "{nick}");
        }
        let kilo = account(&mut store, "Bill02").unwrap();
        assert_eq!(store.rename(kilo, "BillOl", true, 1000).unwrap(), Renamed::Taken);
        assert!(store.create("sly", "BillOl", &verifier(), Letters::AnyCase).unwrap().is_some(), "another realm");
        // The player's own names are no obstacle, a kept one is for everybody else.
        assert!(matches!(store.rename(bill, "BiIl0l", true, 1000).unwrap(), Renamed::Yes(_)));
        assert!(matches!(store.rename(bill, "Mike", true, 1000).unwrap(), Renamed::Yes(_)));
        assert_eq!(account(&mut store, "Bi11Ol"), None);
        store.db.execute("UPDATE title_names SET until = until - 1001", []).unwrap();
        assert!(account(&mut store, "Bi11Ol").is_some());
    }

    #[test]
    fn older_names_that_look_alike_stay() {
        let mut store = test_store();
        let first = account(&mut store, "Bill").unwrap();
        store.db.execute("INSERT INTO accounts(game,nick,salt,verifier) VALUES(x'667377','BIL1',x'',x'')", []).unwrap();
        let second = store.find_by_any_name("fsw", "bil1").unwrap().unwrap();
        assert!(second.id != first && store.find_by_any_name("fsw", "BILL").unwrap().unwrap().id == first);
        assert_eq!(store.rename(first, "BILL", true, 1000).unwrap(), Renamed::CaseOnly);
    }

    #[test]
    fn the_search_for_names_that_look_alike_uses_the_index() {
        let store = test_store();
        let plan = format!("EXPLAIN QUERY PLAN SELECT 1 FROM accounts WHERE game=x'66' AND {LOOKS}='a'");
        let plan: String = store.db.query_row(&plan, [], |row| row.get(3)).unwrap();
        assert!(plan.contains("title_accounts_looks"), "{plan}");
    }

    #[test]
    fn a_change_of_case_is_no_new_name() {
        let mut store = test_store();
        let id = account(&mut store, "KILO").unwrap();
        assert_eq!(store.rename(id, "Kilo", true, 1000).unwrap(), Renamed::CaseOnly);
        let now = store.account(id).unwrap().unwrap();
        assert_eq!((now.nick.as_str(), now.nick_changed), ("Kilo", 0));
        assert!(store.former_names(id).unwrap().is_empty());
    }

    #[test]
    fn a_name_that_the_first_server_gave_away_meanwhile() {
        let mut store = test_store();
        let kilo = account(&mut store, "Kilo").unwrap();
        store.rename(kilo, "Mike", true, 1000).unwrap();
        store.db.execute("INSERT INTO accounts(game,nick,salt,verifier) VALUES(x'667377','KILO',x'',x'')", []).unwrap();
        let other = store.find_by_any_name("fsw", "kilo").unwrap().unwrap();
        assert!(other.id != kilo, "who has a name now comes before who had it");
    }
}
