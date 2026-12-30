// SPDX-License-Identifier: MIT
//! The tables, their upgrades, and moving a database between this server and the first (Python) one.
//!
//! `PRAGMA user_version` stays 5, the first server's last schema: both servers can open the same file at any time.
//! What this server and its titles' modules add are tables, indexes and triggers of their own, all named `title_...`,
//! that the first server never looks at; [`downgrade`] removes them again. A schema 6 may come once going back is no
//! longer wanted.
//!
//! An account's number is never given again: friends, records and whatever comes later refer to it. Whoever deletes an
//! account empties its row and keeps it; the database refuses anything else (`title_accounts_stay`).

use crate::core::password::{LEGACY, Verifier};
use crate::core::store::{DEFAULT_NEWS, Store, names, unpack};
use crate::{Error, Result};
use rusqlite::{Connection, OptionalExtension, Transaction};
use std::path::Path;

pub const SCHEMA: i64 = 5;

/// The tables the first server does not know.
fn added(db: &Connection) -> Result<Vec<String>> {
    let mut query = db.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name GLOB 'title_*'")?;
    let names = query.query_map([], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

/// How the names of the leaderboards' tables start.
const BOARDS: &str = "title_board_";
/// What else stays in the file when it goes back to the first server: who hid something finds it hidden afterwards.
const KEPT: [&str; 5] = ["title_achievements", "title_avatars", "title_privacy", "title_rerun_profiles", "title_saves"];

/// The tables both servers share.
pub const SHARED: [&str; 7] = ["accounts", "sessions", "friends", "invites", "cloud", "settings", "admin_log"];

pub fn version(db: &Connection) -> Result<i64> {
    Ok(db.query_row("PRAGMA user_version", [], |row| row.get(0))?)
}

fn columns(db: &Connection, table: &str) -> Result<Vec<String>> {
    let mut query = db.prepare("SELECT name FROM pragma_table_info(?)")?;
    let names = query.query_map([table], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
    Ok(names)
}

fn has_table(db: &Connection, table: &str) -> Result<bool> {
    let found =
        db.query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?", [table], |_| Ok(())).optional()?;
    Ok(found.is_some())
}

/// Brings the tables up to date. Every step only adds what is missing, in one transaction: a database that an older
/// release marked as an older schema again upgrades cleanly and keeps its rows.
pub fn migrate(db: &mut Connection) -> Result<()> {
    let found = version(db)?;
    if found > SCHEMA {
        return Err(Error::Config(format!("The database has schema {found}; this server knows up to {SCHEMA}.")));
    }
    let change = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    apply(&change, found)?;
    change.commit()?;
    Ok(())
}

fn apply(db: &Transaction<'_>, found: i64) -> Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS accounts (
            id INTEGER PRIMARY KEY, game BLOB, nick TEXT COLLATE NOCASE,
            salt BLOB, verifier BLOB, UNIQUE(game,nick));",
    )?;
    let present = columns(db, "accounts")?;
    let add = |name: &str, kind: &str| -> Result<()> {
        if !present.iter().any(|column| column == name) {
            db.execute_batch(&format!("ALTER TABLE accounts ADD COLUMN {name} {kind}"))?;
        }
        Ok(())
    };
    if found < 2 {
        // Stable ids stay; the scheme lets every verifier carry its own cost.
        add("scheme", &format!("TEXT NOT NULL DEFAULT '{LEGACY}'"))?;
        add("created", "INTEGER NOT NULL DEFAULT 0")?;
        add("nick_changed", "INTEGER NOT NULL DEFAULT 0")?;
        add("password_changed", "INTEGER NOT NULL DEFAULT 0")?;
        add("email", "TEXT")?; // reserved: no email is asked for
    }
    add("admin", "INTEGER NOT NULL DEFAULT 0")?;
    add("disabled", "INTEGER NOT NULL DEFAULT 0")?;
    db.execute_batch(
        // sessions: website sessions; id is the hash of the cookie's token.
        // friends: one row per direction (friends.rs, Relation).
        // invites: account asked other into the staging room; the token admits the invitee until it expires.
        // cloud: cross-save, one profile per account, zlib-compressed; sha is the SHA-256 of the plain bundle.
        // admin_log: admin 0 is the command line.
        // title_cloud: cross-save of the titles that share another title's accounts.
        // title_saves: a game's description of the cross-save with this SHA-256 (cloud.rs).
        // title_passwords: the passwords that are stored as typed; those without a row are in capitals.
        // title_names: former names, kept for their account.
        // title_played: time signed in, per account and title.
        // title_devices: device keys; id is the hash of the key.
        // title_achievements: earned (Unix time, 0 not yet) and progress, per account and title.
        // title_privacy: who may see what an account plays; friends when there is no row.
        // title_avatars: the number of the picture chosen in a title; 1 when there is no row.
        // title_board_...: leaderboards (boards.rs). A result's replay is always empty yet.
        // title_board_scores: the best score of each account on a board with a name (scores.rs).
        "CREATE TABLE IF NOT EXISTS sessions (
            id BLOB PRIMARY KEY, account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            csrf BLOB NOT NULL, created INTEGER NOT NULL, seen INTEGER NOT NULL, ip TEXT);
        CREATE INDEX IF NOT EXISTS sessions_account ON sessions(account);
        CREATE TABLE IF NOT EXISTS friends (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            other INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            state INTEGER NOT NULL, since INTEGER NOT NULL, PRIMARY KEY(account, other));
        CREATE INDEX IF NOT EXISTS friends_other ON friends(other);
        CREATE TABLE IF NOT EXISTS invites (
            token BLOB PRIMARY KEY,
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            other INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            room TEXT NOT NULL, expires INTEGER NOT NULL, answer INTEGER NOT NULL DEFAULT 0,
            UNIQUE(account, other));
        CREATE TABLE IF NOT EXISTS cloud (
            account INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
            data BLOB NOT NULL, size INTEGER NOT NULL, sha BLOB NOT NULL, uploaded INTEGER NOT NULL,
            saved INTEGER NOT NULL, platform TEXT NOT NULL, version TEXT NOT NULL, profile TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS settings (key TEXT PRIMARY KEY, value TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS admin_log (id INTEGER PRIMARY KEY, time INTEGER NOT NULL,
            admin INTEGER NOT NULL, action TEXT NOT NULL, target INTEGER, detail TEXT NOT NULL DEFAULT '');
        CREATE TABLE IF NOT EXISTS title_cloud (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            data BLOB NOT NULL, size INTEGER NOT NULL, sha BLOB NOT NULL, uploaded INTEGER NOT NULL,
            saved INTEGER NOT NULL, platform TEXT NOT NULL, version TEXT NOT NULL, profile TEXT NOT NULL,
            PRIMARY KEY(account, title));
        CREATE TABLE IF NOT EXISTS title_passwords (
            account INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE,
            salt BLOB NOT NULL, small INTEGER NOT NULL);
        CREATE TABLE IF NOT EXISTS title_names (
            game BLOB NOT NULL, nick TEXT NOT NULL COLLATE NOCASE,
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, until INTEGER NOT NULL,
            PRIMARY KEY(game, nick));
        CREATE INDEX IF NOT EXISTS title_names_account ON title_names(account);
        CREATE TABLE IF NOT EXISTS title_played (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            first INTEGER NOT NULL, last INTEGER NOT NULL, seconds INTEGER NOT NULL,
            PRIMARY KEY(account, title));
        CREATE TABLE IF NOT EXISTS title_devices (
            id BLOB PRIMARY KEY, account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            name TEXT NOT NULL, platform TEXT NOT NULL, created INTEGER NOT NULL, used INTEGER NOT NULL,
            password_changed INTEGER NOT NULL);
        CREATE INDEX IF NOT EXISTS title_devices_account ON title_devices(account);
        CREATE TABLE IF NOT EXISTS title_board_totals (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            board INTEGER NOT NULL, games INTEGER NOT NULL, columns TEXT NOT NULL, counters TEXT NOT NULL,
            rating INTEGER NOT NULL, behind INTEGER NOT NULL, since INTEGER NOT NULL,
            PRIMARY KEY(account, title, board));
        CREATE INDEX IF NOT EXISTS title_board_order ON title_board_totals(title, board, behind, since, account);
        CREATE TABLE IF NOT EXISTS title_board_results (
            number INTEGER PRIMARY KEY, account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            title TEXT NOT NULL, id BLOB NOT NULL, board INTEGER NOT NULL, session BLOB, time INTEGER NOT NULL,
            seconds INTEGER NOT NULL, columns TEXT NOT NULL, counters TEXT NOT NULL, content TEXT NOT NULL,
            version TEXT NOT NULL, platform TEXT NOT NULL, digest BLOB NOT NULL, witness BLOB NOT NULL,
            mark INTEGER NOT NULL, replay BLOB);
        CREATE INDEX IF NOT EXISTS title_board_results_account ON title_board_results(account, title, number);
        CREATE INDEX IF NOT EXISTS title_board_results_session ON title_board_results(session);
        CREATE INDEX IF NOT EXISTS title_board_results_disputed ON title_board_results(number) WHERE mark=2;
        CREATE TABLE IF NOT EXISTS title_board_ids (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            id BLOB NOT NULL, PRIMARY KEY(account, title, id)) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS title_board_games (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            session BLOB NOT NULL, PRIMARY KEY(account, title, session)) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS title_board_disputes (
            number INTEGER NOT NULL REFERENCES title_board_results(number) ON DELETE CASCADE,
            by INTEGER NOT NULL, PRIMARY KEY(number, by)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS title_board_disputes_by ON title_board_disputes(by);
        CREATE TABLE IF NOT EXISTS title_board_missing (
            title TEXT NOT NULL, board INTEGER NOT NULL, content TEXT NOT NULL, times INTEGER NOT NULL,
            first INTEGER NOT NULL, last INTEGER NOT NULL, PRIMARY KEY(title, board, content));
        CREATE TABLE IF NOT EXISTS title_board_scores (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            board TEXT NOT NULL, value INTEGER NOT NULL, behind INTEGER NOT NULL, since INTEGER NOT NULL,
            version TEXT NOT NULL, platform TEXT NOT NULL, PRIMARY KEY(account, title, board)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS title_board_scores_order
            ON title_board_scores(title, board, behind, since, account);
        CREATE TABLE IF NOT EXISTS title_saves (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            sha BLOB NOT NULL, description BLOB NOT NULL, PRIMARY KEY(account, title)) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS title_achievements (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            achievement INTEGER NOT NULL, earned INTEGER NOT NULL, progress INTEGER NOT NULL,
            parts BLOB NOT NULL DEFAULT x'', PRIMARY KEY(account, title, achievement)) WITHOUT ROWID;
        CREATE TABLE IF NOT EXISTS title_privacy (
            account INTEGER PRIMARY KEY REFERENCES accounts(id) ON DELETE CASCADE, audience TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS title_avatars (
            account INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE, title TEXT NOT NULL,
            avatar INTEGER NOT NULL, PRIMARY KEY(account, title)) WITHOUT ROWID;
        CREATE INDEX IF NOT EXISTS title_accounts_disabled ON accounts(id) WHERE disabled=1;
        CREATE TRIGGER IF NOT EXISTS title_accounts_stay BEFORE DELETE ON accounts
            BEGIN SELECT RAISE(ABORT, 'an account keeps its row: its number is never given again'); END;
        CREATE TRIGGER IF NOT EXISTS title_accounts_number BEFORE UPDATE OF id ON accounts WHEN NEW.id IS NOT OLD.id
            BEGIN SELECT RAISE(ABORT, 'an account keeps its number'); END;",
    )?;
    db.execute_batch(&format!("CREATE INDEX IF NOT EXISTS title_accounts_looks ON accounts(game, {})", names::LOOKS))?;
    db.execute("INSERT OR IGNORE INTO settings VALUES('news', ?)", [DEFAULT_NEWS])?;
    if found < SCHEMA {
        db.pragma_update(None, "user_version", SCHEMA)?;
    }
    Ok(())
}

/// Removes this server's own tables, indexes and triggers, so the file is what the first server would have. Refuses
/// while one of them holds rows, unless `force`. Leaderboards, achievements,
/// avatars, ReRun's profiles and privacy with rows stay: the first server ignores them, and they are there again when this server comes
/// back.
pub fn downgrade(db: &mut Connection, force: bool) -> Result<()> {
    let change = db.transaction()?;
    for table in added(&change)? {
        let rows: i64 = change.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))?;
        if rows > 0 && (table.starts_with(BOARDS) || KEPT.contains(&table.as_str())) {
            continue;
        }
        if rows > 0 && !force {
            return Err(Error::Config(format!(
                "{table} holds {rows} rows that the first server cannot read; add --force to delete them."
            )));
        }
        change.execute_batch(&format!("DROP TABLE {table}"))?;
    }
    let mut query = change.prepare(
        "SELECT type, name FROM sqlite_master WHERE type IN ('index','trigger') AND name GLOB 'title_*' \
             AND tbl_name NOT GLOB 'title_*'",
    )?;
    let others: Vec<(String, String)> =
        query.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
    drop(query);
    for (kind, name) in others {
        change.execute_batch(&format!("DROP {kind} {name}"))?;
    }
    change.commit()?;
    Ok(())
}

/// A consistent copy of a database that may be in use.
pub fn backup(from: &Path, to: &Path) -> Result<()> {
    let source = Store::connect_read_only(from)?.db;
    source.busy_timeout(std::time::Duration::from_secs(30))?;
    source.backup("main", to, None::<fn(rusqlite::backup::Progress)>)?;
    std::fs::set_permissions(to, std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    std::fs::File::open(to)?.sync_all()?;
    Ok(())
}

/// What a check of a database found.
#[derive(Debug, Default)]
pub struct Report {
    pub schema: i64,
    /// Table and number of rows, for the tables that exist.
    pub tables: Vec<(String, i64)>,
    /// Verifier scheme and number of accounts.
    pub schemes: Vec<(String, i64)>,
    pub admins: i64,
    pub disabled: i64,
    pub problems: Vec<String>,
}

/// Reads a whole database: its integrity, every account's verifier and every stored cross-save.
pub fn inspect(db: &Connection) -> Result<Report> {
    let mut report = Report { schema: version(db)?, ..Report::default() };
    let mut query = db.prepare("PRAGMA integrity_check")?;
    for line in query.query_map([], |row| row.get::<_, String>(0))? {
        let line = line?;
        if line != "ok" {
            report.problems.push(format!("integrity: {line}"));
        }
    }
    if db.prepare("PRAGMA foreign_key_check")?.exists([])? {
        report.problems.push("rows refer to accounts that do not exist".into());
    }
    let added = added(db)?;
    for table in SHARED.into_iter().chain(added.iter().map(String::as_str)) {
        if has_table(db, table)? {
            let rows = db.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0))?;
            report.tables.push((table.into(), rows));
        }
    }
    if !has_table(db, "accounts")? {
        report.problems.push("there is no accounts table".into());
        return Ok(report);
    }
    let present = columns(db, "accounts")?;
    let has = |name: &str| present.iter().any(|column| column == name);
    let scheme = if has("scheme") { "scheme".to_owned() } else { format!("'{LEGACY}'") };
    let mut query = db.prepare(&format!("SELECT id, salt, verifier, {scheme}, typeof(game) FROM accounts"))?;
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let verifier = Verifier { salt: row.get(1)?, hash: row.get(2)?, scheme: row.get(3)? };
        if !verifier.is_known() {
            report.problems.push(format!("account {id}: this server cannot check its password verifier"));
        }
        if row.get::<_, String>(4)? != "blob" {
            report.problems.push(format!("account {id}: its game is not stored as the servers store it"));
        }
        match report.schemes.iter_mut().find(|(name, _)| *name == verifier.scheme) {
            Some((_, count)) => *count += 1,
            None => report.schemes.push((verifier.scheme, 1)),
        }
    }
    if has("admin") && has("disabled") {
        (report.admins, report.disabled) =
            db.query_row("SELECT COALESCE(SUM(admin),0), COALESCE(SUM(disabled),0) FROM accounts", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
    }
    for table in ["cloud", "title_cloud"] {
        if !has_table(db, table)? {
            continue;
        }
        let mut query = db.prepare(&format!("SELECT account, data, size, sha FROM {table}"))?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            let (packed, size, sha): (Vec<u8>, i64, Vec<u8>) = (row.get(1)?, row.get(2)?, row.get(3)?);
            if unpack(&packed, size, &sha).is_err() {
                report.problems.push(format!("{table}: the profile of account {} is damaged", row.get::<_, i64>(0)?));
            }
        }
    }
    Ok(report)
}

/// The digest of a table's rows, and the columns it covers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fingerprint {
    pub table: String,
    pub columns: Vec<String>,
    pub digest: String,
}

/// A digest of every row of the tables both servers share, to prove that a move changed nothing.
pub fn fingerprints(db: &Connection) -> Result<Vec<Fingerprint>> {
    let mut out = Vec::new();
    for table in SHARED {
        if has_table(db, table)? {
            out.push(fingerprint(db, table, columns(db, table)?)?);
        }
    }
    Ok(out)
}

/// The same tables and columns as `before` in a database that has changed since: columns that an upgrade added do
/// not count. A column that is gone is an error.
pub fn fingerprints_like(db: &Connection, before: &[Fingerprint]) -> Result<Vec<Fingerprint>> {
    before.iter().map(|old| fingerprint(db, &old.table, old.columns.clone())).collect()
}

fn fingerprint(db: &Connection, table: &str, columns: Vec<String>) -> Result<Fingerprint> {
    use rusqlite::types::ValueRef;
    use sha2::{Digest, Sha256};
    let names = columns.iter().map(|name| format!("[{name}]")).collect::<Vec<_>>().join(",");
    let mut query = db.prepare(&format!("SELECT {names} FROM {table} ORDER BY rowid"))?;
    let mut hash = Sha256::new();
    let mut rows = query.query([])?;
    while let Some(row) = rows.next()? {
        for at in 0..columns.len() {
            let (kind, bytes): (u8, Vec<u8>) = match row.get_ref(at)? {
                ValueRef::Null => (0, Vec::new()),
                ValueRef::Integer(value) => (1, value.to_be_bytes().to_vec()),
                ValueRef::Real(value) => (2, value.to_be_bytes().to_vec()),
                ValueRef::Text(value) => (3, value.to_vec()),
                ValueRef::Blob(value) => (4, value.to_vec()),
            };
            hash.update([kind]);
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(&bytes);
        }
    }
    let digest = crate::core::random::hex(&hash.finalize());
    Ok(Fingerprint { table: table.into(), columns, digest })
}

impl Store {
    /// Creates the tables a title's module wants ([`crate::titles::TitleModule::tables`]).
    pub fn add_tables(&mut self, statements: &str) -> Result<()> {
        let change = self.db.transaction()?;
        change.execute_batch(statements)?;
        change.commit()?;
        Ok(())
    }

    pub fn report(&self) -> Result<Report> {
        inspect(&self.db)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, scheme};
    use crate::core::store::test_store;

    fn tables(db: &Connection) -> Vec<String> {
        let own = "SELECT name FROM sqlite_master WHERE type='table' OR name GLOB 'title_*' ORDER BY name";
        let mut query = db.prepare(own).unwrap();
        query.query_map([], |row| row.get(0)).unwrap().map(|name| name.unwrap()).collect()
    }

    #[test]
    fn a_new_database() {
        let store = test_store();
        assert_eq!(version(&store.db).unwrap(), SCHEMA);
        assert_eq!(store.news(None).unwrap(), DEFAULT_NEWS);
        let synchronous: i64 = store.db.query_row("PRAGMA synchronous", [], |row| row.get(0)).unwrap();
        assert_eq!(synchronous, 3);
        assert!(store.report().unwrap().problems.is_empty());
    }

    #[test]
    fn schema_one_upgrades() {
        let mut db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE accounts (id INTEGER PRIMARY KEY, game BLOB, nick TEXT COLLATE NOCASE,
             salt BLOB, verifier BLOB, UNIQUE(game,nick));
             INSERT INTO accounts VALUES(3, x'667377', 'OLDTIMER', zeroblob(16), zeroblob(64));",
        )
        .unwrap();
        assert!(inspect(&db).unwrap().problems.is_empty());
        migrate(&mut db).unwrap();
        let store = Store { db, orders: Default::default() };
        let account = store.account(3).unwrap().unwrap();
        assert_eq!((account.nick.as_str(), account.verifier.scheme.as_str()), ("OLDTIMER", LEGACY));
        assert_eq!(store.report().unwrap().schemes, [(LEGACY.to_owned(), 1)]);
    }

    #[test]
    fn going_back_and_forth_keeps_everything() {
        let mut store = test_store();
        let verifier = Verifier::new(b"KEEPERPW1", scheme(4)).unwrap();
        let id = store.create("fsw", "KEEPER", &verifier, Letters::AnyCase).unwrap().unwrap();
        store.set_admin(id, true).unwrap();
        store.set_news(None, "KEEP THIS").unwrap();
        let before = fingerprints(&store.db).unwrap();
        for older in [2, 3, 4] {
            store.db.pragma_update(None, "user_version", older).unwrap();
            migrate(&mut store.db).unwrap();
            assert_eq!(version(&store.db).unwrap(), SCHEMA);
        }
        downgrade(&mut store.db, false).unwrap();
        let mut expected: Vec<&str> = SHARED.to_vec();
        expected.sort_unstable();
        assert_eq!(tables(&store.db), expected);
        assert_eq!(fingerprints(&store.db).unwrap(), before);
        migrate(&mut store.db).unwrap();
        assert_eq!(fingerprints(&store.db).unwrap(), before);
    }

    #[test]
    fn a_downgrade_does_not_lose_rows_silently() {
        let mut store = test_store();
        let verifier = Verifier::new(b"KEEPERPW1", scheme(4)).unwrap();
        let id = store.create("fsw", "KEEPER", &verifier, Letters::AnyCase).unwrap().unwrap();
        store.db.execute("INSERT INTO title_cloud VALUES(?, 'fsw2', x'', 0, x'', 0, 0, '', '', '')", [id]).unwrap();
        assert!(downgrade(&mut store.db, false).is_err());
        downgrade(&mut store.db, true).unwrap();
    }

    #[test]
    fn leaderboards_stay_through_a_downgrade() {
        use crate::core::boards::example;
        use crate::core::store::{NewResult, View};
        let mut store = test_store();
        let verifier = Verifier::new(b"KEEPERPW1", scheme(4)).unwrap();
        let id = store.create("race", "KEEPER", &verifier, Letters::AnyCase).unwrap().unwrap();
        let numbers = example().parse(b"77", b"").unwrap();
        let new = NewResult { numbers, ..NewResult::default() };
        assert!(store.hand_in("race", &example(), id, &new, 9, 5).unwrap());
        let before = store.board("race", &example(), 0, View::From(1), 9).unwrap();
        downgrade(&mut store.db, false).unwrap();
        let left: Vec<String> = tables(&store.db).into_iter().filter(|name| name.starts_with("title_")).collect();
        assert!(left.iter().all(|name| name.starts_with(BOARDS)) && left.len() == 7, "{left:?}");
        // The first server changes an account meanwhile.
        store.db.execute("UPDATE accounts SET disabled=0, nick='KEEPER' WHERE id=?", [id]).unwrap();
        migrate(&mut store.db).unwrap();
        assert_eq!(store.board("race", &example(), 0, View::From(1), 9).unwrap(), before);
        assert!(!store.hand_in("race", &example(), id, &new, 9, 5).unwrap());
    }

    #[test]
    fn privacy_stays_through_a_downgrade() {
        let mut store = test_store();
        let verifier = Verifier::new(b"KEEPERPW1", scheme(4)).unwrap();
        let id = store.create("race", "KEEPER", &verifier, Letters::AnyCase).unwrap().unwrap();
        store.set_audience(id, crate::core::store::Audience::Nobody).unwrap();
        downgrade(&mut store.db, true).unwrap();
        migrate(&mut store.db).unwrap();
        assert_eq!(store.audience(id).unwrap(), crate::core::store::Audience::Nobody);
    }

    #[test]
    fn a_number_is_never_given_again() {
        let mut store = test_store();
        let verifier = Verifier::new(b"KEEPERPW1", scheme(4)).unwrap();
        let last = store.create("fsw", "LAST", &verifier, Letters::AnyCase).unwrap().unwrap();
        for change in ["DELETE FROM accounts", "DELETE FROM accounts WHERE id=1", "UPDATE accounts SET id=id+1"] {
            let error = store.db.execute(change, []).unwrap_err().to_string();
            assert!(error.contains("an account keeps its"), "{error}");
        }
        store.db.execute("UPDATE accounts SET nick='Deleted', id=id WHERE id=?", [last]).unwrap();
        assert!(store.create("fsw", "NEXT", &verifier, Letters::AnyCase).unwrap().unwrap() > last);
    }

    #[test]
    fn a_newer_schema_is_refused() {
        let mut store = test_store();
        store.db.pragma_update(None, "user_version", 9).unwrap();
        assert!(migrate(&mut store.db).is_err());
    }

    #[test]
    fn damage_is_reported() {
        let store = test_store();
        store
            .db
            .execute_batch(
                "INSERT INTO accounts(id,game,nick,salt,verifier,scheme) VALUES(1,'text','A',x'00',x'00','x');
                 INSERT INTO cloud VALUES(1, x'00', 5, x'00', 0, 0, '', '', '');",
            )
            .unwrap();
        assert_eq!(store.report().unwrap().problems.len(), 3);
    }
}
