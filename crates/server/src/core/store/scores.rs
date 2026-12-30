// SPDX-License-Identifier: MIT
//! The boards with names ([`crate::core::scores`]): the best score of each account, and when it came.

use crate::Result;
use crate::core::scores::Rule;
use crate::core::store::order::Which;
use crate::core::store::{Store, View};
use rusqlite::{OptionalExtension, params};

/// A player's best score.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Score {
    pub account: i64,
    pub nick: String,
    pub value: i64,
    pub version: String,
    pub platform: String,
    pub time: i64,
}

/// What an account handed in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NewScore {
    pub value: i64,
    pub version: String,
    pub platform: String,
}

/// What became of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Handed {
    /// It is better than what the account had.
    pub better: bool,
    pub best: i64,
    /// `None`: the account is not shown.
    pub rank: Option<i64>,
    pub players: i64,
}

impl Store {
    /// Keeps a score when it is better than the account's own. The same score again changes nothing, so a game may
    /// hand one in twice.
    pub fn hand_in_score(
        &mut self,
        title: &str,
        board: &str,
        rule: Rule,
        account: i64,
        new: &NewScore,
        now: i64,
    ) -> Result<Handed> {
        let which = Which::Name(board);
        let before = self.place(title, which, account)?;
        let better = self
            .db
            .prepare_cached(
                "INSERT INTO title_board_scores(account,title,board,value,behind,since,version,platform) \
                 VALUES(?,?,?,?,?,?,?,?) ON CONFLICT(account,title,board) DO UPDATE SET value=excluded.value, \
                 behind=excluded.behind, since=excluded.since, version=excluded.version, platform=excluded.platform \
                 WHERE excluded.behind < behind",
            )?
            .execute(params![
                account,
                title,
                board,
                new.value,
                rule.behind(new.value),
                now,
                new.version,
                new.platform
            ])?
            > 0;
        if better {
            match self.place(title, which, account) {
                Ok(now) => self.moved(title, which, before, now),
                Err(_) => self.forget_order(), // it is kept all the same
            }
        }
        let best = self
            .db
            .prepare_cached("SELECT value FROM title_board_scores WHERE account=? AND title=? AND board=?")?
            .query_row(params![account, title, board], |row| row.get(0))?;
        let players = self.in_order(title, which, |order| order.len() as i64)?;
        Ok(Handed { better, best, rank: self.rank(title, which, account)?, players })
    }

    /// At most `count` ranks and scores of a board, best first, and how many players the view has in all.
    pub fn scores(&self, title: &str, board: &str, view: View, count: i64) -> Result<(i64, Vec<(i64, Score)>)> {
        let (players, places) = self.places(title, Which::Name(board), view, count)?;
        let mut query = self.db.prepare_cached(
            "SELECT t.account, a.nick, t.value, t.version, t.platform, t.since FROM title_board_scores t \
             JOIN accounts a ON a.id=t.account WHERE t.account=? AND t.title=? AND t.board=?",
        )?;
        let mut out = Vec::new();
        for (rank, place) in places {
            let score = query.query_row(params![place.2, title, board], |row| {
                Ok(Score {
                    account: row.get(0)?,
                    nick: row.get(1)?,
                    value: row.get(2)?,
                    version: row.get(3)?,
                    platform: row.get(4)?,
                    time: row.get(5)?,
                })
            });
            out.extend(score.optional()?.map(|score| (rank, score)));
        }
        Ok((players, out))
    }

    /// Orders a board anew when the configuration turned it round; how many scores that moved.
    pub fn order_scores(&mut self, title: &str, board: &str, rule: Rule) -> Result<usize> {
        let sign = rule.behind(1);
        let moved = self.db.execute(
            "UPDATE title_board_scores SET behind=?1*value WHERE title=?2 AND board=?3 AND behind<>?1*value",
            params![sign, title, board],
        )?;
        self.forget_order();
        Ok(moved)
    }

    /// The scores of an account: title, board, value and when it came.
    pub fn scores_of(&self, account: i64) -> Result<Vec<(String, String, i64, i64)>> {
        let mut query = self.db.prepare_cached(
            "SELECT title, board, value, since FROM title_board_scores WHERE account=? ORDER BY title, board",
        )?;
        let rows = query.query_map([account], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Takes one score away; `false` when there is none.
    pub fn remove_score(&mut self, title: &str, board: &str, account: i64) -> Result<bool> {
        let gone = self.db.execute(
            "DELETE FROM title_board_scores WHERE account=? AND title=? AND board=?",
            params![account, title, board],
        )?;
        self.forget_order();
        Ok(gone > 0)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;

    const MOST: Rule = Rule { least: false, limits: (1, 1000) };
    const LEAST: Rule = Rule { least: true, limits: (1, 1000) };

    fn give(store: &mut Store, board: &str, rule: Rule, account: i64, value: i64, now: i64) -> (bool, i64, i64) {
        let new = NewScore { value, version: "0.6.0".into(), platform: "linux".into() };
        let handed = store.hand_in_score("one", board, rule, account, &new, now).unwrap();
        (handed.better, handed.best, handed.rank.unwrap())
    }

    #[test]
    fn the_best_counts() {
        let mut store = test_store();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let mut add = |nick: &str| store.create("fsw", nick, &verifier, Letters::AnyCase).unwrap().unwrap();
        let [a, b, c] = ["Alice", "Bob", "Carol"].map(&mut add);
        assert_eq!(give(&mut store, "A", MOST, a, 500, 1), (true, 500, 1));
        assert_eq!(give(&mut store, "A", MOST, b, 700, 2), (true, 700, 1));
        assert_eq!(give(&mut store, "A", MOST, c, 500, 3), (true, 500, 3), "who had it first is ahead");
        assert_eq!(give(&mut store, "A", MOST, a, 400, 4), (false, 500, 2));
        assert_eq!(give(&mut store, "A", MOST, a, 500, 5), (false, 500, 2));
        assert_eq!(give(&mut store, "A", MOST, a, 900, 6), (true, 900, 1));
        assert_eq!(give(&mut store, "B", LEAST, a, 500, 7), (true, 500, 1));
        assert_eq!(give(&mut store, "B", LEAST, b, 400, 8), (true, 400, 1));
        assert_eq!(give(&mut store, "B", LEAST, a, 600, 9), (false, 500, 2));

        let see = |store: &Store, board: &str, view: View, count: i64| {
            let (players, lines) = store.scores("one", board, view, count).unwrap();
            (players, lines.into_iter().map(|(rank, score)| (rank, score.nick, score.value)).collect::<Vec<_>>())
        };
        let line = |rank, nick: &str, value| (rank, nick.to_owned(), value);
        let all = vec![line(1, "Alice", 900), line(2, "Bob", 700), line(3, "Carol", 500)];
        assert_eq!(see(&store, "A", View::From(1), 9), (3, all.clone()));
        assert_eq!(see(&store, "A", View::From(2), 1), (3, vec![all[1].clone()]));
        assert_eq!(see(&store, "A", View::Bottom, 2), (3, all[1..].to_vec()));
        assert_eq!(see(&store, "A", View::Around(c), 2), (3, all[1..].to_vec()));
        assert_eq!(see(&store, "A", View::Player(c), 9), (3, all[2..].to_vec()));
        assert_eq!(see(&store, "C", View::Around(c), 9), (0, vec![]));
        store.request_friend(a, c).unwrap();
        store.accept_friend(c, a).unwrap();
        assert_eq!(see(&store, "A", View::Friends(c, 1), 9), (2, vec![all[0].clone(), all[2].clone()]));

        store.set_disabled(a, true).unwrap();
        assert_eq!(see(&store, "A", View::From(1), 1), (2, vec![line(1, "Bob", 700)]));
        store.set_disabled(a, false).unwrap();
        assert_eq!(store.order_scores("one", "A", MOST).unwrap(), 0);
        assert_eq!(store.order_scores("one", "A", LEAST).unwrap(), 3);
        assert_eq!(see(&store, "A", View::From(1), 1).1, vec![line(1, "Carol", 500)]);
        assert_eq!(store.scores_of(a).unwrap().len(), 2);
        assert!(store.remove_score("one", "A", a).unwrap() && !store.remove_score("one", "A", a).unwrap());
        assert_eq!(see(&store, "A", View::From(1), 9).0, 2);
        assert_eq!((store.remove_from_boards("one", b).unwrap(), store.board_sizes().unwrap().scores), (2, 2));
    }
}
