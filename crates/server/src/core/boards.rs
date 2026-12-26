// SPDX-License-Identifier: MIT
//! What a title's leaderboards are, from its configuration: which boards there are, which numbers a result has, what a
//! result can be, and the rating that puts the players in their order. No sockets and no database here.
//!
//! ```text
//! boards = 0, 12-19                                   the boards' numbers
//! board_columns = score 0-1000,                       NAME LEAST-MOST for one result, then: best (not the sum),
//!     stars 0-5 cap 999 award                         cap N (the total stops there), award (goes with a counter)
//! board_counters = 32 cap 999                         numbered counters (achievements), each 0 to the cap
//! board_rating = score/games + 2*stars - 1            whole numbers, each division rounded toward zero
//! board_seconds = 30                                  the shortest game that can have a result
//! board_contents = 1a2b, 3c4d                         the only contents (maps, data) whose results count
//! ```

use crate::core::ini::Section;
use crate::{Error, Result};

/// The most columns and counters a title can have: their totals fit into one field of a reply.
const MAX_COLUMNS: usize = 16;
const MAX_COUNTERS: usize = 32;
/// The largest number a column of one result can hold.
const MOST: i64 = 1_000_000_000;
/// The largest total that is shown.
const MOST_TOTAL: i64 = 999_999_999_999;
/// The largest cap of a counter: 32 of them fit into a field.
const MOST_COUNTED: i64 = 999_999;
/// The largest factor or divisor of a rating.
const MOST_FACTOR: i64 = 1_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Total {
    Sum,
    Best,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    /// What one result can have.
    pub least: i64,
    pub most: i64,
    pub total: Total,
    /// What the total shows at most.
    pub cap: i64,
    /// Given for something that a counter counts, too: a result has no more awards than counts.
    pub award: bool,
}

/// `factor * total`, divided by a number or by the games played.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Term {
    factor: i64,
    /// `None`: the factor alone.
    column: Option<usize>,
    /// 0: the games.
    divisor: i64,
}

/// A title's boards.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Boards {
    numbers: Vec<(u32, u32)>,
    pub columns: Vec<Column>,
    pub counters: usize,
    pub counter_cap: i64,
    rating: Vec<Term>,
    pub seconds: i64,
    contents: Vec<String>,
}

/// The numbers of one result: the columns, then the counters. Missing ones at the end are 0.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Numbers {
    pub columns: Vec<i64>,
    pub counters: Vec<i64>,
}

fn is_name(text: &str) -> bool {
    text != "games"
        && (1..=24).contains(&text.len())
        && text.starts_with(|c: char| c.is_ascii_lowercase())
        && text.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

fn range<T: std::str::FromStr + PartialOrd + Copy>(text: &str) -> Option<(T, T)> {
    let (first, last) = text.split_once('-').unwrap_or((text, text));
    let (first, last) = (first.trim().parse().ok()?, last.trim().parse().ok()?);
    (first <= last).then_some((first, last))
}

fn number(text: Option<&str>, most: i64) -> Option<i64> {
    text?.parse().ok().filter(|n| (1..=most).contains(n))
}

fn column(text: &str) -> Option<Column> {
    let mut words = text.split_whitespace();
    let (name, limits) = (words.next()?, range::<i64>(words.next()?)?);
    let mut column =
        Column { name: name.into(), least: limits.0, most: limits.1, total: Total::Sum, cap: MOST_TOTAL, award: false };
    while let Some(word) = words.next() {
        match word {
            "best" => column.total = Total::Best,
            "award" => column.award = true,
            "cap" => column.cap = number(words.next(), MOST_TOTAL)?,
            _ => return None,
        }
    }
    (is_name(name) && limits.0 >= 0 && limits.1 <= MOST).then_some(column)
}

/// `N*NAME/N`, `NAME/games`, `N` and what lies between.
fn term(text: &str, sign: i64, columns: &[Column]) -> Option<Term> {
    let (top, divisor) = match text.split_once('/') {
        None => (text, 1),
        Some((top, "games")) => (top, 0),
        Some((top, divisor)) => (top, number(Some(divisor), MOST_FACTOR)?),
    };
    let (factor, name) = match top.split_once('*') {
        Some((factor, name)) => (number(Some(factor), MOST_FACTOR)?, Some(name)),
        None if top.starts_with(|c: char| c.is_ascii_digit()) => (number(Some(top), MOST_FACTOR)?, None),
        None => (1, Some(top)),
    };
    let column = match name {
        Some(name) => Some(columns.iter().position(|column| column.name == name)?),
        None => None,
    };
    Some(Term { factor: factor * sign, column, divisor })
}

fn rating(text: &str, columns: &[Column]) -> Option<Vec<Term>> {
    let compact: String = text.split_whitespace().collect();
    let mut terms = Vec::new();
    let (mut rest, mut sign) = (compact.as_str(), 1);
    if let Some(after) = rest.strip_prefix('-') {
        (rest, sign) = (after, -1);
    }
    loop {
        let end = rest.find(['+', '-']).unwrap_or(rest.len());
        terms.push(term(&rest[..end], sign, columns)?);
        match rest[end..].chars().next() {
            None => return Some(terms),
            Some(next) => sign = if next == '-' { -1 } else { 1 },
        }
        rest = &rest[end + 1..];
    }
}

fn numbers(text: &[u8], most: usize) -> Option<Vec<i64>> {
    let text = std::str::from_utf8(text).ok()?;
    if text.is_empty() {
        return Some(Vec::new());
    }
    let one = |word: &str| {
        let plain = !word.is_empty() && word.len() <= 18 && word.bytes().all(|c| c.is_ascii_digit());
        plain.then(|| word.parse().ok()).flatten()
    };
    let numbers = text.split(' ').map(one).collect::<Option<Vec<i64>>>()?;
    (numbers.len() <= most).then_some(numbers)
}

impl Boards {
    /// The boards of a title's section, or `None` when it has none.
    pub fn read(own: &Section) -> Result<Option<Self>> {
        let Some(text) = own.get("boards").filter(|text| !text.trim().is_empty()) else { return Ok(None) };
        let wrong = |key: &str, value: &str| Error::Config(format!("[{}] {key}={value}: not understood", own.name));
        let numbers = text.split(',').map(|part| range(part.trim())).collect::<Option<Vec<(u32, u32)>>>();
        let numbers = numbers.ok_or_else(|| wrong("boards", text))?;
        let mut columns: Vec<Column> = Vec::new();
        for part in own.text("board_columns", "").split(',') {
            let known = |name: &str| columns.iter().any(|column| column.name == name);
            let next = column(part).filter(|next| !known(&next.name) && columns.len() < MAX_COLUMNS);
            columns.push(next.ok_or_else(|| wrong("board_columns", part.trim()))?);
        }
        let text = own.text("board_counters", "0 cap 1");
        let words: Vec<&str> = text.split_whitespace().collect();
        let counted = match words[..] {
            [count] => Some((count, "999")),
            [count, "cap", cap] => Some((count, cap)),
            _ => None,
        };
        let counted = counted.and_then(|(count, cap)| Some((count.parse().ok()?, number(Some(cap), MOST_COUNTED)?)));
        let (counters, counter_cap) =
            counted.filter(|(count, _)| *count <= MAX_COUNTERS).ok_or_else(|| wrong("board_counters", text))?;
        let text = own.text("board_rating", &columns[0].name);
        let rating = rating(text, &columns).ok_or_else(|| wrong("board_rating", text))?;
        let contents = own.text("board_contents", "").split([',', ' ', '\n']).filter(|content| !content.is_empty());
        Ok(Some(Self {
            numbers,
            counters,
            counter_cap,
            rating,
            seconds: own.number("board_seconds", 0)?.max(0),
            contents: contents.map(Into::into).collect(),
            columns,
        }))
    }

    pub fn has(&self, board: u32) -> bool {
        self.numbers.iter().any(|&(first, last)| (first..=last).contains(&board))
    }

    /// Whether results of this content on this board count at present.
    pub fn takes(&self, board: u32, content: &str) -> bool {
        self.has(board) && (self.contents.is_empty() || self.contents.iter().any(|known| known == content))
    }

    /// The numbers of a request, when they are numbers and not too many: decimal, single spaces between them.
    pub fn parse(&self, columns: &[u8], counters: &[u8]) -> Option<Numbers> {
        let mut out =
            Numbers { columns: numbers(columns, self.columns.len())?, counters: numbers(counters, self.counters)? };
        out.columns.resize(self.columns.len(), 0);
        out.counters.resize(self.counters, 0);
        Some(out)
    }

    /// Why one game cannot have had this result, or `None`.
    pub fn implausible(&self, result: &Numbers, seconds: i64) -> Option<String> {
        for (column, &value) in self.columns.iter().zip(&result.columns) {
            if !(column.least..=column.most).contains(&value) {
                return Some(format!("{} {value}", column.name));
            }
        }
        if let Some(&count) = result.counters.iter().find(|&&count| count > self.counter_cap) {
            return Some(format!("a counter of {count}"));
        }
        let awards = self.columns.iter().zip(&result.columns).filter(|(column, _)| column.award);
        let (awards, counted) = (awards.map(|(_, &value)| value).sum::<i64>(), result.counters.iter().sum::<i64>());
        if awards > counted {
            return Some(format!("{awards} awards for {counted} counts"));
        }
        (seconds < self.seconds).then(|| format!("{seconds} seconds"))
    }

    /// Totals as they are shown and rated: each at most its cap.
    pub fn shown(&self, totals: &Numbers) -> Numbers {
        let columns = self.columns.iter().zip(&totals.columns).map(|(column, &value)| value.min(column.cap));
        let counters = totals.counters.iter().map(|&value| value.min(self.counter_cap));
        Numbers { columns: columns.collect(), counters: counters.collect() }
    }

    /// The rating of totals (not of one result) after `games` games.
    pub fn rate(&self, totals: &Numbers, games: i64) -> i64 {
        let shown = self.shown(totals);
        let sum: i128 = self
            .rating
            .iter()
            .map(|term| {
                let value = term.column.map_or(1, |at| i128::from(shown.columns[at]));
                let divisor = if term.divisor == 0 { games.max(1) } else { term.divisor };
                // Rounded toward zero, whatever the term's sign.
                value * i128::from(term.factor) / i128::from(divisor)
            })
            .sum();
        // The database holds it negated.
        sum.clamp(i128::from(-i64::MAX), i128::from(i64::MAX)) as i64
    }
}

#[cfg(test)]
pub(crate) const EXAMPLE: &str = "[title:race]\nkey=RACE\nboards = 0, 12-19\n\
    board_columns = score 0-1000,\n  gold 0-9 cap 99 award,\n  bronze 0-9 cap 99 award,\n  fouls 0-9 cap 99,\n  \
    lap 0-5000 best\n\
    board_counters = 4 cap 9\nboard_rating = score/games + 2*gold + bronze/4 - fouls\nboard_seconds = 20\n";

#[cfg(test)]
pub(crate) fn example() -> Boards {
    let ini = crate::core::ini::Ini::parse(EXAMPLE).unwrap();
    Boards::read(ini.section("title:race").unwrap()).unwrap().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ini::Ini;

    fn read(text: &str) -> Result<Option<Boards>> {
        Boards::read(Ini::parse(&format!("[title:a]\n{text}\n")).unwrap().section("title:a").unwrap())
    }

    #[test]
    fn a_configuration() {
        let boards = example();
        assert!(boards.has(0) && boards.has(12) && boards.has(19) && !boards.has(1) && !boards.has(20));
        assert_eq!((boards.columns.len(), boards.counters, boards.counter_cap, boards.seconds), (5, 4, 9, 20));
        assert_eq!((boards.columns[4].total, boards.columns[0].total), (Total::Best, Total::Sum));
        assert!(read("key=x").unwrap().is_none());
        // The least there can be: one board, one column, which is also the rating.
        let small = read("boards=1\nboard_columns=points 0-10").unwrap().unwrap();
        assert_eq!(small.rate(&Numbers { columns: vec![7], counters: vec![] }, 3), 7);
        assert!(small.takes(1, "anything") && !small.takes(2, "anything") && small.seconds == 0);
        let some = read("boards=1\nboard_columns=points 0-10\nboard_contents=aa, bb").unwrap().unwrap();
        assert!(some.takes(1, "bb") && !some.takes(1, "cc") && !some.takes(2, "bb"));
    }

    #[test]
    fn mistakes_are_named() {
        let good = "boards=1\nboard_columns=points 0-10\n";
        for (text, named) in [
            ("boards=one\nboard_columns=points 0-10", "boards=one"),
            ("boards=5-1\nboard_columns=points 0-10", "boards=5-1"),
            ("boards=1", "board_columns"),
            ("boards=1\nboard_columns=points", "board_columns=points"),
            ("boards=1\nboard_columns=points 0-10 often", "often"),
            ("boards=1\nboard_columns=points 0-10, points 0-3", "points 0-3"),
            ("boards=1\nboard_columns=games 0-10", "games"),
            (&format!("{good}board_counters=33"), "board_counters=33"),
            (&format!("{good}board_rating=points/0"), "board_rating"),
            (&format!("{good}board_rating=points + other"), "other"),
            (&format!("{good}board_rating=points +"), "board_rating"),
            (&format!("{good}board_rating=2**points"), "board_rating"),
        ] {
            let error = read(text).unwrap_err().to_string();
            assert!(error.contains(named), "{text}: {error}");
        }
    }

    #[test]
    fn requests() {
        let boards = example();
        let result = boards.parse(b"850 1 2 0 77", b"3 0 1").unwrap();
        assert_eq!(
            (result.columns.as_slice(), result.counters.as_slice()),
            ([850, 1, 2, 0, 77].as_slice(), [3, 0, 1, 0].as_slice())
        );
        // A game from before the last column was added.
        assert_eq!(boards.parse(b"5", b"").unwrap().columns, [5, 0, 0, 0, 0]);
        for wrong in
            [b"1 2 3 4 5 6".as_slice(), b"1  2", b" 1", b"1 ", b"-1", b"+1", b"x", b"\xff", b"1234567890123456789"]
        {
            assert_eq!(boards.parse(wrong, b""), None, "{}", String::from_utf8_lossy(wrong));
        }
    }

    #[test]
    fn what_cannot_be() {
        let boards = example();
        let why = |columns: &[u8], counters: &[u8], seconds| {
            boards.implausible(&boards.parse(columns, counters).unwrap(), seconds).unwrap_or_default()
        };
        assert_eq!(why(b"1000 1 2 9 5000", b"1 1 1", 20), "");
        assert_eq!(why(b"1001", b"", 20), "score 1001");
        assert_eq!(why(b"0 10", b"9 9", 20), "gold 10");
        assert_eq!(why(b"0", b"10", 20), "a counter of 10");
        assert_eq!(why(b"0 1 2", b"1 1", 20), "3 awards for 2 counts");
        assert_eq!(why(b"0", b"", 19), "19 seconds");
    }

    #[test]
    fn ratings() {
        let boards = example();
        let rate =
            |columns: [i64; 5], games| boards.rate(&Numbers { columns: columns.into(), counters: vec![0; 4] }, games);
        assert_eq!(rate([1999, 3, 7, 0, 0], 2), 999 + 6 + 1);
        assert_eq!(rate([10, 0, 0, 40, 0], 1), -30); // not a huge number
        assert_eq!(rate([0, 500, 0, 0, 0], 1), 198); // the cap
        assert_eq!(rate([5, 0, 0, 0, 0], 0), 5);
        let huge = read("boards=1\nboard_columns=a 0-9, b 0-9\nboard_rating=1000000*a - 1000000*b").unwrap().unwrap();
        let rate = |a, b| huge.rate(&Numbers { columns: vec![a, b], counters: vec![] }, 1);
        assert_eq!((rate(i64::MAX, 0), rate(0, i64::MAX)), (MOST_TOTAL * 1_000_000, -MOST_TOTAL * 1_000_000));
    }
}
