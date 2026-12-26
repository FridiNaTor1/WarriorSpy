// SPDX-License-Identifier: MIT
//! The players of each leaderboard in their order, in memory. Counting along an index of the database takes tens of
//! milliseconds on a board with 100 000 players, on the thread that signs people in; here a rank is a search and a page
//! is a slice. A board is read when somebody first asks for it (24 bytes a player) and follows every result after that.
//! Changes that move many, or that another program makes in the file, let it be read again.

use crate::Result;
use crate::core::store::Store;
use rusqlite::{Row, params};
use std::collections::HashMap;

/// What orders a board: the negated rating, since when, and the account.
pub(super) type Place = (i64, i64, i64);

#[derive(Default)]
pub(super) struct Orders {
    /// SQLite's number for the last change that another connection made.
    version: i64,
    boards: HashMap<(String, u32), Vec<Place>>,
}

/// Accounts that an administrator disabled are not on the boards.
pub(super) const VISIBLE: &str = "account NOT IN (SELECT id FROM accounts WHERE disabled=1)";

pub(super) fn read_place(row: &Row<'_>) -> rusqlite::Result<Place> {
    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
}

impl Store {
    /// Gives `look` the players of a board, best first.
    pub(super) fn in_order<T>(&self, title: &str, board: u32, look: impl FnOnce(&[Place]) -> T) -> Result<T> {
        let version = self.db.prepare_cached("PRAGMA data_version")?.query_row([], |row| row.get(0))?;
        let mut orders = self.orders.borrow_mut();
        if orders.version != version {
            *orders = Orders { version, ..Orders::default() };
        }
        let key = (title.to_owned(), board);
        if let Some(order) = orders.boards.get(&key) {
            return Ok(look(order));
        }
        let order = self
            .db
            .prepare_cached(&format!(
                "SELECT behind, since, account FROM title_board_totals WHERE title=? AND board=? AND {VISIBLE} \
                 ORDER BY behind, since, account"
            ))?
            .query_map(params![title, board], read_place)?
            .collect::<rusqlite::Result<Vec<Place>>>()?;
        let seen = look(&order);
        orders.boards.insert(key, order);
        Ok(seen)
    }

    /// An account went from one place to another, or came to its first.
    pub(super) fn moved(&self, title: &str, board: u32, from: Option<Place>, to: Option<Place>) {
        if let Some(order) = self.orders.borrow_mut().boards.get_mut(&(title.to_owned(), board)) {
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

    /// The boards are read again when somebody asks for them.
    pub(super) fn forget_order(&self) {
        self.orders.borrow_mut().boards.clear();
    }
}
