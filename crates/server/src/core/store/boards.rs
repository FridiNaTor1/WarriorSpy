// SPDX-License-Identifier: MIT
//! Leaderboards: what each account has in all on a board, the single results it came from, and the order of players.
//!
//! The tables: `title_board_totals` has the totals, without the caps of the configuration; it does not need the
//! single results any more. `title_board_results` keeps the newest of those for each account, to look at and to take
//! back. `title_board_ids` has the id of every result that ever counted, so that none counts twice. `title_board_missing`
//! has the contents that games play and the configuration does not list. `title_board_games` has the session of every
//! result that named one: a game brings an account one result. `title_board_disputes` has who contradicted a kept result.

use crate::Result;
use crate::core::boards::{Boards, Numbers, Total};
use crate::core::store::order::{Place, VISIBLE, read_place};
use crate::core::store::{Relation, Store};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, params};
use serde_json::{Map, Value};
use std::cmp::Ordering;

/// What other machines of the same game say about a result.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mark {
    /// Nobody else handed in this game yet.
    #[default]
    Alone,
    /// Another account reports the same.
    Confirmed,
    /// Another account reports something else. Nobody but an administrator decides what that means.
    Disputed,
    /// It was disputed and an administrator found it to be fine. It stays so, whatever others say later.
    Settled,
}

impl Mark {
    fn from(number: i64) -> Self {
        match number {
            1 => Self::Confirmed,
            2 => Self::Disputed,
            3 => Self::Settled,
            _ => Self::Alone,
        }
    }
}

/// The digest of a result as another machine computes it, too.
pub type Digest = [u8; 8];

/// One game's result as an account hands it in.
#[derive(Clone, Debug, Default)]
pub struct NewResult {
    pub id: [u8; 16],
    pub board: u32,
    pub numbers: Numbers,
    pub seconds: i64,
    pub content: String,
    pub version: String,
    pub platform: String,
    /// The game that several players hand in; `None` without company.
    pub session: Option<[u8; 16]>,
    pub digest: Digest,
    /// What this machine saw of the other players: account and digest.
    pub witness: Vec<(i64, Digest)>,
}

/// A line of a board.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// From 1.
    pub rank: i64,
    pub account: i64,
    pub nick: String,
    pub games: i64,
    pub rating: i64,
    /// With the caps.
    pub numbers: Numbers,
}

/// Which lines of a board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// From this rank on.
    From(i64),
    /// The last ones.
    Bottom,
    /// This account in the middle.
    Around(i64),
    /// This account and its friends, from the nth of them on (from 1).
    Friends(i64, i64),
    /// This account alone.
    Player(i64),
}

/// A single result that is still kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kept {
    pub account: i64,
    pub nick: String,
    pub title: String,
    pub id: Vec<u8>,
    pub board: u32,
    pub time: i64,
    pub seconds: i64,
    /// Name and number of each column.
    pub columns: Vec<(String, i64)>,
    pub counters: Vec<i64>,
    pub content: String,
    pub version: String,
    pub platform: String,
    pub mark: Mark,
    /// Whose machines saw something else.
    pub contradicted: Vec<Contradiction>,
}

/// An account whose machine contradicts what others handed in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contradiction {
    pub account: i64,
    pub nick: String,
    /// How many of the kept results it contradicts, of all accounts.
    pub times: i64,
    /// How many of those are disputed still and nobody else contradicts.
    pub alone: i64,
}

/// How much there is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    /// Players on boards; one on three boards counts three times.
    pub totals: i64,
    pub results: i64,
    pub ids: i64,
    pub disputed: i64,
    /// All of it, estimated from the newest results.
    pub bytes: i64,
}

/// A board and content whose results are not counted at present, because the configuration does not list them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub title: String,
    pub board: u32,
    pub content: String,
    /// How often a result of it came; the same one may come again.
    pub times: i64,
    pub first: i64,
    pub last: i64,
}

/// The most of them that are kept. A client can send any text, so the rarest make room.
const MOST_MISSING: i64 = 200;

/// The numbers of the disputed results that account ?1 contradicts and nobody else.
const ALONE: &str = "SELECT d.number FROM title_board_disputes d JOIN title_board_results r ON r.number=d.number \
     WHERE d.by=?1 AND r.mark=2 AND NOT EXISTS(SELECT 1 FROM title_board_disputes o WHERE o.number=d.number AND o.by<>?1)";

fn write_columns(boards: &Boards, columns: &[i64]) -> String {
    let named = boards.columns.iter().zip(columns).map(|(column, &value)| (column.name.clone(), value.into()));
    Value::Object(named.collect::<Map<_, _>>()).to_string()
}

/// The numbers under the names of today's columns. One that came later is 0, one that is gone stays out.
fn read_numbers(boards: &Boards, columns: &str, counters: &str) -> Numbers {
    let columns: Map<String, Value> = serde_json::from_str(columns).unwrap_or_default();
    let mut counters: Vec<i64> = serde_json::from_str(counters).unwrap_or_default();
    counters.resize(boards.counters, 0);
    let value = |name: &str| columns.get(name).and_then(Value::as_i64).unwrap_or(0);
    Numbers { columns: boards.columns.iter().map(|column| value(&column.name)).collect(), counters }
}

fn write_counters(counters: &[i64]) -> String {
    Value::from(counters).to_string()
}

fn pack(witness: &[(i64, Digest)]) -> Vec<u8> {
    witness.iter().flat_map(|(account, digest)| [account.to_be_bytes(), *digest].concat()).collect()
}

/// The digest that `witness` has for `account`.
fn seen(witness: &[u8], account: i64) -> Option<&[u8]> {
    witness.as_chunks::<16>().0.iter().find(|entry| entry[..8] == account.to_be_bytes()).map(|entry| &entry[8..])
}

impl Store {
    /// Counts a result, unless this account handed it in before, or another one of the same session. Keeps the newest
    /// `keep` results of the account. Returns whether it counted now.
    pub fn hand_in(
        &mut self,
        title: &str,
        boards: &Boards,
        account: i64,
        new: &NewResult,
        keep: u64,
        now: i64,
    ) -> Result<bool> {
        let before = self.place(title, new.board, account)?;
        let change = self.db.transaction()?;
        let known = change
            .prepare_cached("INSERT OR IGNORE INTO title_board_ids(account,title,id) VALUES(?,?,?)")?
            .execute(params![account, title, new.id])?
            == 0;
        let again = new.session.is_some()
            && change
                .prepare_cached("INSERT OR IGNORE INTO title_board_games(account,title,session) VALUES(?,?,?)")?
                .execute(params![account, title, new.session])?
                == 0;
        if known || again {
            return Ok(false);
        }
        let (mark, contradicted) = compare(&change, title, account, new)?;
        change
            .prepare_cached(
                "INSERT INTO title_board_results(account,title,id,board,session,time,seconds,columns,counters,content,\
                 version,platform,digest,witness,mark) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            )?
            .execute(params![
                account,
                title,
                new.id,
                new.board,
                new.session,
                now,
                new.seconds,
                write_columns(boards, &new.numbers.columns),
                write_counters(&new.numbers.counters),
                new.content,
                new.version,
                new.platform,
                new.digest,
                pack(&new.witness),
                mark as i64
            ])?;
        let number = change.last_insert_rowid();
        for by in contradicted {
            change.execute("INSERT OR IGNORE INTO title_board_disputes(number,by) VALUES(?,?)", params![number, by])?;
        }
        let (games, mut totals) = totals(&change, title, boards, account, new.board)?.unwrap_or_default();
        totals.columns.resize(boards.columns.len(), 0);
        totals.counters.resize(boards.counters, 0);
        for ((total, &value), column) in totals.columns.iter_mut().zip(&new.numbers.columns).zip(&boards.columns) {
            *total = if column.total == Total::Best { value.max(*total) } else { total.saturating_add(value) };
        }
        for (total, &value) in totals.counters.iter_mut().zip(&new.numbers.counters) {
            *total = total.saturating_add(value);
        }
        put_totals(&change, title, boards, (account, new.board), games + 1, &totals, now)?;
        change
            .prepare_cached(
                "DELETE FROM title_board_results WHERE account=?1 AND title=?2 AND number <= (SELECT number FROM \
                 title_board_results WHERE account=?1 AND title=?2 ORDER BY number DESC LIMIT 1 OFFSET ?3)",
            )?
            .execute(params![account, title, keep.min(1 << 40).cast_signed()])?;
        change.commit()?;
        match self.place(title, new.board, account) {
            Ok(now) => self.moved(title, new.board, before, now),
            Err(_) => self.forget_order(), // it counted all the same
        }
        Ok(true)
    }

    /// Where an account stands: its rank.
    pub fn board_rank(&self, title: &str, board: u32, account: i64) -> Result<Option<i64>> {
        let Some(place) = self.place(title, board, account)? else { return Ok(None) };
        self.in_order(title, board, |order| rank(order, &place))
    }

    fn place(&self, title: &str, board: u32, account: i64) -> Result<Option<Place>> {
        let sql = format!(
            "SELECT behind, since, account FROM title_board_totals WHERE title=? AND board=? AND account=? AND {VISIBLE}"
        );
        let mut query = self.db.prepare_cached(&sql)?;
        Ok(query.query_row(params![title, board, account], read_place).optional()?)
    }

    /// The players on a board.
    pub fn board_size(&self, title: &str, board: u32) -> Result<i64> {
        self.in_order(title, board, |order| order.len() as i64)
    }

    /// At most `count` lines of a board, best first, and how many players the view has in all.
    pub fn board(&self, title: &str, boards: &Boards, board: u32, view: View, count: i64) -> Result<(i64, Vec<Line>)> {
        let size = self.board_size(title, board)?;
        let last = (size - count + 1).max(1);
        let first = match view {
            View::From(rank) => rank.max(1),
            View::Bottom => last,
            View::Around(account) => match self.board_rank(title, board, account)? {
                Some(rank) => (rank - count / 2).min(last).max(1),
                None => return Ok((size, Vec::new())),
            },
            View::Player(account) => {
                let place: Vec<Place> = self.place(title, board, account)?.into_iter().collect();
                return Ok((size, self.lines(title, boards, board, &place)?));
            }
            View::Friends(account, first) => {
                let mut places: Vec<Place> = Vec::new();
                places.extend(self.place(title, board, account)?);
                for (friend, _, relation) in self.friend_list(account)? {
                    if relation == Relation::Friend {
                        places.extend(self.place(title, board, friend)?);
                    }
                }
                places.sort_unstable();
                let shown = places.iter().skip((first.max(1) - 1) as usize).take(count.max(0) as usize);
                let shown: Vec<Place> = shown.copied().collect();
                return Ok((places.len() as i64, self.lines(title, boards, board, &shown)?));
            }
        };
        let from = (first - 1).min(size) as usize;
        let count = count.max(0) as usize;
        let shown =
            self.in_order(title, board, |order| order.iter().skip(from).take(count).copied().collect::<Vec<_>>())?;
        Ok((size, self.lines(title, boards, board, &shown)?))
    }

    /// The lines of some players, with their ranks.
    fn lines(&self, title: &str, boards: &Boards, board: u32, places: &[Place]) -> Result<Vec<Line>> {
        let ranks =
            self.in_order(title, board, |order| places.iter().map(|place| rank(order, place)).collect::<Vec<_>>())?;
        let sql = "SELECT t.account, a.nick, t.games, t.rating, t.columns, t.counters FROM title_board_totals t \
                   JOIN accounts a ON a.id=t.account WHERE t.account=? AND t.title=? AND t.board=?";
        let mut query = self.db.prepare_cached(sql)?;
        let mut out = Vec::new();
        for (place, rank) in places.iter().zip(ranks) {
            let Some(rank) = rank else { continue };
            out.extend(query.query_row(params![place.2, title, board], |row| line(boards, row, rank)).optional()?);
        }
        Ok(out)
    }

    /// Rates every total of a title anew: the configuration may have another rule since. The changed ones are written.
    pub fn rate_boards(&mut self, title: &str, boards: &Boards) -> Result<usize> {
        let change = self.db.transaction()?;
        let mut changed = Vec::new();
        {
            let mut query = change.prepare(
                "SELECT account, board, games, columns, counters, rating FROM title_board_totals WHERE title=?",
            )?;
            let mut rows = query.query([title])?;
            while let Some(row) = rows.next()? {
                let (columns, counters): (String, String) = (row.get(3)?, row.get(4)?);
                let rating = boards.rate(&read_numbers(boards, &columns, &counters), row.get(2)?);
                if rating != row.get::<_, i64>(5)? {
                    changed.push((row.get::<_, i64>(0)?, row.get::<_, u32>(1)?, rating));
                }
            }
        }
        for (account, board, rating) in &changed {
            change
                .prepare_cached(
                    "UPDATE title_board_totals SET rating=?, behind=? WHERE account=? AND title=? AND board=?",
                )?
                .execute(params![rating, -rating, account, title, board])?;
        }
        change.commit()?;
        self.forget_order();
        Ok(changed.len())
    }

    /// Notes a result that is not counted at present.
    pub fn not_counted(&mut self, title: &str, board: u32, content: &str, now: i64) -> Result<()> {
        let change = self.db.transaction()?;
        let known = change.execute(
            "UPDATE title_board_missing SET times=times+1, last=? WHERE title=? AND board=? AND content=?",
            params![now, title, board, content],
        )?;
        if known == 0 {
            change.execute(
                "DELETE FROM title_board_missing WHERE rowid IN \
                 (SELECT rowid FROM title_board_missing ORDER BY times DESC, last DESC LIMIT -1 OFFSET ?)",
                [MOST_MISSING - 1],
            )?;
            change.execute(
                "INSERT INTO title_board_missing VALUES(?1,?2,?3,1,?4,?4)",
                params![title, board, content, now],
            )?;
        }
        change.commit()?;
        Ok(())
    }

    /// Forgets what a title's configuration lists now.
    pub fn forget_listed(&mut self, title: &str, boards: &Boards) -> Result<()> {
        for missing in self.missing()?.iter().filter(|missing| missing.title == title) {
            if boards.takes(missing.board, &missing.content) {
                self.db.execute(
                    "DELETE FROM title_board_missing WHERE title=? AND board=? AND content=?",
                    params![title, missing.board, missing.content],
                )?;
            }
        }
        Ok(())
    }

    /// What games play and the configuration does not list, the most frequent first.
    pub fn missing(&self) -> Result<Vec<Missing>> {
        let mut query = self.db.prepare_cached(
            "SELECT title, board, content, times, first, last FROM title_board_missing ORDER BY times DESC, last DESC",
        )?;
        let rows = query.query_map([], |row| {
            Ok(Missing {
                title: row.get(0)?,
                board: row.get(1)?,
                content: row.get(2)?,
                times: row.get(3)?,
                first: row.get(4)?,
                last: row.get(5)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Takes one kept result back; `false` when there is none. Its id stays, so it cannot be handed in again.
    pub fn remove_result(&mut self, title: &str, boards: &Boards, account: i64, id: &[u8]) -> Result<bool> {
        let change = self.db.transaction()?;
        let found = change
            .query_row(
                "SELECT board, columns, counters FROM title_board_results WHERE account=? AND title=? AND id=?",
                params![account, title, id],
                |row| Ok((row.get::<_, u32>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)),
            )
            .optional()?;
        let Some((board, columns, counters)) = found else { return Ok(false) };
        change.execute(
            "DELETE FROM title_board_results WHERE account=? AND title=? AND id=?",
            params![account, title, id],
        )?;
        let gone = read_numbers(boards, &columns, &counters);
        if let Some((games, mut left)) = totals(&change, title, boards, account, board)? {
            if games <= 1 {
                change.execute(
                    "DELETE FROM title_board_totals WHERE account=? AND title=? AND board=?",
                    params![account, title, board],
                )?;
            } else {
                for (at, column) in boards.columns.iter().enumerate() {
                    left.columns[at] = match column.total {
                        Total::Sum => (left.columns[at] - gone.columns[at]).max(0),
                        Total::Best if gone.columns[at] < left.columns[at] => left.columns[at],
                        // The best one is gone: the best of the results that are still there.
                        Total::Best => best(&change, title, account, board, &column.name)?,
                    };
                }
                for (total, gone) in left.counters.iter_mut().zip(&gone.counters) {
                    *total = (*total - gone).max(0);
                }
                put_totals(&change, title, boards, (account, board), games - 1, &left, crate::core::clock::unix())?;
            }
        }
        change.commit()?;
        self.forget_order();
        Ok(true)
    }

    /// Takes an account off a title's boards; how many it was on. The ids stay.
    pub fn remove_from_boards(&mut self, title: &str, account: i64) -> Result<usize> {
        let change = self.db.transaction()?;
        change.execute("DELETE FROM title_board_results WHERE account=? AND title=?", params![account, title])?;
        let boards =
            change.execute("DELETE FROM title_board_totals WHERE account=? AND title=?", params![account, title])?;
        change.commit()?;
        self.forget_order();
        Ok(boards)
    }

    /// The boards an account is on: title, board, games and rating.
    pub fn boards_of(&self, account: i64) -> Result<Vec<(String, u32, i64, i64)>> {
        let mut query = self.db.prepare_cached(
            "SELECT title, board, games, rating FROM title_board_totals WHERE account=? ORDER BY title, board",
        )?;
        let rows = query.query_map([account], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The newest kept results of an account, or of everybody those that machines disagree about.
    pub fn kept_results(&self, account: Option<i64>, limit: i64, offset: i64) -> Result<Vec<Kept>> {
        let (which, value): (&str, &dyn ToSql) = match &account {
            Some(account) => ("r.account=?", account),
            None => ("r.mark=?", &(Mark::Disputed as i64)),
        };
        let mut query = self.db.prepare_cached(&format!(
            "SELECT r.account, a.nick, r.title, r.id, r.board, r.time, r.seconds, r.columns, r.counters, r.content, \
             r.version, r.platform, r.mark, r.number FROM title_board_results r JOIN accounts a ON a.id=r.account \
             WHERE {which} ORDER BY r.number DESC LIMIT ? OFFSET ?"
        ))?;
        let rows = query.query_map(params![value, limit, offset], |row| {
            let columns: Map<String, Value> = serde_json::from_str(&row.get::<_, String>(7)?).unwrap_or_default();
            let kept = Kept {
                account: row.get(0)?,
                nick: row.get(1)?,
                title: row.get(2)?,
                id: row.get(3)?,
                board: row.get(4)?,
                time: row.get(5)?,
                seconds: row.get(6)?,
                columns: columns.into_iter().map(|(name, value)| (name, value.as_i64().unwrap_or(0))).collect(),
                counters: serde_json::from_str(&row.get::<_, String>(8)?).unwrap_or_default(),
                content: row.get(9)?,
                version: row.get(10)?,
                platform: row.get(11)?,
                mark: Mark::from(row.get(12)?),
                contradicted: Vec::new(),
            };
            Ok((row.get::<_, i64>(13)?, kept))
        })?;
        let mut all: Vec<(i64, Kept)> = rows.collect::<rusqlite::Result<_>>()?;
        let mut who = self.db.prepare_cached("SELECT by FROM title_board_disputes WHERE number=? ORDER BY by")?;
        for (number, kept) in &mut all {
            let by: Vec<i64> = who.query_map([*number], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
            kept.contradicted = by.into_iter().map(|by| self.contradiction(by)).collect::<Result<_>>()?;
        }
        Ok(all.into_iter().map(|(_, kept)| kept).collect())
    }

    /// An administrator looked at a disputed result and it stays; `false` when there is no such one.
    pub fn settle(&mut self, title: &str, account: i64, id: &[u8]) -> Result<bool> {
        let sql = "UPDATE title_board_results SET mark=3 WHERE account=? AND title=? AND id=? AND mark=2";
        Ok(self.db.execute(sql, params![account, title, id])? > 0)
    }

    /// The same for all results that only this account contradicts, and for its own that nobody contradicts: they are
    /// disputed because of what it says of others. How many of others it were.
    pub fn settle_against(&mut self, by: i64) -> Result<usize> {
        let change = self.db.transaction()?;
        let others =
            change.execute(&format!("UPDATE title_board_results SET mark=3 WHERE number IN ({ALONE})"), [by])?;
        change.execute(
            "UPDATE title_board_results SET mark=3 WHERE account=? AND mark=2 \
             AND NOT EXISTS(SELECT 1 FROM title_board_disputes d WHERE d.number=title_board_results.number)",
            [by],
        )?;
        change.commit()?;
        Ok(others)
    }

    /// Whose machines contradict results that are disputed still, the most frequent first.
    pub fn contradicting(&self, limit: i64) -> Result<Vec<Contradiction>> {
        let mut query = self.db.prepare_cached(
            "SELECT d.by, COUNT(*) FROM title_board_disputes d JOIN title_board_results r ON r.number=d.number \
             WHERE r.mark=2 GROUP BY d.by ORDER BY 2 DESC, 1 LIMIT ?",
        )?;
        let by: Vec<i64> = query.query_map([limit], |row| row.get(0))?.collect::<rusqlite::Result<_>>()?;
        by.into_iter().map(|by| self.contradiction(by)).collect()
    }

    fn contradiction(&self, account: i64) -> Result<Contradiction> {
        let sql = format!(
            "SELECT nick, (SELECT COUNT(*) FROM title_board_disputes WHERE by=?1), \
             (SELECT COUNT(*) FROM ({ALONE})) FROM accounts WHERE id=?1"
        );
        let found = self.db.prepare_cached(&sql)?.query_row([account], |row| {
            Ok(Contradiction { account, nick: row.get(0)?, times: row.get(1)?, alone: row.get(2)? })
        });
        Ok(found?)
    }

    /// How much the boards hold, for the panel.
    pub fn board_sizes(&self) -> Result<Size> {
        let one = |sql: &str| self.db.query_row(sql, [], |row| row.get::<_, i64>(0));
        let (totals, results) =
            (one("SELECT COUNT(*) FROM title_board_totals")?, one("SELECT COUNT(*) FROM title_board_results")?);
        let ids = one("SELECT COUNT(*) FROM title_board_ids")?;
        let games = one("SELECT COUNT(*) FROM title_board_games")?;
        // What a row takes beside its texts: the record, its place in the indexes.
        let result = one("SELECT CAST(COALESCE(AVG(length(columns)+length(counters)+length(content)+length(version)\
             +length(platform)+length(witness)+COALESCE(length(replay),0)),0) AS INTEGER)+200 FROM \
             (SELECT * FROM title_board_results ORDER BY number DESC LIMIT 1000)")?;
        Ok(Size {
            totals,
            results,
            ids,
            disputed: one("SELECT COUNT(*) FROM title_board_results WHERE mark=2")?,
            bytes: results * result + ids * 40 + totals * 400 + games * 40,
        })
    }
}

/// The rank of a place, from 1.
fn rank(order: &[Place], place: &Place) -> Option<i64> {
    order.binary_search(place).ok().map(|at| at as i64 + 1)
}

fn line(boards: &Boards, row: &Row<'_>, rank: i64) -> rusqlite::Result<Line> {
    let (columns, counters): (String, String) = (row.get(4)?, row.get(5)?);
    let numbers = boards.shown(&read_numbers(boards, &columns, &counters));
    Ok(Line { rank, account: row.get(0)?, nick: row.get(1)?, games: row.get(2)?, rating: row.get(3)?, numbers })
}

fn totals(db: &Connection, title: &str, boards: &Boards, account: i64, board: u32) -> Result<Option<(i64, Numbers)>> {
    let mut query = db.prepare_cached(
        "SELECT games, columns, counters FROM title_board_totals WHERE account=? AND title=? AND board=?",
    )?;
    let found = query.query_row(params![account, title, board], |row| {
        let (columns, counters): (String, String) = (row.get(1)?, row.get(2)?);
        Ok((row.get(0)?, read_numbers(boards, &columns, &counters)))
    });
    Ok(found.optional()?)
}

fn put_totals(
    db: &Connection,
    title: &str,
    boards: &Boards,
    (account, board): (i64, u32),
    games: i64,
    totals: &Numbers,
    now: i64,
) -> Result<()> {
    let rating = boards.rate(totals, games);
    // Of two players with the same rating the one who had it first is ahead.
    db.prepare_cached(
        "INSERT INTO title_board_totals(account,title,board,games,columns,counters,rating,behind,since) \
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9) ON CONFLICT(account,title,board) DO UPDATE SET games=excluded.games, \
         columns=excluded.columns, counters=excluded.counters, rating=excluded.rating, behind=excluded.behind, \
         since=CASE WHEN rating=excluded.rating THEN since ELSE excluded.since END",
    )?
    .execute(params![
        account,
        title,
        board,
        games,
        write_columns(boards, &totals.columns),
        write_counters(&totals.counters),
        rating,
        -rating,
        now
    ])?;
    Ok(())
}

fn best(db: &Connection, title: &str, account: i64, board: u32, column: &str) -> Result<i64> {
    let mut query =
        db.prepare_cached("SELECT columns FROM title_board_results WHERE account=? AND title=? AND board=?")?;
    let mut best = 0;
    for columns in query.query_map(params![account, title, board], |row| row.get::<_, String>(0))? {
        let columns: Map<String, Value> = serde_json::from_str(&columns?).unwrap_or_default();
        best = best.max(columns.get(column).and_then(Value::as_i64).unwrap_or(0));
    }
    Ok(best)
}

/// Compares a result with what the others of the same game handed in, and marks theirs. Two reports that disagree
/// about either of the two are both disputed.
fn compare(db: &Connection, title: &str, account: i64, new: &NewResult) -> Result<(Mark, Vec<i64>)> {
    let Some(session) = new.session else { return Ok((Mark::Alone, Vec::new())) };
    let mine = pack(&new.witness);
    let others: Vec<(i64, i64, Vec<u8>, Vec<u8>)> = db
        .prepare_cached(
            "SELECT number, account, digest, witness FROM title_board_results \
             WHERE session=? AND title=? AND board=? AND account<>?",
        )?
        .query_map(params![session, title, new.board, account], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    let (mut mark, mut contradicted) = (Mark::Alone, Vec::new());
    let mut change = db.prepare_cached("UPDATE title_board_results SET mark=MAX(mark,?) WHERE number=?")?;
    for (number, other, digest, witness) in others {
        // What the other saw of this result, and this machine of the other's.
        let views = [(seen(&witness, account), new.digest.as_slice()), (seen(&mine, other), digest.as_slice())];
        let mut both = [Mark::Alone; 2];
        for (view, (saw, handed_in)) in both.iter_mut().zip(views) {
            *view = saw.map_or(Mark::Alone, |saw| match saw.cmp(handed_in) {
                Ordering::Equal => Mark::Confirmed,
                _ => Mark::Disputed,
            });
        }
        if both[0] == Mark::Disputed {
            contradicted.push(other);
        }
        if both[1] == Mark::Disputed {
            db.prepare_cached("INSERT OR IGNORE INTO title_board_disputes(number,by) VALUES(?,?)")?
                .execute(params![number, account])?;
        }
        if both.contains(&Mark::Disputed) {
            both = [Mark::Disputed; 2];
        }
        mark = if both[0] as i64 > mark as i64 { both[0] } else { mark };
        change.execute(params![both[1] as i64, number])?;
    }
    Ok((mark, contradicted))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::boards::example;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;

    const RACE: &str = "race";

    fn players(store: &mut Store, count: usize) -> Vec<i64> {
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let mut add = |n| store.create("race", &format!("Racer{n}"), &verifier, Letters::AnyCase).unwrap().unwrap();
        (0..count).map(&mut add).collect()
    }

    fn result(id: u8, columns: &str, counters: &str) -> NewResult {
        let numbers = example().parse(columns.as_bytes(), counters.as_bytes()).unwrap();
        NewResult { id: [id; 16], numbers, seconds: 60, digest: [id; 8], ..NewResult::default() }
    }

    fn give(store: &mut Store, account: i64, new: &NewResult, now: i64) -> bool {
        store.hand_in(RACE, &example(), account, new, 100, now).unwrap()
    }

    fn ranks(store: &Store, view: View, count: i64) -> (i64, Vec<(i64, i64)>) {
        let (size, lines) = store.board(RACE, &example(), 0, view, count).unwrap();
        (size, lines.iter().map(|line| (line.rank, line.account)).collect())
    }

    #[test]
    fn results_add_up_once() {
        let mut store = test_store();
        let id = players(&mut store, 1)[0];
        assert!(give(&mut store, id, &result(1, "500 1 0 2 40", "1 0 0 5"), 10));
        assert!(!give(&mut store, id, &result(1, "500 1 0 2 40", "1 0 0 5"), 11));
        assert!(give(&mut store, id, &result(2, "300 0 5 0 30", "0 0 0 5"), 12));
        let (size, lines) = store.board(RACE, &example(), 0, View::Player(id), 1).unwrap();
        let line = &lines[0];
        assert_eq!((size, line.rank, line.games, line.nick.as_str()), (1, 1, 2, "Racer0"));
        assert_eq!(line.numbers.columns, [800, 1, 5, 2, 40]);
        assert_eq!(line.numbers.counters, [1, 0, 0, 9]); // capped
        assert_eq!(line.rating, 400 + 2 + 1 - 2);
        // Another board and another title are others.
        assert_eq!(store.board_size(RACE, 12).unwrap(), 0);
        assert_eq!(store.board_size("other", 0).unwrap(), 0);
    }

    #[test]
    fn every_view_of_boards_of_any_size() {
        for count in [0_i64, 1, 7, 8, 16, 40] {
            let mut store = test_store();
            let ids = players(&mut store, count as usize + 1);
            // The first account has the lowest rating; the last one has none.
            for (n, &id) in ids[..count as usize].iter().enumerate() {
                assert!(give(&mut store, id, &result(1, &format!("{}", n * 3), ""), 5));
            }
            let best_first: Vec<_> = (1..=count).map(|rank| (rank, ids[(count - rank) as usize])).collect();
            let slice = |from: i64, to: i64| {
                best_first[(from.clamp(0, count) as usize)..(to.clamp(0, count) as usize)].to_vec()
            };
            assert_eq!(ranks(&store, View::From(1), 16), (count, slice(0, 16)));
            assert_eq!(ranks(&store, View::From(17), 16), (count, slice(16, 32)));
            assert_eq!(ranks(&store, View::Bottom, 16), (count, slice(count - 16, count)));
            assert_eq!(ranks(&store, View::Around(ids[count as usize]), 16), (count, vec![]));
            assert_eq!(ranks(&store, View::Player(ids[count as usize]), 16), (count, vec![]));
            for (rank, id) in best_first.clone() {
                let first = (rank - 1 - 8).min(count - 16).max(0);
                assert_eq!(ranks(&store, View::Around(id), 16), (count, slice(first, first + 16)), "{rank} of {count}");
                assert_eq!(ranks(&store, View::Player(id), 1), (count, vec![(rank, id)]));
            }
        }
    }

    #[test]
    fn who_was_there_first_is_ahead() {
        let mut store = test_store();
        let ids = players(&mut store, 3);
        for (n, id) in [2, 0, 1].into_iter().enumerate() {
            give(&mut store, ids[id], &result(1, "100", ""), 10 + n as i64);
        }
        let order = vec![(1, ids[2]), (2, ids[0]), (3, ids[1])];
        assert_eq!(ranks(&store, View::From(1), 9).1, order);
        // The same rating after one more game: still first.
        give(&mut store, ids[2], &result(2, "100", ""), 90);
        assert_eq!(ranks(&store, View::From(1), 9).1, order);
    }

    #[test]
    fn friends_have_their_ranks_among_all() {
        let mut store = test_store();
        let ids = players(&mut store, 6);
        for (n, &id) in ids[..5].iter().enumerate() {
            give(&mut store, id, &result(1, &format!("{}", 100 - n), ""), 5);
        }
        for friend in [ids[4], ids[0], ids[5]] {
            store.request_friend(ids[2], friend).unwrap();
            store.accept_friend(friend, ids[2]).unwrap();
        }
        store.request_friend(ids[2], ids[1]).unwrap(); // only asked
        let all = vec![(1, ids[0]), (3, ids[2]), (5, ids[4])];
        assert_eq!(ranks(&store, View::Friends(ids[2], 1), 16), (3, all.clone()));
        assert_eq!(ranks(&store, View::Friends(ids[2], 2), 1), (3, all[1..2].to_vec()));
        assert_eq!(ranks(&store, View::Friends(ids[5], 1), 16), (1, vec![(3, ids[2])]));
    }

    #[test]
    fn a_disabled_account_is_not_shown_and_comes_back() {
        let mut store = test_store();
        let ids = players(&mut store, 3);
        for (n, &id) in ids.iter().enumerate() {
            give(&mut store, id, &result(1, &format!("{}", 100 - n), ""), 5);
        }
        store.set_disabled(ids[0], true).unwrap();
        assert_eq!(ranks(&store, View::From(1), 9), (2, vec![(1, ids[1]), (2, ids[2])]));
        assert_eq!(ranks(&store, View::Player(ids[2]), 9), (2, vec![(2, ids[2])]));
        assert_eq!(ranks(&store, View::Player(ids[0]), 9), (2, vec![]));
        store.set_disabled(ids[0], false).unwrap();
        assert_eq!(ranks(&store, View::Player(ids[2]), 9), (3, vec![(3, ids[2])]));
    }

    #[test]
    fn old_results_go_and_the_totals_stay() {
        let mut store = test_store();
        let id = players(&mut store, 1)[0];
        for n in 0..20 {
            assert!(store.hand_in(RACE, &example(), id, &result(n, "10", ""), 5, 100).unwrap());
        }
        assert_eq!(store.kept_results(Some(id), 100, 0).unwrap().len(), 5);
        let line = store.board(RACE, &example(), 0, View::Player(id), 1).unwrap().1.remove(0);
        assert_eq!((line.games, line.numbers.columns[0]), (20, 200));
        // One whose result is not kept any more still does not count again.
        assert!(!store.hand_in(RACE, &example(), id, &result(0, "10", ""), 5, 100).unwrap());
        let size = store.board_sizes().unwrap();
        assert_eq!((size.totals, size.results, size.ids, size.disputed), (1, 5, 20, 0));
        assert!((1000..5000).contains(&size.bytes), "{}", size.bytes);
        // Without room for any.
        store.hand_in(RACE, &example(), id, &result(99, "10", ""), 0, 100).unwrap();
        assert_eq!(store.kept_results(Some(id), 100, 0).unwrap().len(), 0);
    }

    #[test]
    fn results_can_be_taken_back() {
        let mut store = test_store();
        let id = players(&mut store, 1)[0];
        let first = result(1, "100 1 0 0 40", "1");
        give(&mut store, id, &first, 5);
        let before = store.board(RACE, &example(), 0, View::Player(id), 1).unwrap().1.remove(0);
        give(&mut store, id, &result(2, "900 5 0 1 90", "9"), 6);
        assert!(store.remove_result(RACE, &example(), id, &[2; 16]).unwrap());
        assert_eq!(store.board(RACE, &example(), 0, View::Player(id), 1).unwrap().1, [before]);
        assert!(!store.remove_result(RACE, &example(), id, &[2; 16]).unwrap());
        assert!(!give(&mut store, id, &result(2, "900 5 0 1 90", "9"), 7), "it cannot come again");
        assert!(store.remove_result(RACE, &example(), id, &[1; 16]).unwrap());
        assert_eq!(store.board_size(RACE, 0).unwrap(), 0);

        give(&mut store, id, &result(3, "5", ""), 8);
        assert_eq!(store.boards_of(id).unwrap(), [(RACE.to_owned(), 0, 1, 5)]);
        assert_eq!(store.remove_from_boards(RACE, id).unwrap(), 1);
        assert_eq!((store.boards_of(id).unwrap(), store.kept_results(Some(id), 9, 0).unwrap()), (vec![], vec![]));
        assert!(!give(&mut store, id, &result(3, "5", ""), 9));
    }

    #[test]
    fn another_rule_rates_all_again() {
        let mut store = test_store();
        let ids = players(&mut store, 2);
        give(&mut store, ids[0], &result(1, "100 0 0 0 1", ""), 5);
        give(&mut store, ids[1], &result(1, "50 0 0 0 3000", ""), 5);
        assert_eq!(store.rate_boards(RACE, &example()).unwrap(), 0);
        let other = crate::core::boards::EXAMPLE
            .replace("score/games + 2*gold + bronze/4 - fouls", "lap")
            .replace("score 0-1000,", "new 0-5, score 0-1000,");
        let ini = crate::core::ini::Ini::parse(&other).unwrap();
        let other = Boards::read(ini.section("title:race").unwrap()).unwrap().unwrap();
        assert_eq!(store.rate_boards(RACE, &other).unwrap(), 2);
        let (_, lines) = store.board(RACE, &other, 0, View::From(1), 9).unwrap();
        assert_eq!((lines[0].account, lines[0].rating), (ids[1], 3000));
        assert_eq!(lines[1].numbers.columns, [0, 100, 0, 0, 0, 1]);
    }

    /// The marks of everybody's results of one game, in the accounts' order.
    fn marks(store: &Store, ids: &[i64]) -> Vec<Mark> {
        ids.iter().map(|&id| store.kept_results(Some(id), 1, 0).unwrap()[0].mark).collect()
    }

    #[test]
    fn machines_of_the_same_game_confirm_or_dispute() {
        use Mark::{Alone, Confirmed, Disputed};
        // (what A handed in, what A saw of B, what B handed in, what B saw of A)
        for (told, expected) in [
            ([1, 2, 2, 1], [Confirmed, Confirmed]),
            ([9, 2, 2, 1], [Disputed, Disputed]), // A handed in something else than B saw
            ([1, 9, 2, 1], [Disputed, Disputed]),
            ([1, 0, 2, 0], [Alone, Alone]), // neither says anything about the other
            ([1, 0, 2, 1], [Confirmed, Alone]),
        ] {
            for turned in [false, true] {
                let mut store = test_store();
                let ids = players(&mut store, 2);
                let new = |own: u8, saw: u8, other: i64| NewResult {
                    session: Some([7; 16]),
                    digest: [own; 8],
                    witness: if saw == 0 { vec![] } else { vec![(other, [saw; 8])] },
                    ..result(1, "10", "")
                };
                let mut reports =
                    vec![(ids[0], new(told[0], told[1], ids[1])), (ids[1], new(told[2], told[3], ids[0]))];
                if turned {
                    reports.reverse();
                }
                for (id, new) in &reports {
                    assert!(give(&mut store, *id, new, 5));
                }
                assert_eq!(marks(&store, &ids), expected, "{told:?} {turned}");
                let disputed = expected[0] == Disputed;
                assert_eq!(store.kept_results(None, 9, 0).unwrap().len(), if disputed { 2 } else { 0 });
                // It counts all the same.
                assert_eq!(store.board_size(RACE, 0).unwrap(), 2);
            }
        }
    }

    #[test]
    fn one_of_three_that_disagrees_is_seen() {
        let mut store = test_store();
        let ids = players(&mut store, 3);
        let honest: Vec<(i64, Digest)> = ids.iter().map(|&id| (id, [id as u8; 8])).collect();
        for (n, &id) in ids.iter().enumerate() {
            let digest = if n == 2 { [99; 8] } else { [id as u8; 8] };
            let new = NewResult { session: Some([7; 16]), digest, witness: honest.clone(), ..result(1, "10", "") };
            give(&mut store, id, &new, 5);
        }
        // Everybody disagrees with the third one.
        assert_eq!(marks(&store, &ids), [Mark::Disputed; 3]);
    }

    #[test]
    fn one_result_for_a_session() {
        let mut store = test_store();
        let ids = players(&mut store, 2);
        let of = |id: u8, session: Option<[u8; 16]>| NewResult { session, ..result(id, "10", "") };
        assert!(give(&mut store, ids[0], &of(1, Some([7; 16])), 5));
        assert!(!give(&mut store, ids[0], &of(2, Some([7; 16])), 5), "another id for the same game");
        assert!(give(&mut store, ids[0], &of(2, Some([8; 16])), 5), "the next game of the evening");
        assert!(!give(&mut store, ids[0], &of(1, Some([9; 16])), 5), "the same victory in another game");
        assert!(give(&mut store, ids[1], &of(1, Some([7; 16])), 5));
        assert!(give(&mut store, ids[1], &of(2, None), 5) && give(&mut store, ids[1], &of(3, None), 5));
        assert_eq!(ranks(&store, View::Player(ids[0]), 1).0, 2);
        // Also when the result itself is not kept any more, or was taken back.
        store.remove_result(RACE, &example(), ids[0], &[1; 16]).unwrap();
        assert!(!give(&mut store, ids[0], &of(4, Some([7; 16])), 5));
    }

    /// The order in memory is the database's, whatever happens in between.
    #[test]
    fn the_order_follows_every_change() {
        let mut store = test_store();
        let ids = players(&mut store, 30);
        let mut seed = 7_u64;
        for step in 0..400_u32 {
            seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            let pick = (seed >> 33) as usize;
            let id = ids[pick % ids.len()];
            match pick % 23 {
                0 => store.set_disabled(id, true).unwrap(),
                1 | 2 => store.set_disabled(id, false).unwrap(),
                3 => drop(store.remove_from_boards(RACE, id).unwrap()),
                4 => {
                    let kept = store.kept_results(Some(id), 1, 0).unwrap();
                    kept.iter().for_each(|kept| assert!(store.remove_result(RACE, &example(), id, &kept.id).unwrap()));
                }
                _ => {
                    let mut new = result(0, &format!("{}", pick % 50), "");
                    new.id[..4].copy_from_slice(&step.to_be_bytes());
                    assert!(give(&mut store, id, &new, i64::from(step / 9)));
                }
            }
            let held = store.in_order(RACE, 0, <[Place]>::to_vec).unwrap();
            store.forget_order();
            assert_eq!(held, store.in_order(RACE, 0, <[Place]>::to_vec).unwrap(), "step {step}");
        }
    }

    #[test]
    fn what_an_administrator_finds_to_be_fine() {
        let mut store = test_store();
        let ids = players(&mut store, 4);
        let (eve, ada, bob, cid) = (ids[0], ids[1], ids[2], ids[3]);
        // Eve's machine says something wrong about whoever plays with it, their machines are right about Eve.
        for (game, honest) in [(1, ada), (2, bob), (3, ada)] {
            let of = |own: u8, other: i64, saw: u8| NewResult {
                session: Some([game; 16]),
                digest: [own; 8],
                witness: vec![(other, [saw; 8])],
                ..result(game, "10", "")
            };
            give(&mut store, honest, &of(1, eve, 2), 5);
            give(&mut store, eve, &of(2, honest, 99), 5);
            if game == 3 {
                // Another one contradicts Ada as well.
                give(&mut store, cid, &of(3, ada, 98), 5);
            }
        }
        assert_eq!(store.kept_results(None, 99, 0).unwrap().len(), 7);
        let who = store.contradicting(9).unwrap();
        let found: Vec<_> = who.iter().map(|by| (by.account, by.nick.as_str(), by.times, by.alone)).collect();
        assert_eq!(found, [(eve, "Racer0", 3, 2), (cid, "Racer3", 1, 0)]);
        assert_eq!(store.settle_against(eve).unwrap(), 2);
        let left = store.kept_results(None, 99, 0).unwrap();
        assert_eq!(left.iter().map(|kept| kept.account).collect::<Vec<_>>(), [cid, ada]);
        let by: Vec<i64> = left[1].contradicted.iter().map(|by| by.account).collect();
        assert_eq!(by, [eve, cid]);
        assert!(store.settle(RACE, ada, &left[1].id).unwrap());
        assert!(!store.settle(RACE, ada, &left[1].id).unwrap(), "it is not disputed any more");
        // Nobody can dispute it again.
        let late = NewResult { session: Some([3; 16]), witness: vec![(ada, [97; 8])], ..result(9, "10", "") };
        give(&mut store, bob, &late, 5);
        assert_eq!(store.kept_results(Some(ada), 1, 0).unwrap()[0].mark, Mark::Settled);
        assert_eq!(store.contradicting(9).unwrap(), []);
    }

    #[test]
    fn contents_that_are_not_listed() {
        let mut store = test_store();
        for n in 0..MOST_MISSING + 50 {
            store.not_counted(RACE, 0, "real", n).unwrap();
            store.not_counted(RACE, 0, &format!("junk{n}"), n).unwrap();
        }
        let missing = store.missing().unwrap();
        assert_eq!(missing.len() as i64, MOST_MISSING);
        assert_eq!((missing[0].content.as_str(), missing[0].times, missing[0].first), ("real", MOST_MISSING + 50, 0));
        assert_eq!(missing[1].content, format!("junk{}", MOST_MISSING + 49));
        store.not_counted("other", 0, "real", 1).unwrap();
        store.forget_listed(RACE, &example()).unwrap();
        let left = store.missing().unwrap();
        assert_eq!((left.len(), left[0].title.as_str()), (1, "other"));
    }

    #[test]
    fn a_full_disk_counts_nothing() {
        let mut store = test_store();
        let id = players(&mut store, 1)[0];
        crate::core::store::fill(&store).unwrap();
        let error = store.hand_in(RACE, &example(), id, &result(1, "10", ""), 5, 5).unwrap_err();
        assert!(error.cannot_store());
        store.db.pragma_update(None, "query_only", 0).unwrap();
        assert!(give(&mut store, id, &result(1, "10", ""), 5));
    }

    #[test]
    fn a_disk_without_room_for_the_journal_counts_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("accounts.sqlite3");
        let id = players(&mut Store::open(&path).unwrap(), 1)[0];
        // The journal cannot be made: its name leads into a folder that is not there.
        let journal = folder.path().join("accounts.sqlite3-journal");
        std::fs::remove_file(&journal).unwrap();
        let mut store = Store::connect(&path).unwrap();
        std::os::unix::fs::symlink(folder.path().join("none/journal"), &journal).unwrap();
        let error = store.hand_in(RACE, &example(), id, &result(1, "10", ""), 5, 5).unwrap_err();
        assert!(error.cannot_store(), "{error}");
        std::fs::remove_file(&journal).unwrap();
        assert!(give(&mut store, id, &result(1, "10", ""), 5));
    }
}
