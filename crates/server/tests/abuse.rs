// SPDX-License-Identifier: MIT
//! What somebody may try who means harm, on the website and on the account channel.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, Server, TITLE};
use std::net::UdpSocket;
use std::time::{Duration, Instant};
use warriorspy_client::activity::{Doing, Secret};
use warriorspy_client::{Channel, Chat, host};
use warriorspy_proto::channel::op;

const PASSWORD: &str = "SECRET12";
/// Longer than the website keeps its lists.
const KEPT: Duration = Duration::from_millis(5200);

fn rerun(limits: &str) -> Server {
    Server::start(&format!("{limits}\n[title:rerun]\nkey=RERUN1\naccounts={TITLE}"))
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn key(server: &Server, nick: &str) -> [u8; 32] {
    server.key(nick, PASSWORD, "a device").try_into().unwrap()
}

/// A signed-in player of ReRun.
fn plays(server: &Server, nick: &str) -> Chat {
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    let reply = channel.request(op::LOGIN, &[b"rerun", nick.as_bytes(), PASSWORD.as_bytes()]).unwrap();
    assert_eq!(reply.status, 0);
    let mut chat = Chat::connect(&server.endpoints, "rerun", b"RERUN1").unwrap();
    chat.sign_in(&reply.text(1), &reply.fields[2]).unwrap();
    chat
}

fn reports(server: &Server, name: &str) -> UdpSocket {
    let socket = server.endpoints.udp(server.endpoints.master).unwrap();
    let [high, low] = socket.local_addr().unwrap().port().to_be_bytes();
    let values = [("gamename", "rerun"), ("hostname", name), ("numplayers", "1"), ("maxplayers", "8")];
    host(&socket, b"RERUN1", [1, 2, high, low], &values).unwrap();
    socket
}

/// Only what is a file counts as one.
#[test]
fn a_page_that_is_called_like_a_picture_costs_as_much_as_a_page() {
    let server = rerun("web_requests=1");
    let refused = |path: &str| {
        let answers = (0..30).map(|_| server.http(&format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n")));
        answers.filter(|answer| answer.contains(" 429 ")).count()
    };
    assert_eq!(refused("/games/rerun/toon_star.png"), 0);
    assert!(refused("/player/Alpha.png") > 15);
}

/// Each of these can write to the disk, so an account has as many as of the others.
#[test]
fn requests_of_a_titles_module_are_limited_per_account() {
    let server = rerun("activity_ops=1\nhandshakes_per_ip=1000");
    server.register("Alpha", PASSWORD);
    let key = key(&server, "Alpha");
    let ask = |op: u8, field: &[u8]| {
        let mut channel = Channel::connect(&server.endpoints, None).unwrap();
        channel.request(op, &[b"rerun", b"", &key, field]).unwrap().status
    };
    let answers: Vec<u8> = (0..30).map(|n| ask(130, &[n; 148])).collect();
    assert_eq!((answers[0], answers[9], answers[29]), (0, 0, 4), "{answers:?}");
    assert_eq!(ask(op::PLAYER, b""), 4, "one allowance for all of them");
}

/// A host can write any name into its report.
#[test]
fn nobody_hosts_in_the_name_of_somebody_else() {
    let server = rerun("web_requests=1000");
    for nick in ["Alpha", "Bravo"] {
        server.register(nick, PASSWORD);
    }
    let mut alpha = plays(&server, "Alpha");
    let mut bravo = plays(&server, "Bravo");
    bravo.send("JOIN #GSP!rerun!party_1 ").unwrap();
    bravo.until(" 366 ").unwrap();
    alpha.send("JOIN #GSP!rerun!room1 ").unwrap();
    alpha.until(" 366 ").unwrap();
    let _games = [reports(&server, "Alpha"), reports(&server, "Bravo"), reports(&server, "Alpha")];
    let page = Browser::default().get(&server, "/games/rerun");
    assert!(page.contains("<b>3</b> open games"), "{page}");
    assert!(!page.contains("Bravo"), "is signed in and leads a party, but has no game's room");
    assert_eq!(page.matches(">Alpha<").count(), 1, "nobody hosts two games");
    assert!(page.find(">Alpha<").unwrap() < page.find("A player").unwrap(), "whom the server knows comes first");
}

/// The game's reports go on for a while after the chat connection has ended.
#[test]
fn who_appears_offline_does_so_after_leaving() {
    let server = rerun("web_requests=1000");
    server.register("Alpha", PASSWORD);
    let (alpha, secret) = (key(&server, "Alpha"), Secret::Password("Alpha", PASSWORD.as_bytes()));
    let channel = || Channel::connect(&server.endpoints, None).unwrap();
    channel().privacy("rerun", secret, Some("everybody")).unwrap();
    let report = || channel().playing("rerun", &alpha, Doing::Menus, "", "").unwrap();
    let mut web = Browser::default();
    let mut chat = plays(&server, "Alpha");
    report();
    assert!(web.get(&server, "/player/Alpha").contains("Playing <b>Cel Damage</b>"));
    chat.send("PRESENCE 0 0 0 0").unwrap();
    wait_until("offline", || web.get(&server, "/player/Alpha").contains("Not playing now."));
    drop(chat);
    std::thread::sleep(KEPT);
    report();
    assert!(web.get(&server, "/player/Alpha").contains("Not playing now."));
    assert!(!web.get(&server, "/games/rerun").contains("player online"));
    let mut chat = plays(&server, "Alpha");
    chat.send("PRESENCE 0 0 0 1").unwrap();
    wait_until("here again", || web.get(&server, "/player/Alpha").contains("Playing <b>Cel Damage</b>"));
}

/// "Nobody" is also what friends see in the games.
#[test]
fn who_shows_nothing_does_so_in_the_friends_lists_of_the_games() {
    let server = rerun("web_requests=1000");
    for nick in ["Alpha", "Bravo"] {
        server.register(nick, PASSWORD);
    }
    let [mut alpha, mut bravo] = ["Alpha", "Bravo"].map(|nick| plays(&server, nick));
    alpha.send("FRIEND ADD Bravo").unwrap();
    alpha.until(" 822 ").unwrap();
    bravo.send("FRIEND ADD Alpha").unwrap();
    bravo.until(" 822 ").unwrap();
    alpha.send("JOIN #GSP!rerun!room1 ").unwrap();
    alpha.send("PRESENCE 1 77 0 1").unwrap();
    let last = |lines: &[String]| lines.last().unwrap().split(' ').skip(5).collect::<Vec<_>>().join(" ");
    // The lists come by themselves.
    wait_until("online and playing, activity, level, avatar", || last(&bravo.until(" 820 ").unwrap()) == "3 3 77 1");
    let mut web = Browser::sign_in(&server, "Alpha", PASSWORD);
    web.get(&server, "/account");
    web.post(&server, "/account/privacy", &[("audience", "nobody")]);
    wait_until("online, no more", || last(&bravo.until(" 820 ").unwrap()) == "1 0 0 1");
}

/// Requests that no browser sends get an answer or none, and the site goes on.
#[test]
fn strange_requests() {
    let server = rerun("web_requests=100000");
    let long = "a".repeat(3000);
    for target in [
        "/player/%00%0d%0aSet-Cookie:x=1",
        "/player/..%2f..%2fetc",
        "/player/%F0%9F%98%80",
        "/games/rerun/../../static/site.css",
        "/games/rerun/%2e%2e",
        "/games/rerun?page=18446744073709551616",
        "/games/rerun?page=-1&refresh=%22%3E%3Cb%3E",
        "/games//",
        "/static/",
        "/friends?done=%3Cb%3E",
        &format!("/{long}"),
    ] {
        for method in ["GET", "POST", "HEAD", "get", "\u{7f}"] {
            let answer = server.http(&format!("{method} {target} HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\n\r\n"));
            let head = answer.split_once("\r\n\r\n").map_or("", |(head, _)| head);
            assert!(head.starts_with("HTTP/1.1 ") && !head.contains("HTTP/1.1 500"), "{method} {target}: {answer}");
            assert!(!head.contains("Set-Cookie: x") && !answer.contains("<b>\""), "{method} {target}: {answer}");
        }
    }
    assert!(!server.log().contains("panic"), "{}", server.log());
}
