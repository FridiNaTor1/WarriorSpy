// SPDX-License-Identifier: MIT
//! A database that release 1.0.0 wrote, opened by this server.
//!
//! `tests/data/release-1.0.0.sql` was made by that release's program: accounts, friends, play time, a leaderboard
//! result, a cross-save, a device key, a former name and a setting. To make another one: build the old program, run
//! `WARRIORSPY_OLD_PROGRAM=PATH cargo test --test old_database -- --ignored`, and dump the file it names (the sqlite3
//! shell's `.dump`).
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, Server, TITLE};
use sha2::{Digest, Sha256};
use warriorspy_client::Channel;
use warriorspy_client::activity::{Record, Secret};
use warriorspy_proto::channel::{Status, op};

const DUMP: &str = include_str!("data/release-1.0.0.sql");
const PASSWORD: &str = "Secret12";
const MORE: &str = "[title:testgame]\nboards=0\nboard_columns=score 0-1000\nboard_rating=score/games\n[title:rerun]\nkey=RERUN1\naccounts=testgame\n";

#[test]
#[ignore = "makes the data"]
fn make() {
    let mut server = Server::start(MORE);
    let key = {
        server.register("Alpha", PASSWORD);
        server.register("Bravo", PASSWORD);
        server.register("Charlie", PASSWORD);
        server.key("Alpha", PASSWORD, "Deck")
    };
    for (from, to) in [("Alpha", "Bravo"), ("Bravo", "Alpha"), ("Charlie", "Alpha")] {
        let mut chat = server.player(from, PASSWORD);
        chat.send(&format!("FRIEND ADD {to}")).unwrap();
        chat.until(" 822 ").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(1100));
    }
    let title = TITLE.as_bytes();
    let result: [&[u8]; 13] =
        [title, b"", &key, b"1.0.0", b"linux", &[5; 16], b"0", b"850", b"", b"300", b"abcd", &[6; 16], b""];
    let reply = Channel::connect(&server.endpoints, None).unwrap().request(op::BOARD_RESULT, &result).unwrap();
    assert_eq!(reply.status, 0);
    let save = b"a save of an old game";
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    let (size, sha) = (save.len().to_string(), Sha256::digest(save));
    let upload = [title, b"", &key, size.as_bytes(), &sha, b"linux", b"1.0.0", b"Profile", b"1700000000"];
    assert_eq!(channel.request(op::CLOUD_UPLOAD, &upload).unwrap().status, 0);
    channel.send(save).unwrap();
    assert_eq!(channel.reply().unwrap().status, 0);
    let mut browser = Browser::sign_in(&server, "Charlie", PASSWORD);
    browser.post(&server, "/account/name", &[("nick", "Delta"), ("password", PASSWORD)]);
    assert!(server.stop());
    let to = std::env::temp_dir().join("release.sqlite3");
    let from = rusqlite::Connection::open(server.path("accounts.sqlite3")).unwrap();
    from.execute("VACUUM INTO ?", [to.to_str().unwrap()]).unwrap();
    println!("{} key {key:?}", to.display());
}

/// Every row of every table that the old release had.
fn rows(db: &rusqlite::Connection, tables: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for table in tables {
        let mut query = db.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let count = query.column_count();
        let mut found = query.query([]).unwrap();
        while let Some(row) = found.next().unwrap() {
            let values: Vec<_> = (0..count).map(|at| format!("{:?}", row.get_ref(at).unwrap())).collect();
            out.push(format!("{table}: {}", values.join(" ")));
        }
    }
    out
}

fn tables(db: &rusqlite::Connection) -> Vec<String> {
    let mut query = db.prepare("SELECT name FROM sqlite_master WHERE type='table' ORDER BY name").unwrap();
    query.query_map([], |row| row.get(0)).unwrap().map(Result::unwrap).collect()
}

#[test]
fn a_database_of_release_1_0_0() {
    let mut server = Server::prepare(MORE);
    let path = server.path("accounts.sqlite3");
    let old = rusqlite::Connection::open(&path).unwrap();
    old.execute_batch(DUMP).unwrap();
    old.pragma_update(None, "user_version", 5).unwrap();
    let known = tables(&old);
    assert!(
        !known.iter().any(|name| ["title_achievements", "title_avatars", "title_privacy"].contains(&name.as_str()))
    );
    let before = rows(&old, &known);
    assert!(before.len() > 20, "{before:#?}");
    drop(old);
    let dry = server.command(&["db", "migrate", "accounts.sqlite3", "--dry-run"]);
    assert!(dry.status.success(), "{}", common::text(&dry));
    let moved = server.command(&["db", "migrate", "accounts.sqlite3"]);
    assert!(moved.status.success(), "{}", common::text(&moved));
    let now = rusqlite::Connection::open(&path).unwrap();
    assert_eq!(rows(&now, &known), before, "not one row changed");
    let added: Vec<_> = tables(&now).into_iter().filter(|name| !known.contains(name)).collect();
    assert_eq!(added, ["title_achievements", "title_avatars", "title_board_scores", "title_privacy", "title_saves"]);
    drop(now);

    server.run();
    let ask = || Channel::connect(&server.endpoints, None).unwrap();
    let alpha = Secret::Password("Alpha", PASSWORD.as_bytes());
    let (card, _) = ask().player(TITLE, alpha, None).unwrap();
    assert_eq!((card.name.as_str(), card.last > 1_700_000_000), ("Alpha", true), "it has played");
    let (all, cards) = ask().friends(TITLE, alpha, 0).unwrap();
    assert_eq!((all, cards[0].name.as_str(), cards[0].state.as_str()), (1, "Bravo", "offline"));
    assert_eq!(ask().privacy(TITLE, alpha, None).unwrap(), "friends");
    let one = Record { number: 1, earned: 1_700_000_000, progress: 1 };
    assert_eq!(ask().achievements("rerun", alpha, &[one]).unwrap(), [one]);
    let read: [&[u8]; 8] = [TITLE.as_bytes(), b"Alpha", PASSWORD.as_bytes(), b"1.0.0", b"0", b"rank", b"", b"5"];
    let board = ask().request(op::BOARD_READ, &read).unwrap();
    assert_eq!((board.status, board.text(4)), (Status::Ok as u8, "Alpha".into()));
    assert!(Browser::sign_in(&server, "Delta", PASSWORD).get(&server, "/account").contains("Delta"));
}
