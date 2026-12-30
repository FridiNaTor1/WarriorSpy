// SPDX-License-Identifier: MIT
//! Score boards: leaderboards that have a name and keep one number for each player, the best one.
//!
//! `score_boards = Level[A-T] most 1-99999999, any% least 2400000-360000000`: the name, whether the greatest or the
//! least number is the best, and which numbers a game can have. `[A-T]` at the end of a name stands for twenty boards.
//! For what adds up over many games, and is rated, there are the boards with numbers ([`crate::core::boards`]).

use std::collections::HashMap;

/// The longest name.
pub const MAX_NAME: usize = 32;
/// The most boards of a title.
const MAX_BOARDS: usize = 1000;
/// The greatest number.
const MOST: i64 = 1_000_000_000_000_000;

/// What counts on a board.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rule {
    /// The least number is the best: a time.
    pub least: bool,
    /// The numbers that a game can have, both included.
    pub limits: (i64, i64),
}

impl Rule {
    #[must_use]
    pub fn is_possible(self, value: i64) -> bool {
        (self.limits.0..=self.limits.1).contains(&value)
    }

    /// The number that orders the players: the best score has the smallest.
    #[must_use]
    pub fn behind(self, value: i64) -> i64 {
        if self.least { value } else { -value }
    }
}

/// The score boards of a title.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scores(HashMap<String, Rule>);

pub fn is_name(name: &str) -> bool {
    let known = |c: u8| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b'%');
    (1..=MAX_NAME).contains(&name.len()) && name.bytes().all(known)
}

/// The boards that a name stands for.
fn names(text: &str) -> Option<Vec<String>> {
    let Some((stem, range)) = text.split_once('[') else { return Some(vec![text.into()]) };
    let &[first, b'-', last, b']'] = range.as_bytes() else { return None };
    let alike = |is: fn(&u8) -> bool| is(&first) && is(&last);
    let valid =
        first <= last && (alike(u8::is_ascii_uppercase) || alike(u8::is_ascii_lowercase) || alike(u8::is_ascii_digit));
    valid.then(|| (first..=last).map(|c| format!("{stem}{}", char::from(c))).collect())
}

fn rule(words: &[&str]) -> Option<Rule> {
    let &[order, limits] = words else { return None };
    let least = match order {
        "least" => true,
        "most" => false,
        _ => return None,
    };
    let (low, high) = limits.split_once('-')?;
    let number = |text: &str| text.bytes().all(|c| c.is_ascii_digit()).then(|| text.parse::<i64>().ok()).flatten();
    let limits = (number(low)?, number(high)?);
    (limits.0 <= limits.1 && limits.1 <= MOST).then_some(Rule { least, limits })
}

impl Scores {
    /// The value of `score_boards`; the part that cannot be understood when there is one.
    ///
    /// # Errors
    /// That part.
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut all = HashMap::new();
        for part in text.split([',', '\n']).map(str::trim).filter(|part| !part.is_empty()) {
            let words: Vec<&str> = part.split_whitespace().collect();
            let read = || Some((names(words.first()?)?, rule(&words[1..])?));
            let (names, rule) = read().ok_or_else(|| part.to_owned())?;
            for name in names {
                if !is_name(&name) || all.len() >= MAX_BOARDS || all.insert(name, rule).is_some() {
                    return Err(part.into());
                }
            }
        }
        Ok(Self(all))
    }

    pub fn get(&self, name: &str) -> Option<Rule> {
        self.0.get(name).copied()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, Rule)> {
        self.0.iter().map(|(name, rule)| (name.as_str(), *rule))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn configured() {
        let scores = Scores::parse("Level[A-T] most 1-99999999,\n any% least 2400000-360000000").unwrap();
        assert_eq!(scores.len(), 21);
        let level = scores.get("LevelT").unwrap();
        assert_eq!(level, Rule { least: false, limits: (1, 99_999_999) });
        assert!(level.is_possible(1) && !level.is_possible(0) && level.behind(5) < level.behind(4));
        let run = scores.get("any%").unwrap();
        assert!(run.behind(4) < run.behind(5) && !run.is_possible(2_399_999));
        assert!(scores.get("LevelU").is_none() && scores.get("Level[A-T]").is_none());
        assert!(Scores::parse("").unwrap().is_empty());
        for wrong in [
            "a",
            "a most",
            "a best 1-2",
            "a most 2-1",
            "a most -1-2",
            "a most 1-1000000000000001",
            "a most 1-2 more",
            "a b most 1-2",
            "a/b most 1-2",
            "a[A-t] most 1-2",
            "a[T-A] most 1-2",
            "a[A-T]b most 1-2",
            "[A-B]] most 1-2",
            "a most 1-2, a most 1-2",
            "a[A-C] most 1-2, aB most 1-2",
            "abcdefghijklmnopqrstuvwxyzabcdefg most 1-2",
        ] {
            assert!(Scores::parse(wrong).is_err(), "{wrong}");
        }
    }
}
