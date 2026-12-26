// SPDX-License-Identifier: MIT
//! Server settings (the news message) and the log of admin actions.

use crate::Result;
use crate::core::clock;
use crate::core::store::Store;
use rusqlite::{OptionalExtension, params};

/// The news message of a new database; an empty text hides the games' ticker.
pub const DEFAULT_NEWS: &str = "Also Check out our website! at warriorspy.fridinator.fo";

/// One admin action, with the current names.
#[derive(Clone, Debug)]
pub struct AdminEntry {
    pub time: i64,
    /// 0: the command line.
    pub admin: i64,
    pub admin_nick: Option<String>,
    pub action: String,
    pub target: Option<i64>,
    pub target_nick: Option<String>,
    pub detail: String,
}

fn news_key(title: Option<&str>) -> String {
    title.map_or_else(|| "news".into(), |title| format!("news:{title}"))
}

fn older_key(title: &str) -> String {
    format!("older:{title}")
}

impl Store {
    /// Whether an administrator lets versions play that the title's newest release would end (`newest_only`).
    pub fn older_allowed(&self, title: &str) -> Result<bool> {
        let mut query = self.db.prepare_cached("SELECT value FROM settings WHERE key=?")?;
        let value: Option<String> = query.query_row([older_key(title)], |row| row.get(0)).optional()?;
        Ok(value.as_deref() == Some("1"))
    }

    pub fn allow_older(&mut self, title: &str, allow: bool) -> Result<()> {
        let value = if allow { "1" } else { "0" };
        self.db.execute("INSERT OR REPLACE INTO settings VALUES(?,?)", [&older_key(title), value])?;
        Ok(())
    }

    /// The message for every title, or with `title` that title's own message (else the one for every title).
    pub fn news(&self, title: Option<&str>) -> Result<String> {
        let mut query = self.db.prepare_cached("SELECT value FROM settings WHERE key=?")?;
        if title.is_some()
            && let Some(own) = query.query_row([news_key(title)], |row| row.get(0)).optional()?
        {
            return Ok(own);
        }
        Ok(query.query_row([news_key(None)], |row| row.get(0)).optional()?.unwrap_or_default())
    }

    pub fn set_news(&mut self, title: Option<&str>, text: &str) -> Result<()> {
        self.db.execute("INSERT OR REPLACE INTO settings VALUES(?,?)", [&news_key(title), text])?;
        Ok(())
    }

    pub fn log_admin(&mut self, admin: i64, action: &str, target: Option<i64>, detail: &str) -> Result<()> {
        self.db.execute(
            "INSERT INTO admin_log(time,admin,action,target,detail) VALUES(?,?,?,?,?)",
            params![clock::unix(), admin, action, target, detail],
        )?;
        Ok(())
    }

    /// Newest first.
    pub fn admin_log(&self, limit: i64, offset: i64) -> Result<Vec<AdminEntry>> {
        let mut query = self.db.prepare_cached(
            "SELECT l.time, l.admin, a.nick, l.action, l.target, t.nick, l.detail FROM admin_log l \
             LEFT JOIN accounts a ON a.id = l.admin LEFT JOIN accounts t ON t.id = l.target \
             ORDER BY l.id DESC LIMIT ? OFFSET ?",
        )?;
        let rows = query.query_map([limit, offset], |row| {
            Ok(AdminEntry {
                time: row.get(0)?,
                admin: row.get(1)?,
                admin_nick: row.get(2)?,
                action: row.get(3)?,
                target: row.get(4)?,
                target_nick: row.get(5)?,
                detail: row.get(6)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn admin_log_count(&self) -> Result<i64> {
        Ok(self.db.query_row("SELECT COUNT(*) FROM admin_log", [], |row| row.get(0))?)
    }
}

#[cfg(test)]
mod tests {
    use crate::core::store::{DEFAULT_NEWS, test_store};

    #[test]
    fn a_title_may_have_its_own_news() {
        let mut store = test_store();
        assert_eq!(store.news(Some("fsw")).unwrap(), DEFAULT_NEWS);
        store.set_news(Some("fsw2"), "").unwrap();
        store.set_news(None, "Hello").unwrap();
        assert_eq!((store.news(Some("fsw")).unwrap(), store.news(Some("fsw2")).unwrap()), ("Hello".into(), "".into()));
    }

    #[test]
    fn admin_log() {
        let mut store = test_store();
        store.log_admin(0, "news", None, "text").unwrap();
        store.log_admin(9, "disable", Some(4), "").unwrap();
        let entries = store.admin_log(1, 0).unwrap();
        assert_eq!((entries.len(), entries[0].action.as_str(), entries[0].target), (1, "disable", Some(4)));
        assert_eq!(store.admin_log(5, 1).unwrap()[0].detail, "text");
        assert_eq!(store.admin_log_count().unwrap(), 2);
    }
}
