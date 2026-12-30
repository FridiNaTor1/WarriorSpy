// SPDX-License-Identifier: MIT
//! Leaderboards on the account channel, for every title that describes some (`crate::core::boards`).
//!
//! ```text
//! RESULT version, platform, id, board, columns, counters, seconds, content, session, witness
//!                                                            OK, counted (1, or 0: it had been before), rank, players
//! READ   version, board, view, at, count                     OK, players, fields in a line, then the lines
//! ```
//!
//! Every request starts with title, name and password (or no name and a device key). A game hands in what one game
//! brought, never totals; the server adds up.

use crate::core::boards::Boards;
use crate::core::clock;
use crate::core::store::{Digest, Line, Mark, NewResult, Store, View};
use crate::core::versions::Verdict;
use crate::lock;
use crate::server::Shared;
use crate::services::account_channel::{MAX_TEXT, Refused, outdated, proof, title};
use crate::{Error, Result};
use sha2::{Digest as _, Sha256};
use std::net::Ipv4Addr;
use std::sync::Arc;
use warriorspy_proto::channel::{Status, op, push_field};
use warriorspy_proto::is_field;

/// The most lines of one reply.
pub(super) const MAX_LINES: i64 = 100;
/// The fields of a line: rank, account, name, games, rating, columns, counters.
const LINE_FIELDS: &str = "7";
/// The longest name of a content.
const MAX_CONTENT: usize = 32;

pub(super) fn text(field: &[u8], most: usize) -> Option<&str> {
    std::str::from_utf8(field).ok().filter(|text| text.len() <= most && (text.is_empty() || is_field(field)))
}

/// A decimal number without a sign.
pub(super) fn number(field: &[u8]) -> Option<i64> {
    let plain = (1..=18).contains(&field.len()) && field.iter().all(u8::is_ascii_digit);
    plain.then(|| std::str::from_utf8(field).ok()?.parse().ok()).flatten()
}

/// What stands for a result among the machines of one game: each computes it for every player.
#[must_use]
pub fn digest(session: &[u8], board: &[u8], columns: &[u8], counters: &[u8]) -> Digest {
    let mut hash = Sha256::new();
    for part in [session, board, columns, counters] {
        hash.update([part.len() as u8]);
        hash.update(part);
    }
    hash.finalize()[..8].try_into().expect("a hash has 32 bytes")
}

/// The fields of a result after title, name and password; the version and platform are the first two.
///
/// # Errors
/// The status for the game, and for the log why, when the result cannot be one.
pub fn result(boards: &Boards, fields: &[&[u8]]) -> std::result::Result<NewResult, (Status, String)> {
    let bad = || (Status::BadRequest, String::new());
    let read = || {
        let &[version, platform, id, board, columns, counters, seconds, content, session, witness] = fields else {
            return None;
        };
        let (entries, rest) = witness.as_chunks::<16>();
        let half = |entry: &[u8; 16], at: usize| <[u8; 8]>::try_from(&entry[at..at + 8]).expect("eight bytes");
        Some(NewResult {
            id: id.try_into().ok()?,
            board: number(board)?.try_into().ok()?,
            numbers: boards.parse(columns, counters)?,
            seconds: number(seconds)?,
            content: text(content, MAX_CONTENT)?.into(),
            version: text(version, MAX_TEXT)?.into(),
            platform: text(platform, MAX_TEXT)?.into(),
            session: if session.is_empty() { None } else { Some(session.try_into().ok()?) },
            digest: digest(session, board, columns, counters),
            witness: rest
                .is_empty()
                .then(|| entries.iter().map(|entry| (i64::from_be_bytes(half(entry, 0)), half(entry, 8))).collect())?,
        })
    };
    let new = read().ok_or_else(bad)?;
    match boards.implausible(&new.numbers, new.seconds) {
        Some(why) => Err((Status::Implausible, why)),
        None => Ok(new),
    }
}

/// The fields of a request to read after title, name, password and version: board, view, count.
#[must_use]
pub fn wanted(account: i64, fields: &[&[u8]]) -> Option<(u32, View, i64)> {
    let &[board, view, at, count] = fields else { return None };
    let (view, count) = which(account, view, at, count)?;
    Some((number(board)?.try_into().ok()?, view, count))
}

/// Which lines, and how many.
pub(super) fn which(account: i64, view: &[u8], at: &[u8], count: &[u8]) -> Option<(View, i64)> {
    let at = if at.is_empty() { None } else { Some(number(at)?) };
    let view = match view {
        b"rank" => View::From(at.unwrap_or(1)),
        b"bottom" => View::Bottom,
        b"around" => View::Around(at.unwrap_or(account)),
        b"friends" => View::Friends(account, at.unwrap_or(1)),
        b"player" => View::Player(at.unwrap_or(account)),
        _ => return None,
    };
    let count = number(count).filter(|count| (1..=MAX_LINES).contains(count))?;
    Some((view, count))
}

fn list(numbers: &[i64]) -> String {
    numbers.iter().map(ToString::to_string).collect::<Vec<_>>().join(" ")
}

/// The reply with lines of a board.
#[must_use]
pub fn reply(players: i64, lines: &[Line]) -> Vec<u8> {
    let mut out = vec![Status::Ok as u8];
    push_field(&mut out, players.to_string().as_bytes());
    push_field(&mut out, LINE_FIELDS.as_bytes());
    for line in lines {
        push_field(&mut out, line.rank.to_string().as_bytes());
        push_field(&mut out, line.account.to_string().as_bytes());
        push_field(&mut out, line.nick.as_bytes());
        push_field(&mut out, line.games.to_string().as_bytes());
        push_field(&mut out, line.rating.to_string().as_bytes());
        push_field(&mut out, list(&line.numbers.columns).as_bytes());
        push_field(&mut out, list(&line.numbers.counters).as_bytes());
    }
    out
}

pub(super) async fn answer(
    shared: &Arc<Shared>,
    ip: Ipv4Addr,
    op: u8,
    fields: &[&[u8]],
) -> std::result::Result<Vec<u8>, Refused> {
    let refuse = |status| Err(Ok(status));
    let failed = |error: Error| if error.cannot_store() { Ok(Status::Full) } else { Err(error) };
    if fields.len() != if op == op::BOARD_RESULT { 13 } else { 8 } {
        return refuse(Status::BadRequest);
    }
    let Some(title) = title(shared, fields[0], |title| title.boards.is_some()) else {
        return refuse(Status::Disabled);
    };
    let Some(version) = text(fields[3], MAX_TEXT) else { return refuse(Status::BadRequest) };
    // A result waits on the player's device meanwhile and comes with the newer version.
    let now = clock::unix();
    if title.gate.judge(Some(version), now).verdict == Verdict::Refused {
        return outdated(title, true, title.gate.needed(now));
    }
    let Some(proof) = proof(fields[1], fields[2]) else { return refuse(Status::BadRequest) };
    let signed_in = shared.signin.prove(ip.into(), &title.realm, proof, false).await.map_err(failed)?;
    let account = signed_in.map_err(Ok)?.account.id;
    let title = Arc::clone(title);
    if op == op::BOARD_RESULT {
        hand_in(shared, title, account, fields).await
    } else {
        read(shared, title, account, fields).await
    }
    .map_err(failed)?
    .map_err(Ok)
}

type Reply = Result<std::result::Result<Vec<u8>, Status>>;

async fn hand_in(shared: &Shared, title: Arc<crate::titles::Title>, account: i64, fields: &[&[u8]]) -> Reply {
    let Some(boards) = &title.boards else { return Ok(Err(Status::Disabled)) };
    let allowed = {
        let key = (account, title.board_results.map(|_| title.name.clone()));
        let mut window = lock(&shared.board_window);
        let allowed = window.count(&key) < title.board_results.unwrap_or(shared.limits.board_results);
        if allowed {
            window.add(key);
        }
        allowed
    };
    if !allowed {
        log::warn!("account {account} result refused: rate limit");
        return Ok(Err(Status::Limited));
    }
    let new = match result(boards, &fields[3..]) {
        Ok(new) => new,
        Err((status, why)) => {
            if status == Status::Implausible {
                log::warn!("account {account} result of {} refused: {why}", title.name);
            }
            return Ok(Err(status));
        }
    };
    if !boards.takes(new.board, &new.content) {
        // The configuration may just not know a new version's content yet: the game keeps the result, the panel tells.
        log::warn!(
            "account {account} result of {} not counted: board {}, content {}",
            title.name,
            new.board,
            new.content
        );
        let job = move |store: &mut Store| store.not_counted(&title.name, new.board, &new.content, clock::unix());
        shared.db.call(job).await?;
        return Ok(Err(Status::NotCounted));
    }
    let (keep, board, version) = (shared.limits.board_kept, new.board, new.version.clone());
    let of = Arc::clone(&title);
    let job = move |store: &mut Store| {
        let Some(boards) = &of.boards else { return Err(Error::Damaged("a title without boards")) };
        let counted = store.hand_in(&of.name, boards, account, &new, keep, clock::unix())?;
        let kept = if counted { store.kept_results(Some(account), 1, 0)?.pop() } else { None };
        let disputed = kept.is_some_and(|kept| kept.mark == Mark::Disputed);
        Ok((counted, disputed, store.board_rank(&of.name, board, account)?, store.board_size(&of.name, board)?))
    };
    let (counted, disputed, rank, players) = shared.db.call(job).await?;
    if counted {
        shared.metrics.board_results.one();
        log::info!("account {account} result on board {board} of {} (version {version})", title.name);
    }
    if disputed {
        log::warn!(
            "account {account} result on board {board} of {}: another machine reports it differently",
            title.name
        );
    }
    let mut out = vec![Status::Ok as u8];
    push_field(&mut out, if counted { b"1" } else { b"0" });
    push_field(&mut out, rank.map(|rank| rank.to_string()).unwrap_or_default().as_bytes());
    push_field(&mut out, players.to_string().as_bytes());
    Ok(Ok(out))
}

async fn read(shared: &Shared, title: Arc<crate::titles::Title>, account: i64, fields: &[&[u8]]) -> Reply {
    if !lock(&shared.board_reads).take(account, 1.0) {
        return Ok(Err(Status::Limited));
    }
    let Some((board, view, count)) = wanted(account, &fields[4..]) else { return Ok(Err(Status::BadRequest)) };
    if !title.boards.as_ref().is_some_and(|boards| boards.has(board)) {
        return Ok(Err(Status::BadRequest));
    }
    let job = move |store: &mut Store| {
        let Some(boards) = &title.boards else { return Err(Error::Damaged("a title without boards")) };
        store.board(&title.name, boards, board, view, count)
    };
    let (players, lines) = shared.db.call(job).await?;
    shared.metrics.board_reads.one();
    Ok(Ok(reply(players, &lines)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::boards::{Numbers, example};
    use warriorspy_proto::channel::parse_message;

    const GOOD: [&[u8]; 10] = [b"0.5.0", b"linux", &[1; 16], b"12", b"500 1", b"1", b"60", b"1a2b", &[7; 16], &[9; 32]];

    fn with(at: usize, value: &'static [u8]) -> std::result::Result<NewResult, Status> {
        let mut fields = GOOD;
        fields[at] = value;
        result(&example(), &fields).map_err(|(status, _)| status)
    }

    #[test]
    fn a_result() {
        let new = result(&example(), &GOOD).ok().unwrap();
        assert_eq!((new.id, new.board, new.seconds, new.content.as_str()), ([1; 16], 12, 60, "1a2b"));
        assert_eq!((new.numbers.columns.as_slice(), new.session), ([500, 1, 0, 0, 0].as_slice(), Some([7; 16])));
        assert_eq!(new.witness, vec![(0x0909_0909_0909_0909, [9; 8]); 2]);
        assert_eq!(with(8, b"").unwrap().session, None);
        assert_eq!(with(9, b"").unwrap().witness, []);
        for (at, wrong) in [
            (0, b"\x07".as_slice()),
            (1, &[b'a'; 33]),
            (2, &[1; 15]),
            (3, b"-1"),
            (3, b"99999999999"),
            (4, b"1,2"),
            (5, b"x"),
            (6, b""),
            (7, &[b'a'; 33]),
            (8, &[1; 15]),
            (9, &[1; 17]),
        ] {
            assert_eq!(with(at, wrong).unwrap_err(), Status::BadRequest, "{at}: {wrong:?}");
        }
        for (at, wrong) in [(4, b"1001".as_slice()), (5, b"0"), (6, b"3")] {
            assert_eq!(with(at, wrong).unwrap_err(), Status::Implausible, "{at}: {wrong:?}");
        }
    }

    #[test]
    fn digests() {
        let one = digest(&[7; 16], b"12", b"500 1", b"1");
        assert_eq!(one, result(&example(), &GOOD).ok().unwrap().digest);
        assert_ne!(one, digest(&[7; 16], b"12", b"500", b"1 1"));
        assert_ne!(digest(b"", b"1", b"2", b""), digest(b"", b"12", b"", b""));
    }

    #[test]
    fn requests_to_read() {
        assert_eq!(wanted(5, &[b"12", b"rank", b"", b"16"]), Some((12, View::From(1), 16)));
        assert_eq!(wanted(5, &[b"0", b"rank", b"17", b"16"]), Some((0, View::From(17), 16)));
        assert_eq!(wanted(5, &[b"0", b"bottom", b"", b"16"]), Some((0, View::Bottom, 16)));
        assert_eq!(wanted(5, &[b"0", b"around", b"", b"16"]), Some((0, View::Around(5), 16)));
        assert_eq!(wanted(5, &[b"0", b"friends", b"17", b"16"]), Some((0, View::Friends(5, 17), 16)));
        assert_eq!(wanted(5, &[b"0", b"player", b"9", b"1"]), Some((0, View::Player(9), 1)));
        for wrong in [
            [b"0".as_slice(), b"all", b"", b"1"],
            [b"0", b"rank", b"", b"0"],
            [b"0", b"rank", b"", b"101"],
            [b"0", b"rank", b"-1", b"9"],
        ] {
            assert_eq!(wanted(5, &wrong), None);
        }
    }

    #[test]
    fn the_largest_line_fits() {
        let numbers = Numbers { columns: vec![999_999_999_999; 16], counters: vec![999_999; 32] };
        let line = Line { rank: 1, account: 2, nick: "Ada".into(), games: 3, rating: -4, numbers };
        let lines = vec![line; MAX_LINES as usize];
        let out = reply(500, &lines);
        assert!(out.len() < 60_000, "{}", out.len());
        let (status, fields) = parse_message(&out).unwrap();
        assert_eq!((status, fields.len(), fields[1]), (0, 2 + 700, b"7".as_slice()));
        assert_eq!((fields[2 + 6].len(), fields[2 + 4]), (32 * 7 - 1, b"-4".as_slice()));
        assert_eq!(fields[2 + 5].len(), 16 * 13 - 1);
    }
}
