// SPDX-License-Identifier: MIT
//! Leaderboards: the configuration, and requests 11 and 12 against a database in memory. The input is a list of
//! `kind, length, bytes`; the kinds fill most fields with something valid, so that the fuzzer gets past the first check.
#![no_main]

use libfuzzer_sys::fuzz_target;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use warriorspy::core::boards::Boards;
use warriorspy::core::ini::Ini;
use warriorspy::core::password::{Letters, Verifier, scheme};
use warriorspy::core::store::{NewResult, Store, View};
use warriorspy::services::boards::{reply, result, wanted};
use warriorspy_proto::channel::parse_message;

const TITLE: &str = "race";
const PLAYERS: i64 = 4;

fn boards(text: &str) -> Option<Boards> {
    let ini = Ini::parse(&format!("[title:race]\n{text}\n")).ok()?;
    Boards::read(ini.section("title:race")?).ok()?
}

struct State {
    boards: Boards,
    store: Store,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new({
        let mut store = Store::open(Path::new(":memory:")).unwrap();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        for n in 0..PLAYERS {
            store.create(TITLE, &format!("Racer{n}"), &verifier, Letters::AnyCase).unwrap().unwrap();
        }
        store.request_friend(1, 2).unwrap();
        store.accept_friend(2, 1).unwrap();
        let text = "boards=0, 3-5\nboard_columns=a 0-1000, b 0-9 cap 20 award, c 0-5000 best\n\
                    board_counters=4 cap 9\nboard_rating=a/games + 2*b - c/3\nboard_seconds=5";
        State { boards: boards(text).unwrap(), store }
    });
}

fn take<'a>(data: &mut &'a [u8]) -> Option<&'a [u8]> {
    let (&size, rest) = data.split_first()?;
    let (out, rest) = rest.split_at(rest.len().min(usize::from(size)));
    *data = rest;
    Some(out)
}

fuzz_target!(|data: &[u8]| {
    if let Some((0, text)) = data.split_first().map(|(kind, text)| (*kind, text)) {
        // Any configuration that is accepted can rate anything a game can hand in.
        let Some(boards) = std::str::from_utf8(text).ok().and_then(boards) else { return };
        if let Some(numbers) = boards.parse(b"1000000000 1000000000", b"999999") {
            let _ = boards.rate(&numbers, 1);
            let _ = boards.rate(&numbers, 0);
            let _ = boards.implausible(&numbers, 0);
        }
        return;
    }
    STATE.with_borrow_mut(|State { boards, store }| {
        // Each input starts without results.
        for account in 1..=PLAYERS {
            store.remove_from_boards(TITLE, account).unwrap();
        }
        for table in ["ids", "games", "missing"] {
            store.connection().execute(&format!("DELETE FROM title_board_{table}"), []).unwrap();
        }
        // What the server must have in the end: games and the uncapped sum of the first column, per account and board.
        let mut expected: HashMap<(i64, u32), (i64, i64)> = HashMap::new();
        let (mut rest, mut now) = (data, 0);
        while let Some((&kind, after)) = rest.split_first() {
            rest = after;
            now += 1;
            let account = i64::from(kind & 3) + 1;
            let Some(bytes) = take(&mut rest) else { break };
            if kind & 4 != 0 {
                let message = [b"\x0c".as_slice(), bytes].concat();
                let Some((_, fields)) = parse_message(&message) else { continue };
                let views: [&[u8]; 5] = [b"rank", b"bottom", b"around", b"friends", b"player"];
                let mut all: Vec<&[u8]> = vec![b"3", views[usize::from(kind >> 3) % 5], b"", b"16"];
                for (at, field) in fields.iter().enumerate().take(4) {
                    all[at] = field;
                }
                let Some((board, view, count)) = wanted(account, &all) else { continue };
                let (players, lines) = store.board(TITLE, boards, board, view, count).unwrap();
                assert!(lines.len() as i64 <= count.min(PLAYERS) && lines.len() as i64 <= players);
                assert!(lines.windows(2).all(|pair| pair[0].rank < pair[1].rank && pair[0].rating >= pair[1].rating));
                let out = reply(players, &lines);
                assert_eq!(parse_message(&out).unwrap().1.len(), 2 + 7 * lines.len());
                continue;
            }
            let message = [b"\x0b".as_slice(), bytes].concat();
            let Some((_, fields)) = parse_message(&message) else { continue };
            let mut all: Vec<&[u8]> =
                vec![b"0.5.0", b"linux", &[7; 16], b"3", b"500 1 9", b"1 2", b"60", b"1a2b", &[8; 16], b""];
            // kind >> 3 says at which field the given ones begin.
            for (at, field) in fields.iter().enumerate() {
                if let Some(place) = all.get_mut(at + usize::from(kind >> 3) % 10) {
                    *place = field;
                }
            }
            let Ok(new): Result<NewResult, _> = result(boards, &all) else { continue };
            if !boards.takes(new.board, &new.content) {
                store.not_counted(TITLE, new.board, &new.content, now).unwrap();
                continue;
            }
            if store.hand_in(TITLE, boards, account, &new, 3, now).unwrap() {
                let entry = expected.entry((account, new.board)).or_default();
                *entry = (entry.0 + 1, entry.1 + new.numbers.columns[0]);
            }
            assert!(!store.hand_in(TITLE, boards, account, &new, 3, now).unwrap());
            assert!(store.kept_results(Some(account), 10, 0).unwrap().len() <= 3);
            if kind == 0x33 {
                store.settle_against(account).unwrap();
            }
            assert!(store.contradicting(9).unwrap().iter().all(|by| by.alone <= by.times));
        }
        for ((account, board), (games, sum)) in expected {
            let (_, lines) = store.board(TITLE, boards, board, View::Player(account), 1).unwrap();
            assert_eq!((lines[0].games, lines[0].numbers.columns[0]), (games, sum));
        }
    });
});
