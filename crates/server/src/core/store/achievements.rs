// SPDX-License-Identifier: MIT
//! Achievements per account and title, and who may see what an account plays.
//!
//! A record on the wire has 13 bytes in network order: the achievement's number, the time it was earned (Unix
//! seconds, 0 not yet) and the progress. Merging two machines' records never loses anything: the earliest time and
//! the greatest progress count.

use crate::Result;
use crate::core::store::Store;
use crate::titles::about::About;
use rusqlite::{Connection, OptionalExtension, params};
use std::collections::HashSet;

/// The bytes of one record.
pub const RECORD: usize = 13;
/// A clock may be this wrong, in seconds; an achievement from further ahead was earned now.
const AHEAD: i64 = 86_400;

/// An achievement of an account.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub number: u8,
    /// Unix time, 0 when it is not earned yet.
    pub earned: i64,
    pub progress: u32,
}

/// Adds a machine's records to an account's; false, and nothing is changed, when they are not the title's. `parts`:
/// the single parts of all the title's achievements one after the other ([`About::parts`]), as sets of bits.
pub fn merge(
    db: &Connection,
    title: &str,
    about: &About,
    account: i64,
    records: &[u8],
    parts: Option<&[u8]>,
    now: i64,
) -> Result<bool> {
    let (records, rest) = records.as_chunks::<RECORD>();
    if !rest.is_empty() || parts.is_some_and(|parts| parts.len() != about.parts()) {
        return Ok(false);
    }
    let mut new = Vec::new();
    let mut seen = HashSet::new();
    for &[number, a, b, c, d, e, f, g, h, i, j, k, l] in records {
        let earned = i64::from_be_bytes([a, b, c, d, e, f, g, h]);
        let progress = u32::from_be_bytes([i, j, k, l]);
        if about.achievement(number).is_none() || earned < 0 || !seen.insert(number) {
            return Ok(false);
        }
        new.push(Progress { number, earned: if earned > now + AHEAD { now } else { earned }, progress });
    }
    let change = db.unchecked_transaction()?;
    for Progress { number, earned, progress } in new {
        let mut own = parts.map_or_else(Vec::new, |parts| parts[range(about, number)].to_vec());
        let known: Option<Vec<u8>> = change
            .prepare_cached("SELECT parts FROM title_achievements WHERE account=? AND title=? AND achievement=?")?
            .query_row(params![account, title, number], |row| row.get(0))
            .optional()?;
        if let Some(known) = known {
            own.resize(own.len().max(known.len()), 0);
            own.iter_mut().zip(known).for_each(|(own, known)| *own |= known);
        }
        // What is known already costs no write to the disk.
        change
            .prepare_cached(
                "INSERT INTO title_achievements(account,title,achievement,earned,progress,parts) VALUES(?,?,?,?,?,?) \
                 ON CONFLICT(account,title,achievement) DO UPDATE SET \
                 earned=CASE WHEN earned=0 THEN excluded.earned WHEN excluded.earned=0 THEN earned \
                 ELSE min(earned, excluded.earned) END, \
                 progress=max(progress, excluded.progress), parts=excluded.parts \
                 WHERE progress < excluded.progress OR parts IS NOT excluded.parts \
                 OR excluded.earned != 0 AND (earned = 0 OR earned > excluded.earned)",
            )?
            .execute(params![account, title, number, earned, progress, own])?;
    }
    change.commit()?;
    Ok(true)
}

/// Where an achievement's parts are among those of all.
fn range(about: &About, number: u8) -> std::ops::Range<usize> {
    let mut start = 0;
    for achievement in about.achievements {
        if achievement.number == number {
            return start..start + achievement.parts;
        }
        start += achievement.parts;
    }
    0..0
}

/// An account's achievements that the title still has, by their numbers.
pub fn progress(db: &Connection, title: &str, about: &About, account: i64) -> Result<Vec<Progress>> {
    let mut query = db.prepare_cached(
        "SELECT achievement, earned, progress FROM title_achievements WHERE account=? AND title=? ORDER BY achievement",
    )?;
    let rows = query.query_map(params![account, title], |row| {
        Ok(Progress { number: row.get(0)?, earned: row.get(1)?, progress: row.get(2)? })
    })?;
    let mut all: Vec<Progress> = rows.collect::<rusqlite::Result<_>>()?;
    all.retain(|one| about.achievement(one.number).is_some());
    Ok(all)
}

/// The same as records, and the parts of all.
pub fn records(db: &Connection, title: &str, about: &About, account: i64) -> Result<(Vec<u8>, Vec<u8>)> {
    let mut parts = vec![0; about.parts()];
    if !parts.is_empty() {
        let mut query =
            db.prepare_cached("SELECT achievement, parts FROM title_achievements WHERE account=? AND title=?")?;
        let mut rows = query.query(params![account, title])?;
        while let Some(row) = rows.next()? {
            let own: Vec<u8> = row.get(1)?;
            parts[range(about, row.get(0)?)].iter_mut().zip(own).for_each(|(to, from)| *to = from);
        }
    }
    Ok((encode(&progress(db, title, about, account)?), parts))
}

pub fn encode(progress: &[Progress]) -> Vec<u8> {
    let record = |one: &Progress| [&[one.number][..], &one.earned.to_be_bytes(), &one.progress.to_be_bytes()].concat();
    progress.iter().flat_map(record).collect()
}

/// Who may see what an account plays and has earned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Audience {
    #[default]
    Friends,
    Everybody,
    Nobody,
}

impl Audience {
    /// As the games and the website write it.
    pub const NAMES: [(Self, &'static str); 3] =
        [(Self::Friends, "friends"), (Self::Everybody, "everybody"), (Self::Nobody, "nobody")];

    pub fn parse(name: &str) -> Option<Self> {
        Self::NAMES.iter().find(|(_, known)| *known == name).map(|(audience, _)| *audience)
    }

    pub fn name(self) -> &'static str {
        Self::NAMES.iter().find(|(audience, _)| *audience == self).map_or("friends", |(_, name)| name)
    }
}

impl Store {
    pub fn audience(&self, account: i64) -> Result<Audience> {
        let mut query = self.db.prepare_cached("SELECT audience FROM title_privacy WHERE account=?")?;
        let name: Option<String> = query.query_row([account], |row| row.get(0)).optional()?;
        // A word that only a later server knows: better too little than too much.
        Ok(name.map_or(Audience::Friends, |name| Audience::parse(&name).unwrap_or(Audience::Nobody)))
    }

    pub fn set_audience(&mut self, account: i64, audience: Audience) -> Result<()> {
        self.db.execute(
            "INSERT INTO title_privacy(account, audience) VALUES(?,?) \
             ON CONFLICT(account) DO UPDATE SET audience=excluded.audience",
            params![account, audience.name()],
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;
    use crate::titles::about::Achievement;

    static ABOUT: About = About {
        achievements: &[
            Achievement {
                number: 3,
                id: "a",
                title: "",
                text: "",
                grade: None,
                hidden: false,
                goal: 1,
                parts: 0,
                picture: b"",
            },
            Achievement {
                number: 7,
                id: "b",
                title: "",
                text: "",
                grade: None,
                hidden: false,
                goal: 9,
                parts: 2,
                picture: b"",
            },
        ],
        ..About::NOTHING
    };

    #[test]
    fn records_of_two_machines() {
        let mut store = test_store();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let id = store.create("fsw", "One", &verifier, Letters::AnyCase).unwrap().unwrap();
        let db = store.connection();
        let put = |list: &[Progress], parts: Option<&[u8]>| {
            merge(db, "one", &ABOUT, id, &encode(list), parts, 1_000_000).unwrap()
        };
        let one = |number, earned, progress| Progress { number, earned, progress };
        assert!(put(&[one(7, 0, 4), one(3, 5000, 1)], Some(&[1, 0])));
        assert!(put(&[one(7, 0, 2)], Some(&[2, 128])));
        assert!(put(&[one(7, 0, 2)], None), "without parts the known ones stay");
        assert!(put(&[one(3, 4000, 0)], None));
        let wanted = vec![one(3, 4000, 1), one(7, 0, 4)];
        assert_eq!(progress(db, "one", &ABOUT, id).unwrap(), wanted);
        assert_eq!(records(db, "one", &ABOUT, id).unwrap(), (encode(&wanted), vec![3, 128]));
        // A clock that is years ahead.
        assert!(put(&[one(7, 9_000_000_000, 9)], None));
        assert_eq!(progress(db, "one", &ABOUT, id).unwrap()[1], one(7, 1_000_000, 9));
        // What is wrong changes nothing, and other titles have their own.
        assert!(!put(&[one(3, 1, 9), one(4, 1, 9)], None));
        assert!(!put(&[one(3, 1, 9), one(3, 1, 9)], None));
        assert!(!put(&[one(3, -1, 9)], None));
        assert!(!put(&[one(3, 1, 9)], Some(&[1])));
        assert!(!merge(db, "one", &ABOUT, id, &[3; 14], None, 0).unwrap());
        assert_eq!(progress(db, "one", &ABOUT, id).unwrap()[0], one(3, 4000, 1));
        assert!(progress(db, "two", &ABOUT, id).unwrap().is_empty());
        assert!(progress(db, "one", &About::NOTHING, id).unwrap().is_empty(), "the title has them no more");
    }

    #[test]
    fn audiences() {
        let mut store = test_store();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let id = store.create("fsw", "One", &verifier, Letters::AnyCase).unwrap().unwrap();
        assert_eq!(store.audience(id).unwrap(), Audience::Friends);
        for (audience, name) in Audience::NAMES {
            store.set_audience(id, audience).unwrap();
            assert_eq!((store.audience(id).unwrap(), Audience::parse(name)), (audience, Some(audience)));
        }
        store.connection().execute("UPDATE title_privacy SET audience='later'", []).unwrap();
        assert_eq!(store.audience(id).unwrap(), Audience::Nobody);
    }
}
