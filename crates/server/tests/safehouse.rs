// SPDX-License-Identifier: MIT
//! What SafeHouse uses: saves that describe themselves and replace nothing unseen, all of them in one request, boards
//! with names, trophies, and limits for each title.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, Server, TITLE};
use sha2::{Digest, Sha256};
use warriorspy_client::{Channel, Reply};
use warriorspy_proto::channel::{Status, op};

const TITLES: &str = "handshakes_per_ip=1000000\nboard_reads=1000\nactivity_ops=1000\n\
    [title:sly1]\naccounts=testgame\n[title:sly2]\naccounts=testgame\ncloud_ops=3\nwebsite=1\n[title:sly3]\naccounts=testgame\n\
    [title:hackpack]\naccounts=testgame\nwebsite=1\n[title:sly4]\naccounts=testgame\n\
    [title:runs]\naccounts=testgame\nkey=RUNS\nboard_results=4\nscore_boards=any% least 1000-9000\nminimum=2.0\n\
    [title:alone]\nservices=accounts, cloud\n";
const PASSWORD: &str = "Secret12";

fn ask(server: &Server, op: u8, fields: &[&[u8]]) -> Reply {
    Channel::connect(&server.endpoints, None).unwrap().request(op, fields).unwrap()
}

fn sha(data: &[u8]) -> Vec<u8> {
    Sha256::digest(data).to_vec()
}

/// An upload as SafeHouse makes it; the last reply.
fn upload(server: &Server, key: &[u8], title: &str, data: &[u8], description: &[u8], replaces: &[u8]) -> Reply {
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    let (size, described, own) = (data.len().to_string(), description.len().to_string(), sha(data));
    let fields: [&[u8]; 11] = [
        title.as_bytes(),
        b"",
        key,
        size.as_bytes(),
        &own,
        b"linux",
        b"0.6.0",
        b"Slot 1",
        b"1700000000",
        described.as_bytes(),
        replaces,
    ];
    let reply = channel.request(op::CLOUD_UPLOAD, &fields).unwrap();
    if reply.status != 0 {
        return reply;
    }
    if !description.is_empty() {
        channel.send(description).unwrap();
    }
    channel.send(data).unwrap();
    channel.reply().unwrap()
}

/// The saves of a LIST: title, SHA-256 and description.
fn list(server: &Server, key: &[u8], titles: &str) -> Vec<(String, Vec<u8>, Vec<u8>)> {
    let reply = ask(server, op::CLOUD_LIST, &[TITLE.as_bytes(), b"", key, titles.as_bytes()]);
    assert_eq!(reply.status, 0);
    let mut at = 0;
    let mut out = Vec::new();
    while at < reply.fields.len() {
        let parts: usize = reply.text(at + 8).parse().unwrap();
        let from = at + 9;
        assert_eq!((reply.text(at + 4), reply.text(at + 6)), ("linux".into(), "Slot 1".into()));
        out.push((reply.text(at), reply.fields[at + 2].clone(), reply.fields[from..from + parts].concat()));
        at = from + parts;
    }
    out
}

#[test]
fn saves_describe_themselves_and_replace_nothing_unseen() {
    let mut server = Server::start(TITLES);
    server.register("Player", PASSWORD);
    let key = server.key("Player", PASSWORD, "Test");
    assert_eq!(list(&server, &key, ""), []);

    let long = vec![b'x'; 5120];
    let first = upload(&server, &key, "sly1", b"one", &long, b"");
    assert_eq!((first.status, first.fields.len(), first.fields[1].clone()), (0, 7, sha(b"one")));
    assert_eq!(upload(&server, &key, "sly3", b"three", b"", b"").status, 0);
    // The title whose accounts these are has its saves in another table.
    assert_eq!(upload(&server, &key, TITLE, b"home", b"{}", b"").status, 0);

    // Another device was faster: it hears what is there now, and nothing is lost.
    let refused = upload(&server, &key, "sly1", b"two", b"2", b"");
    assert_eq!((refused.status, refused.text(0)), (Status::Changed as u8, "1".into()));
    assert_eq!((refused.fields[2].clone(), refused.text(8)), (sha(b"one"), "21".into()));
    assert_eq!(refused.fields[9..].concat(), long);
    assert_eq!(upload(&server, &key, "sly1", b"two", b"2", &sha(b"other")).status, Status::Changed as u8);
    let gone = upload(&server, &key, "hackpack", b"two", b"2", &sha(b"one"));
    assert_eq!((gone.status, gone.text(0), gone.fields.len()), (Status::Changed as u8, "0".into(), 1));
    assert_eq!(upload(&server, &key, "sly1", b"two", b"2", &sha(b"one")).status, 0);
    assert_eq!(upload(&server, &key, "hackpack", b"pack", b"p", b"*").status, 0);

    let all = list(&server, &key, "");
    let line = |title: &str, data: &[u8], text: &[u8]| (title.to_owned(), sha(data), text.to_vec());
    let wanted = [
        line(TITLE, b"home", b"{}"),
        line("sly1", b"two", b"2"),
        line("sly3", b"three", b""),
        line("hackpack", b"pack", b"p"),
    ];
    assert_eq!(all, wanted);
    assert_eq!(list(&server, &key, "sly3 sly1 nothing alone"), [wanted[2].clone(), wanted[1].clone()]);

    // What the released games send and get has not changed: three fields, seven fields, no description.
    let info = ask(&server, op::CLOUD_INFO, &[b"sly1", b"", &key]);
    assert_eq!((info.fields.len(), info.fields[2].clone()), (8, sha(b"two")));
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    let own = sha(b"old form");
    let fields: [&[u8]; 9] = [b"sly1", b"", &key, b"8", &own, b"linux", b"0.5", b"Slot 1", b"1"];
    assert_eq!(channel.request(op::CLOUD_UPLOAD, &fields).unwrap().status, 0);
    channel.send(b"old form").unwrap();
    let stored = channel.reply().unwrap();
    assert_eq!((stored.status, stored.fields.len()), (0, 7));
    assert_eq!(list(&server, &key, "sly1"), [line("sly1", b"old form", b"")]);

    // It is all there after a power cut.
    server.kill();
    server.run();
    assert_eq!(list(&server, &key, "hackpack"), [wanted[3].clone()]);
    assert_eq!(ask(&server, op::CLOUD_DELETE, &[b"hackpack", b"", &key]).status, 0);
    assert_eq!(list(&server, &key, "hackpack"), []);
}

#[test]
fn uploads_that_are_none() {
    let server = Server::start(TITLES);
    server.register("Player", PASSWORD);
    let key = server.key("Player", PASSWORD, "Test");
    let own = sha(b"one");
    let send = |described: &[u8], replaces: &[u8], records: &[&[u8]]| {
        let mut channel = Channel::connect(&server.endpoints, None).unwrap();
        let fields: [&[u8]; 11] =
            [b"sly1", b"", &key, b"3", &own, b"linux", b"0.6.0", b"Slot 1", b"1", described, replaces];
        let reply = channel.request(op::CLOUD_UPLOAD, &fields).unwrap();
        if reply.status != 0 {
            return reply.status;
        }
        records.iter().for_each(|record| channel.send(record).unwrap());
        channel.reply().unwrap().status
    };
    let bad = Status::BadRequest as u8;
    assert_eq!(send(b"5121", b"", &[]), bad);
    assert_eq!(send(b"-1", b"", &[]), bad);
    assert_eq!(send(b"", b"", &[]), bad);
    assert_eq!(send(b"0", b"any", &[]), bad);
    assert_eq!(send(b"4", b"", &[b"abc", b"one"]), bad);
    assert_eq!(send(b"3", b"", &[b"abc", b"two"]), bad);
    assert_eq!(list(&server, &key, ""), []);
    assert_eq!(send(b"3", b"", &[b"abc", b"one"]), 0);
    let many = ["sly1"; 11].join(" ");
    assert_eq!(ask(&server, op::CLOUD_LIST, &[b"sly1", b"", &key, many.as_bytes()]).status, bad);
    assert_eq!(ask(&server, op::CLOUD_LIST, &[b"sly1", b"", &[1; 32], b""]).status, Status::Denied as u8);
    assert_eq!(ask(&server, op::CLOUD_LIST, &[b"nothing", b"", &key, b""]).status, Status::Disabled as u8);
    assert_eq!(ask(&server, op::CLOUD_LIST, &[b"sly1", b"", &key]).status, bad);
}

#[test]
fn a_title_has_limits_of_its_own() {
    let server = Server::start(&format!("cloud_ops=2\ncloud_bytes=100\n{TITLES}"));
    server.register("Player", PASSWORD);
    let key = server.key("Player", PASSWORD, "Test");
    let info = |title: &str| ask(&server, op::CLOUD_INFO, &[title.as_bytes(), b"", &key]).status;
    let limited = Status::Limited as u8;
    assert_eq!([info("sly2"), info("sly2"), info("sly2"), info("sly2")], [0, 0, 0, limited]);
    assert_eq!([info(TITLE), info("runs"), info(TITLE)], [0, 0, limited], "these two share the server's limit");
    assert_eq!([info("sly1"), info("sly1"), info("sly1")], [0, 0, 0]);
    // SafeHouse's saves have room of their own, and an end.
    assert_eq!(upload(&server, &key, "sly1", &[7; 200], b"", b"").status, 0);
    assert_eq!(upload(&server, &key, "sly1", &vec![7; (4 << 20) + 1], b"", b"*").status, Status::TooLarge as u8);
}

fn score(server: &Server, key: &[u8], title: &str, board: &str, value: &str) -> (u8, Vec<String>) {
    let fields = [title.as_bytes(), b"", key, b"2.1", b"linux", board.as_bytes(), value.as_bytes()];
    let reply = ask(server, op::SCORE, &fields);
    (reply.status, (0..reply.fields.len()).map(|at| reply.text(at)).collect())
}

/// How many there are, and rank, name and value of each line.
fn scores(server: &Server, key: &[u8], [board, view, at, count]: [&str; 4]) -> (u8, String, Vec<String>) {
    let [board, view, at, count] = [board, view, at, count].map(str::as_bytes);
    let reply = ask(server, op::SCORES, &[b"hackpack", b"", key, b"0.6.0", board, view, at, count]);
    if reply.status != 0 {
        return (reply.status, String::new(), vec![]);
    }
    let fields: Vec<String> = (2..reply.fields.len()).map(|at| reply.text(at)).collect();
    assert_eq!((reply.text(1).as_str(), fields.len() % 7), ("7", 0));
    let lines = fields.chunks(7).map(|line| format!("{} {} {}", line[0], line[2], line[3])).collect();
    (0, reply.text(0), lines)
}

#[test]
fn every_stage_of_the_hackpack_has_a_board() {
    let server = Server::start(TITLES);
    let keys = ["Anna", "Bert", "Carl"].map(|nick| {
        server.register(nick, PASSWORD);
        server.key(nick, PASSWORD, "Test")
    });
    for arcade in ["SparkRunner", "SystemCracker", "AlterEgo"] {
        for stage in 'A'..='T' {
            let board = format!("{arcade}{stage}");
            let handed = score(&server, &keys[0], "hackpack", &board, "230000");
            assert_eq!(handed, (0, ["1", "230000", "1", "1"].map(String::from).to_vec()), "{board}");
            assert_eq!(scores(&server, &keys[0], [&board, "rank", "", "10"]).2, ["1 Anna 230000"]);
        }
    }
    let board = "SparkRunnerG";
    let give = |who: usize, value: &str| score(&server, &keys[who], "hackpack", board, value).1.join(" ");
    assert_eq!(give(1, "300000"), "1 300000 1 2");
    assert_eq!(give(2, "230000"), "1 230000 3 3", "Anna had it first");
    assert_eq!(give(1, "299999"), "0 300000 1 3");
    assert_eq!(give(1, "300000"), "0 300000 1 3", "an answer that got lost");
    assert_eq!(give(0, "300001"), "1 300001 1 3");
    let see = |who: &[u8], view: &str, at: &str, count: &str| scores(&server, who, [board, view, at, count]);
    let all = ["1 Anna 300001", "2 Bert 300000", "3 Carl 230000"].map(String::from);
    assert_eq!(see(&keys[2], "rank", "", "100"), (0, "3".into(), all.to_vec()));
    assert_eq!(see(&keys[2], "rank", "2", "1"), (0, "3".into(), all[1..2].to_vec()));
    assert_eq!(see(&keys[2], "around", "", "1").2, all[2..]);
    assert_eq!(see(&keys[2], "friends", "", "10"), (0, "1".into(), all[2..].to_vec()));
    // Without an account: the boards, but nobody's friends.
    assert_eq!(see(b"", "rank", "", "100").2, all);
    for view in ["friends", "around", "player"] {
        assert_eq!(see(b"", view, "", "10").0, Status::BadRequest as u8, "{view}");
    }
    assert_eq!(see(&[1; 32], "rank", "", "10").0, Status::Denied as u8);
    assert_eq!(see(&keys[0], "rank", "", "101").0, Status::BadRequest as u8);
    assert_eq!(scores(&server, &keys[0], ["SparkRunnerU", "rank", "", "9"]).0, Status::BadRequest as u8);

    // What no game can have, and what there is no board for.
    let status = |title: &str, board: &str, value: &str| score(&server, &keys[0], title, board, value).0;
    assert_eq!(status("hackpack", board, "0"), Status::Implausible as u8);
    assert_eq!(status("hackpack", board, "100000000"), Status::Implausible as u8);
    assert_eq!(status("hackpack", board, "-5"), Status::BadRequest as u8);
    assert_eq!(status("hackpack", "SparkRunnerU", "5"), Status::NotCounted as u8);
    assert_eq!(status("sly2", board, "5"), Status::Disabled as u8);

    // The least number is the best of a time, and a title has its own limit for an hour.
    let run = |who: usize, value: &str| score(&server, &keys[who], "runs", "any%", value);
    assert_eq!(run(0, "5000").1.join(" "), "1 5000 1 1");
    assert_eq!(run(1, "4000").1.join(" "), "1 4000 1 2");
    assert_eq!(run(0, "6000").1.join(" "), "0 5000 2 2");
    assert_eq!((run(0, "999").0, run(0, "4500").0), (Status::Implausible as u8, 0));
    assert_eq!(run(0, "1000").0, Status::Limited as u8);
    let old: [&[u8]; 7] = [b"runs", b"", &keys[2], b"1.9", b"linux", b"any%", b"4000"];
    assert_eq!(ask(&server, op::SCORE, &old).status, Status::UpdateRequired as u8);

    // An administrator takes a score away, and then all of a player's.
    server.register("Boss", PASSWORD);
    assert!(server.command(&["admin", "server.ini", "grant", "Boss"]).status.success());
    let mut panel = Browser::sign_in(&server, "Boss", PASSWORD);
    let id = ask(&server, op::LOGIN, &[TITLE.as_bytes(), b"", &keys[0]]).text(0);
    let page = panel.get(&server, &format!("/admin/account?id={id}"));
    assert!(page.contains("hackpack, SparkRunnerG") && page.contains("300001"), "{page}");
    let one = [("id", id.as_str()), ("title", "hackpack"), ("result", "score"), ("board", board)];
    panel.post(&server, "/admin/boards", &one);
    assert_eq!(see(b"", "rank", "", "100").2, ["1 Bert 300000", "2 Carl 230000"]);
    assert_eq!(scores(&server, b"", ["AlterEgoA", "rank", "", "9"]).1, "1");
    panel.get(&server, &format!("/admin/account?id={id}"));
    panel.post(&server, "/admin/boards", &[("id", &id), ("title", "hackpack"), ("result", "all")]);
    assert_eq!(scores(&server, b"", ["AlterEgoA", "rank", "", "9"]).1, "0");
    assert_eq!(status("hackpack", board, "7"), 0);
}

#[test]
fn trophies_of_two_devices() {
    let server = Server::start(TITLES);
    server.register("Player", PASSWORD);
    let key = server.key("Player", PASSWORD, "Test");
    let record = |number: u8, earned: i64| [&[number][..], &earned.to_be_bytes(), &1u32.to_be_bytes()].concat();
    let merge = |title: &str, records: &[u8]| ask(&server, op::ACHIEVEMENTS, &[title.as_bytes(), b"", &key, records]);
    assert_eq!(merge("hackpack", &[record(0, 1_700_000_000), record(14, 1_700_000_500)].concat()).status, 0);
    let both = merge("hackpack", &[record(0, 1_600_000_000), record(3, 1_700_000_100)].concat());
    let wanted = [record(0, 1_600_000_000), record(3, 1_700_000_100), record(14, 1_700_000_500)].concat();
    assert_eq!((both.status, both.fields.concat()), (0, wanted));
    assert_eq!(merge("hackpack", &record(15, 1)).status, Status::BadRequest as u8);
    // 50 trophies: more than one field takes, so they come in several requests.
    for part in (0..50).collect::<Vec<u8>>().chunks(19) {
        let records: Vec<u8> = part.iter().flat_map(|&number| record(number, 1_700_000_000)).collect();
        assert_eq!(merge("sly4", &records).status, 0);
    }
    let all = ask(&server, op::ACHIEVEMENTS, &[b"sly4", b"", &key]);
    assert_eq!(all.fields.concat().len(), 50 * 13);

    // The first three games' have 36 each, and grades.
    for title in ["sly1", "sly2", "sly3"] {
        assert_eq!(merge(title, &[record(0, 1_700_000_000), record(35, 1_700_000_100)].concat()).status, 0);
        assert_eq!(merge(title, &record(36, 1)).status, Status::BadRequest as u8);
        let kept = ask(&server, op::ACHIEVEMENTS, &[title.as_bytes(), b"", &key]).fields.concat();
        assert_eq!(kept, [record(0, 1_700_000_000), record(35, 1_700_000_100)].concat(), "{title}");
    }
    let page = server.http("GET /games/sly2 HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(page.contains("36 achievements") && page.contains("The Sly Collection"), "{page}");
    assert!(page.contains("<b>Unlikely Bandit</b> <span class=\"grade platinum\">Platinum</span>"), "{page}");
    let picture = page.split("src=\"").find(|part| part.contains("trophy_35.png")).unwrap().split('"').next().unwrap();
    let picture = server.http(&format!("GET {picture} HTTP/1.1\r\nHost: x\r\n\r\n"));
    let size = include_bytes!("../static/achievements/sly2/35.png").len();
    assert!(picture.starts_with("HTTP/1.1 200") && picture.contains(&format!("Content-Length: {size}\r\n")));
    assert!(server.http("GET /games/sly1 HTTP/1.1\r\nHost: x\r\n\r\n").starts_with("HTTP/1.1 404"));

    // The website shows the games that the configuration turns on there, and no other.
    let page = server.http("GET /games HTTP/1.1\r\nHost: x\r\n\r\n");
    assert!(page.contains("Bentley") && page.contains("Sly 2") && !page.contains("Thieves in Time"), "{page}");
    assert!(server.http("GET /games/sly4 HTTP/1.1\r\nHost: x\r\n\r\n").starts_with("HTTP/1.1 404"));
    let page = Browser::sign_in(&server, "Player", PASSWORD).get(&server, "/player/Player");
    assert!(page.contains("Three stages") && !page.contains("Trophy 7"), "{page}");
}

#[test]
fn a_player_changes_and_deletes_the_account() {
    let server = Server::start(TITLES);
    for nick in ["Player", "Other", "Boss"] {
        server.register(nick, PASSWORD);
    }
    assert!(server.command(&["admin", "server.ini", "grant", "Boss"]).status.success());
    let key = server.key("Player", PASSWORD, "Test");
    let manage = |nick: &str, password: &str, what: &str, value: &str| {
        let fields = ["sly1", nick, password, what, value].map(str::as_bytes);
        let reply = ask(&server, op::MANAGE, &fields);
        (reply.status, reply.fields.first().map(|field| String::from_utf8_lossy(field).into_owned()))
    };
    let status = |status: Status| (status as u8, None);
    assert_eq!(manage("Player", "wrong", "password", "Better12"), status(Status::Denied));
    let by_key = ask(&server, op::MANAGE, &[b"sly1", b"", &key, b"delete", b""]);
    assert_eq!(by_key.status, Status::BadRequest as u8, "a key is not enough");
    assert_eq!(manage("Player", PASSWORD, "password", ""), status(Status::BadRequest));
    assert_eq!(manage("Player", PASSWORD, "email", "a@example.org"), status(Status::BadRequest));

    assert_eq!(manage("Player", PASSWORD, "signout", ""), status(Status::Ok));
    assert_eq!(server.with_key(op::LOGIN, &key).status, Status::Denied as u8);
    let key = server.key("Player", PASSWORD, "Test");
    assert_eq!(manage("Player", PASSWORD, "password", "Better12"), status(Status::Ok));
    assert_eq!(server.with_key(op::LOGIN, &key).status, Status::Denied as u8, "every device signs in anew");
    assert_eq!(manage("Player", PASSWORD, "delete", ""), status(Status::Denied));
    let key = server.key("Player", "Better12", "Test");

    assert_eq!(manage("Player", "Better12", "name", "0ther"), status(Status::Taken));
    assert_eq!(manage("Player", "Better12", "name", "x"), status(Status::Taken));
    assert_eq!(manage("Player", "Better12", "name", "Raccoon"), (0, Some("Raccoon".into())));
    let (limited, when) = manage("Raccoon", "Better12", "name", "Badger");
    assert_eq!(limited, Status::Limited as u8);
    assert!(when.unwrap().parse::<i64>().unwrap() > 1_700_000_000);
    assert_eq!(manage("Player", "Better12", "name", "RACCOON"), (0, Some("RACCOON".into())), "only the capitals");
    assert_eq!(server.with_key(op::LOGIN, &key).text(1), "RACCOON");

    assert_eq!(upload(&server, &key, "sly1", b"one", b"1", b"").status, 0);
    assert_eq!(score(&server, &key, "hackpack", "AlterEgoA", "5").0, 0);
    let mut browser = Browser::sign_in(&server, "Raccoon", "Better12");
    let copy = browser.get(&server, "/account/data");
    assert!(copy.contains("filename=\"warriorspy.json\"") && copy.contains("\"AlterEgoA\""), "{copy}");
    assert!(server.http("GET /account/data HTTP/1.1\r\nHost: x\r\n\r\n").contains("Location: /login"));
    browser.get(&server, "/account");
    let page = browser.post(&server, "/account/delete", &[("password", "Better12")]);
    assert!(page.contains("Tick the box"), "{page}");
    let page = browser.post(&server, "/account/delete", &[("password", "wrong"), ("sure", "1")]);
    assert!(page.contains("The current password is wrong."), "{page}");
    let page = browser.post(&server, "/account/delete", &[("password", "Better12"), ("sure", "1")]);
    assert!(page.contains("Your account is deleted"), "{page}");
    assert!(browser.get(&server, "/account").contains("Location: /login"));
    assert_eq!(server.with_key(op::LOGIN, &key).status, Status::Denied as u8);
    assert_ne!(server.ask(op::LOGIN, "Raccoon", "Better12").status, 0);
    assert_eq!(server.register("Raccoon", "Better12").status, Status::Taken as u8);
    assert_eq!(scores(&server, b"", ["AlterEgoA", "rank", "", "9"]).1, "0");

    assert_eq!(manage("Boss", PASSWORD, "delete", ""), status(Status::BadRequest));
    assert_eq!(manage("Other", PASSWORD, "delete", ""), status(Status::Ok));
    let boss = Browser::sign_in(&server, "Boss", PASSWORD).get(&server, "/admin/account?id=2");
    assert!(boss.contains("The player deleted this account"), "{boss}");
}
