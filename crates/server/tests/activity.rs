// SPDX-License-Identifier: MIT
//! What players do, play and have earned, as the games ask for it.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Server, TITLE};
use std::time::Duration;
use warriorspy_client::activity::{Card, Doing, Record, Secret};
use warriorspy_client::{Channel, Chat};
use warriorspy_proto::channel::{Status, op};

const PASSWORD: &str = "SECRET12";
const RERUN: &str = "rerun";

/// A server with ReRun beside the test's game, for the same accounts.
fn server(more: &str) -> Server {
    Server::start(&format!("{more}\n[title:rerun]\nkey=RERUN1\naccounts={TITLE}"))
}

fn channel(server: &Server) -> Channel {
    Channel::connect(&server.endpoints, None).unwrap()
}

/// An account with a device key: its number and the key.
fn account(server: &Server, nick: &str) -> (i64, [u8; 32]) {
    let id = server.register(nick, PASSWORD).text(0).parse().unwrap();
    (id, server.key(nick, PASSWORD, "a device").try_into().unwrap())
}

fn befriend(server: &Server, one: &str, two: &str) {
    for (from, to) in [(one, two), (two, one)] {
        let mut chat = server.player(from, PASSWORD);
        chat.send(&format!("FRIEND ADD {to}")).unwrap();
        chat.until(" 822 ").unwrap();
    }
}

fn player(server: &Server, key: &[u8; 32], account: i64) -> std::io::Result<(Card, Vec<Record>)> {
    channel(server).player(RERUN, Secret::Key(key), Some(account))
}

#[test]
fn friends_see_what_is_played() {
    let server = server("");
    let [(alpha, alpha_key), (bravo, bravo_key), (_, charlie_key)] =
        ["Alpha", "Bravo", "Charlie"].map(|nick| account(&server, nick));
    befriend(&server, "Alpha", "Bravo");

    let next = channel(&server).playing(RERUN, &alpha_key, Doing::Match, "race", "dw_DS2_Arena").unwrap();
    assert_eq!(next, 60);
    let earned =
        [Record { number: 1, earned: 1_700_000_000, progress: 1 }, Record { number: 9, earned: 0, progress: 4 }];
    let kept = channel(&server).achievements(RERUN, Secret::Password("Alpha", PASSWORD.as_bytes()), &earned).unwrap();
    assert_eq!(kept, earned);

    let (card, records) = player(&server, &bravo_key, alpha).unwrap();
    assert_eq!((card.name.as_str(), card.state.as_str(), card.label.as_str()), ("Alpha", "match", "Cel Damage"));
    assert_eq!((card.mode.as_str(), card.place.as_str(), card.earned), ("race", "dw_DS2_Arena", 1));
    assert_eq!(records, earned);
    let (all, cards) = channel(&server).friends(RERUN, Secret::Key(&bravo_key), 0).unwrap();
    assert_eq!((all, &cards[..]), (1, &[card][..]));
    assert_eq!(channel(&server).friends(RERUN, Secret::Key(&bravo_key), 1).unwrap(), (1, vec![]));

    // A stranger gets the same answer as for a number that nobody has.
    let ask = |account: &str| {
        channel(&server).request(op::PLAYER, &[RERUN.as_bytes(), b"", &charlie_key, account.as_bytes()]).unwrap()
    };
    let nobody = ask("987654");
    assert_eq!((nobody.status, nobody.fields.len()), (Status::Empty as u8, 0));
    assert_eq!(ask(&alpha.to_string()), nobody);
    assert_eq!(ask("-1").status, Status::BadRequest as u8);

    let privacy = |key, set| channel(&server).privacy(RERUN, Secret::Key(key), set).unwrap();
    assert_eq!(privacy(&alpha_key, None), "friends");
    assert_eq!(privacy(&alpha_key, Some("everybody")), "everybody");
    assert!(player(&server, &charlie_key, alpha).is_ok());
    assert_eq!(privacy(&alpha_key, Some("nobody")), "nobody");
    assert_eq!(player(&server, &bravo_key, alpha).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    let (_, cards) = channel(&server).friends(RERUN, Secret::Key(&bravo_key), 0).unwrap();
    assert_eq!((cards[0].state.as_str(), cards[0].place.as_str(), cards[0].earned), ("hidden", "", 0));
    assert!(channel(&server).privacy(RERUN, Secret::Key(&alpha_key), Some("all")).is_err());
    assert_eq!(privacy(&alpha_key, Some("friends")), "friends");

    // The game ends.
    channel(&server).playing(RERUN, &alpha_key, Doing::Stopped, "", "").unwrap();
    let (card, _) = player(&server, &bravo_key, alpha).unwrap();
    assert_eq!((card.state.as_str(), card.title.as_str(), card.since), ("offline", "", 0));
    let (own, _) = channel(&server).player(RERUN, Secret::Key(&bravo_key), None).unwrap();
    assert_eq!((own.account, own.name.as_str()), (bravo, "Bravo"));
}

/// The released games only connect to the chat and tell their friends the mission.
#[test]
fn games_that_report_nothing_are_seen_too() {
    let server = server("");
    let [(alpha, _), (_, bravo_key)] = ["Alpha", "Bravo"].map(|nick| account(&server, nick));
    befriend(&server, "Alpha", "Bravo");
    let mut chat = server.player("Alpha", PASSWORD);
    let (card, _) = player(&server, &bravo_key, alpha).unwrap();
    assert_eq!((card.state.as_str(), card.title.as_str()), ("menus", TITLE));
    chat.send(&format!("JOIN {}!room ", common::LOBBY)).unwrap();
    chat.until(" 366 ").unwrap();
    // Nothing answers PRESENCE; the last one appears offline.
    for (presence, state) in [("PRESENCE 1 5 0 1", "match"), ("PRESENCE 1 5 0 0", "offline")] {
        chat.send(presence).unwrap();
        let seen = || player(&server, &bravo_key, alpha).unwrap().0.state == state;
        assert!(
            (0..50).any(|_| {
                std::thread::sleep(Duration::from_millis(50));
                seen()
            }),
            "{presence}"
        );
    }
    drop(chat);
}

#[test]
fn what_is_refused() {
    let server = server("activity_ops=1");
    let (_, key) = account(&server, "Alpha");
    let ask = |op: u8, fields: &[&[u8]]| channel(&server).request(op, fields).unwrap().status;
    let title = RERUN.as_bytes();
    let (bad, denied) = (Status::BadRequest as u8, Status::Denied as u8);
    let password = [title, b"Alpha", PASSWORD.as_bytes()];
    assert_eq!(ask(op::PLAYING, &[&password[..], &[b"1", b"", b""]].concat()), bad, "only with a key");
    assert_eq!(ask(op::PLAYING, &[title, b"", &key, b"9", b"", b""]), bad);
    assert_eq!(ask(op::PLAYING, &[title, b"", &key, b"1", b"<b>", b""]), bad);
    assert_eq!(ask(op::PLAYING, &[title, b"", &key, b"1", b""]), bad);
    assert_eq!(ask(op::PLAYING, &[title, b"", &[7; 32], b"1", b"", b""]), denied);
    assert_eq!(ask(op::FRIENDS, &[title, b"Alpha", b"WRONG123", b"0"]), denied);
    assert_eq!(ask(op::FRIENDS, &[title]), bad);
    assert_eq!(ask(op::ACHIEVEMENTS, &[TITLE.as_bytes(), b"", &key]), Status::Disabled as u8, "it has none");
    assert_eq!(ask(op::PLAYER, &[b"nosuchgame", b"", &key, b""]), Status::Disabled as u8);
    assert_eq!(ask(op::ACHIEVEMENTS, &[title, b"", &key, &[99; 13]]), bad);
    // Ten at once are more than any game needs.
    let all: Vec<u8> = (0..12).map(|_| ask(op::PLAYING, &[title, b"", &key, b"1", b"", b""])).collect();
    assert_eq!((all[0], all[11]), (0, Status::Limited as u8));
}

/// What ReRun's own operation stores is what the general one reads.
#[test]
fn reruns_operation_and_the_general_one_are_one_store() {
    let server = server("");
    let (_, key) = account(&server, "Alpha");
    let record = Record { number: 2, earned: 0, progress: 3 };
    let parts = [&[0; 5][..], &[7], &[0; 64]].concat();
    let fields: [&[u8]; 5] = [RERUN.as_bytes(), b"", &key, &record.encode(), &parts];
    let reply = channel(&server).request(129, &fields).unwrap();
    assert_eq!((reply.status, &reply.fields[..]), (0, &[record.encode().to_vec(), parts][..]));
    assert_eq!(channel(&server).achievements(RERUN, Secret::Key(&key), &[]).unwrap(), [record]);
}

/// A signed-in player of a title that shares the accounts.
fn chat(server: &Server, title: &str, key: &[u8], nick: &str) -> Chat {
    let reply = channel(server).request(op::LOGIN, &[title.as_bytes(), nick.as_bytes(), PASSWORD.as_bytes()]).unwrap();
    let mut chat = Chat::connect(&server.endpoints, title, key).unwrap();
    chat.sign_in(&reply.text(1), &reply.fields[2]).unwrap();
    chat
}

/// The lines about friends until one of them is as `wanted` says.
fn entry(chat: &mut Chat, wanted: impl Fn(&[&str]) -> bool) -> Vec<String> {
    loop {
        let line = chat.until(" 820 ").unwrap().pop().unwrap();
        let words: Vec<&str> = line.split(' ').collect();
        if wanted(&words) {
            return words.into_iter().map(Into::into).collect();
        }
    }
}

#[test]
fn avatars() {
    let server = server("activity_ops=1000");
    let [(alpha, alpha_key), (bravo, bravo_key), (charlie, charlie_key)] =
        ["Alpha", "Bravo", "Charlie"].map(|nick| account(&server, nick));
    let set = |key: &[u8; 32], number| channel(&server).avatar(RERUN, Secret::Key(key), number).unwrap();
    assert_eq!(set(&alpha_key, None), (1, vec![]));
    assert_eq!(set(&alpha_key, Some(7)), (7, vec![]));
    assert_eq!(set(&alpha_key, None), (7, vec![]));
    // What is no number from 1 to 255 is the first, and is no error.
    let raw = |own: &[&[u8]]| {
        channel(&server).request(op::AVATAR, &[&[RERUN.as_bytes(), b"", &alpha_key][..], own].concat()).unwrap()
    };
    for bad in [b"0".as_slice(), b"256", b"", b"-3", b"abc", b"99999999999999999999999", &[0xff; 200]] {
        assert_eq!(set(&alpha_key, Some(7)).0, 7);
        let reply = raw(&[bad]);
        assert_eq!((reply.status, reply.text(0).as_str()), (0, "1"), "{bad:?}");
    }
    assert_eq!(raw(&[b"1", b"2"]).status, Status::BadRequest as u8);
    let other = [TITLE.as_bytes(), b"", &alpha_key, b"3"];
    assert_eq!(channel(&server).request(op::AVATAR, &other).unwrap().status, Status::Disabled as u8);

    set(&alpha_key, Some(7));
    befriend(&server, "Alpha", "Bravo");
    assert_eq!(set(&bravo_key, Some(12)), (12, vec![(alpha, 7)]));
    assert_eq!(set(&alpha_key, None), (7, vec![(bravo, 12)]));
    // Of a request only the one who is asked sees who it is.
    set(&charlie_key, Some(20));
    let mut third = chat(&server, RERUN, b"RERUN1", "Charlie");
    third.send("FRIEND ADD Alpha").unwrap();
    assert_eq!(entry(&mut third, |_| true).last().unwrap(), "1");
    assert_eq!(set(&charlie_key, None), (20, vec![]));
    assert_eq!(set(&alpha_key, None), (7, vec![(bravo, 12), (charlie, 20)]));

    // In the game the lists say it by themselves, also when it changes; other games get the lines they know.
    let mut first = chat(&server, RERUN, b"RERUN1", "Alpha");
    let mut old = chat(&server, TITLE, common::KEY, "Alpha");
    first.send("FRIENDS").unwrap();
    old.send("FRIENDS").unwrap();
    let of = |id: i64, words: &[&str]| words[3] == id.to_string();
    let line = entry(&mut first, |words| of(bravo, words));
    assert_eq!((line.len(), line.last().unwrap().as_str()), (9, "12"), "{line:?}");
    let line = entry(&mut old, |words| of(bravo, words));
    assert_eq!((line.len(), line.last().unwrap().as_str()), (8, "0"), "{line:?}");
    set(&bravo_key, Some(255));
    entry(&mut first, |words| of(bravo, words) && words.last() == Some(&"255"));
    // An invitation is a mark on the same line.
    let mut second = chat(&server, RERUN, b"RERUN1", "Bravo");
    second.send("JOIN #GSP!rerun!room1 ").unwrap();
    second.until(" 366 ").unwrap();
    second.send(&format!("INVITE {alpha}")).unwrap();
    entry(&mut first, |words| {
        of(bravo, words) && words[5].parse::<u32>().unwrap() & 0x0800_0000 != 0 && words[8] == "255"
    });
}
