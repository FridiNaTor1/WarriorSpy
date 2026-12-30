// SPDX-License-Identifier: MIT
//! The players of each leaderboard in their order, in memory. Counting along an index of the database takes tens of
//! milliseconds on a board with 100 000 players, on the thread that signs people in; here a rank is a search and a page
//! is a slice. A board is read when somebody first asks for it (24 bytes a player) and follows every result after that.
//! Changes that move many, or that another program makes in the file, let it be read again.

use crate::Result;
use crate::core::store::{Relation, Store, View};
use rusqlite::types::{Assign, ToSql};
use rusqlite::{OptionalExtension, Row, params};
use std::collections::HashMap;

/// What orders a board: the negated rating (of a named board: what makes the better score the smaller number), since
/// when, and the account.
pub(super) type Place = (i64, i64, i64);

/// A board of a title: one with a number and totals (boards.rs), or one with a name and each player's best score
/// (scores.rs).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Which<'a> {
    Number(u32),
    Name(&'a str),
}

impl From<u32> for Which<'_> {
    fn from(number: u32) -> Self {
        Self::Number(number)
    }
}

impl Which<'_> {
    pub(super) fn table(self) -> &'static str {
        match self {
            Self::Number(_) => "title_board_totals",
            Self::Name(_) => "title_board_scores",
        }
    }

    /// Among the boards in memory. No board has an empty name.
    fn key(self, title: &str) -> (String, u32, String) {
        match self {
            Self::Number(number) => (title.into(), number, String::new()),
            Self::Name(name) => (title.into(), 0, name.into()),
        }
    }
}

impl ToSql for Which<'_> {
    fn to_sql(&self, to: Assign<'_>) -> rusqlite::Result<()> {
        match self {
            Self::Number(number) => number.to_sql(to),
            Self::Name(name) => name.to_sql(to),
        }
    }
}

/// A place and its rank, from 1.
pub(super) type Ranked = (i64, Place);

#[derive(Default)]
pub(super) struct Orders {
    /// SQLite's number for the last change that another connection made.
    version: i64,
    boards: HashMap<(String, u32, String), Vec<Place>>,
}

/// Accounts that an administrator disabled are not on the boards.
pub(super) const VISIBLE: &str = "account NOT IN (SELECT id FROM accounts WHERE disabled=1)";

pub(super) fn read_place(row: &Row<'_>) -> rusqlite::Result<Place> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

impl Store {
    /// Gives `look` the players of a board, best first.
    pub(super) fn in_order<'a, T>(
        &self,
        title: &str,
        board: impl Into<Which<'a>>,
        look: impl FnOnce(&[Place]) -> T,
    ) -> Result<T> {
        let board = board.into();
        let version = self.db.prepare_cached("PRAGMA data_version")?.query_row([], |row| row.get(0))?;
        let mut orders = self.orders.borrow_mut();
        if orders.version != version {
            *orders = Orders { version, ..Orders::default() };
        }
        let key = board.key(title);
        if let Some(order) = orders.boards.get(&key) {
            return Ok(look(order));
        }
        let order = self
            .db
            .prepare_cached(&format!(
                "SELECT behind, since, account FROM {} WHERE title=? AND board=? AND {VISIBLE} \
                 ORDER BY behind, since, account",
                board.table()
            ))?
            .query_map(params![title, board], read_place)?
            .collect::<rusqlite::Result<Vec<Place>>>()?;
        let seen = look(&order);
        orders.boards.insert(key, order);
        Ok(seen)
    }

    /// An account went from one place to another, or came to its first.
    pub(super) fn moved(&self, title: &str, board: Which<'_>, from: Option<Place>, to: Option<Place>) {
        if let Some(order) = self.orders.borrow_mut().boards.get_mut(&board.key(title)) {
            if let Some(Ok(at)) = from.map(|place| order.binary_search(&place)) {
                order.remove(at);
            }
            if let Some(place) = to
                && let Err(at) = order.binary_search(&place)
            {
                order.insert(at, place);
            }
        }
    }

    /// Where an account stands on a board.
    pub(super) fn place(&self, title: &str, board: Which<'_>, account: i64) -> Result<Option<Place>> {
        let sql = format!(
            "SELECT behind, since, account FROM {} WHERE title=? AND board=? AND account=? AND {VISIBLE}",
            board.table()
        );
        let mut query = self.db.prepare_cached(&sql)?;
        Ok(query.query_row(params![title, board, account], read_place).optional()?)
    }

    /// The rank of an account, from 1.
    pub(super) fn rank(&self, title: &str, board: Which<'_>, account: i64) -> Result<Option<i64>> {
        let Some(place) = self.place(title, board, account)? else { return Ok(None) };
        self.in_order(title, board, |order| rank(order, &place))
    }

    /// At most `count` places of a board with their ranks, best first, and how many players the view has in all.
    pub(super) fn places(&self, title: &str, board: Which<'_>, view: View, count: i64) -> Result<(i64, Vec<Ranked>)> {
        let size = self.in_order(title, board, |order| order.len() as i64)?;
        let last = (size - count + 1).max(1);
        let first = match view {
            View::From(rank) => rank.max(1),
            View::Bottom => last,
            View::Around(account) => match self.rank(title, board, account)? {
                Some(rank) => (rank - count / 2).min(last).max(1),
                None => return Ok((size, Vec::new())),
            },
            View::Player(account) => {
                let place: Vec<Place> = self.place(title, board, account)?.into_iter().collect();
                return Ok((size, self.ranked(title, board, &place)?));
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
                return Ok((places.len() as i64, self.ranked(title, board, &shown)?));
            }
        };
        let from = (first - 1).min(size) as usize;
        let shown = self.in_order(title, board, |order| {
            let shown = order.iter().enumerate().skip(from).take(count.max(0) as usize);
            shown.map(|(at, place)| (at as i64 + 1, *place)).collect::<Vec<_>>()
        })?;
        Ok((size, shown))
    }

    fn ranked(&self, title: &str, board: Which<'_>, places: &[Place]) -> Result<Vec<Ranked>> {
        self.in_order(title, board, |order| {
            places.iter().filter_map(|place| Some((rank(order, place)?, *place))).collect()
        })
    }

    /// The boards are read again when somebody asks for them.
    pub(super) fn forget_order(&self) {
        self.orders.borrow_mut().boards.clear();
    }
}

/// The rank of a place, from 1.
fn rank(order: &[Place], place: &Place) -> Option<i64> {
    order.binary_search(place).ok().map(|at| at as i64 + 1)
}
