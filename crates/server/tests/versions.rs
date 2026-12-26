// SPDX-License-Identifier: MIT
//! A title that is played by its newest release only: what older games are told and refused, and where the server
//! learns of a release. The times are written into the files; no test waits for them.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, KEY, LOBBY, Server, TITLE, run, text};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use warriorspy_client::{Channel, Chat, Reply, games, host};
use warriorspy_proto::channel::{Status, message, op};

const PASSWORD: &str = "SECRET12";
const UPDATE: u8 = Status::UpdateRequired as u8;

fn unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64
}

/// Writes what the updater would: each release and how many seconds ago it was first seen.
fn out(server: &Server, releases: &[(&str, i64)]) {
    let list: Vec<Value> =
        releases.iter().map(|(version, ago)| json!({ "version": version, "since": unix() - ago })).collect();
    let text = json!({ "latest": releases[0].0, "releases": list }).to_string();
    std::fs::write(server.path("new.json"), text).unwrap();
    std::fs::rename(server.path("new.json"), server.path("latest.json")).unwrap();
}

fn ask(server: &Server, op: u8, fields: &[&str]) -> Reply {
    let fields: Vec<&[u8]> = [TITLE].iter().chain(fields).map(|field| field.as_bytes()).collect();
    Channel::connect(&server.endpoints, None).unwrap().request(op, &fields).unwrap()
}

/// The field of words (or of the restart) and the text of a news answer.
fn news(server: &Server, fields: &[&str]) -> (String, String) {
    let fields: Vec<&[u8]> = [TITLE].iter().chain(fields).map(|field| field.as_bytes()).collect();
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    channel.send(&message(op::NEWS, &fields)).unwrap();
    let answer = channel.receive().unwrap();
    assert_eq!(answer[0], 0);
    let (words, news) = answer[2..].split_at(usize::from(answer[1]));
    (String::from_utf8(words.into()).unwrap(), String::from_utf8(news.into()).unwrap())
}

fn login(server: &Server, nick: &str, version: &str) -> Reply {
    ask(server, op::LOGIN, &[nick, PASSWORD, version, "linux"])
}

fn player(server: &Server, nick: &str, version: &str) -> Chat {
    let reply = login(server, nick, version);
    assert_eq!(reply.status, 0, "{nick}: {}", reply.text(0));
    let mut chat = Chat::connect(&server.endpoints, TITLE, KEY).unwrap();
    chat.sign_in(&reply.text(1), &reply.fields[2]).unwrap();
    chat
}

/// What a guest's NICK gets; `version` is empty for a game that does not say it.
fn guest(server: &Server, nick: &str, version: &str) -> String {
    let mut chat = Chat::connect(&server.endpoints, TITLE, KEY).unwrap();
    if !version.is_empty() {
        chat.send(&format!("VERSION {version}")).unwrap();
    }
    chat.send(&format!("NICK {nick}")).unwrap();
    let line = chat.line().unwrap();
    assert!(!line.contains(" 465 ") || chat.line().is_err(), "a refused guest's connection ends");
    line
}

#[test]
fn an_older_game_is_warned_and_then_refused() {
    let mut server =
        Server::prepare(&format!("[title:{TITLE}]\nnewest_only=1\nguests=Guest\nlatest_file=latest.json\n"));
    out(&server, &[("0.5.1", 600), ("0.5.0", 90_000)]);
    server.run();
    for nick in ["Alpha", "Bravo", "Cara"] {
        assert_eq!(ask(&server, op::CREATE, &[nick, PASSWORD, "0.5.0", "linux"]).status, 0);
    }

    // Ten minutes after the release.
    let words = news(&server, &["0.5.0+1a2b3c4d", "linux"]).0;
    let left = words.strip_prefix("newest=0.5.1 update=").unwrap_or_else(|| panic!("{words}"));
    assert!((2990..=3000).contains(&left.parse::<i32>().unwrap()), "{words}");
    let old = news(&server, &["0.5.0"]);
    assert!(old.0.is_empty() && old.1.starts_with("Version 0.5.1 is out. Update within 50 minutes"));
    let current = news(&server, &["0.5.1", "linux"]);
    assert!(current.0.is_empty() && !current.1.contains("is out"));
    let mut alpha = player(&server, "Alpha", "0.5.0");
    let mut bravo = player(&server, "Bravo", "0.5.0");
    let room = format!("{LOBBY}!Ml0xAAAAAAAAM");
    for player in [&mut alpha, &mut bravo] {
        player.send(&format!("JOIN {room} ")).unwrap();
        player.until(" 366 ").unwrap();
    }
    let socket = server.endpoints.udp(server.endpoints.master).unwrap();
    let values = [("gamename", TITLE), ("hostname", "Alpha"), ("maxplayers", "2"), ("statechanged", "3")];
    host(&socket, KEY, [1, 2, 3, 4], &values).unwrap();
    let listed = || games(&server.endpoints, TITLE, KEY, &["hostname"]).unwrap().0.len();
    assert_eq!(listed(), 1);
    for (nick, version) in [("Guest1", "0.5.0"), ("Guest2", "0.5.1")] {
        assert!(guest(&server, nick, version).contains(" 001 "));
    }

    // The time is up.
    out(&server, &[("0.5.1", 3601), ("0.5.0", 90_000)]);
    assert_eq!(news(&server, &["0.5.0", "linux"]).0, "newest=0.5.1 update=0");
    let mut key = [TITLE, "Alpha", PASSWORD, "0.5.0", "linux", "PC"].map(str::as_bytes);
    let refused = [
        login(&server, "Alpha", "0.5.0"),
        ask(&server, op::CREATE, &["Delta", PASSWORD, "0.5.0", "linux"]),
        Channel::connect(&server.endpoints, None).unwrap().request(op::KEY, &key).unwrap(),
    ];
    for reply in refused {
        assert_eq!((reply.status, reply.text(0), reply.text(1)), (UPDATE, "0.5.1".into(), "0.5.1".into()));
    }
    assert_eq!(ask(&server, op::LOGIN, &["Alpha", PASSWORD]).status, Status::Disabled as u8, "from before the check");
    key[3] = b"0.5.1";
    assert_eq!(Channel::connect(&server.endpoints, None).unwrap().request(op::KEY, &key).unwrap().status, 0);
    for (nick, version) in [("Guest3", "0.5.0"), ("Guest4", ""), ("Guest5", "nonsense")] {
        assert_eq!(guest(&server, nick, version), ":s 465 * 0.5.1 0.5.1 :Update required");
    }
    assert!(guest(&server, "Guest6", "0.5.1").contains(" 001 "));
    // Who sits in a room stays there and may start; nobody new finds it, and they come into no other.
    assert_eq!(listed(), 0);
    alpha.send(&format!("PRIVMSG {room} :shall we")).unwrap();
    assert!(bravo.until("PRIVMSG").unwrap().last().unwrap().ends_with(":shall we"));
    bravo.send(&format!("JOIN {LOBBY}!MlOtherM ")).unwrap();
    bravo.until(":s 465 Bravo 0.5.1 0.5.1 :Update required").unwrap();
    bravo.send(&format!("PRIVMSG {room} :yes")).unwrap();
    alpha.until(":yes").unwrap();
    let mut cara = player(&server, "Cara", "0.5.1");
    cara.send(&format!("JOIN {LOBBY}!MlOtherM ")).unwrap();
    cara.until(" 366 ").unwrap();

    // The switch of an administrator, over a restart.
    assert!(server.command(&["admin", "server.ini", "grant", "Cara"]).status.success());
    let mut panel = Browser::sign_in(&server, "Cara", PASSWORD);
    let page = panel.get(&server, "/admin");
    assert!(page.contains("Game versions") && page.contains("Let older versions play") && page.contains("since "));
    let page = panel.post(&server, "/admin/versions", &[("title", TITLE), ("what", "older")]);
    assert!(page.contains("switched off") && page.contains("older versions may play"), "{page}");
    assert_eq!(login(&server, "Alpha", "0.5.0").status, 0);
    assert_eq!(news(&server, &["0.5.0", "linux"]).0, "newest=0.5.1");
    assert!(server.stop());
    server.run();
    assert_eq!(login(&server, "Alpha", "0.5.0").status, 0);
    let mut panel = Browser::sign_in(&server, "Cara", PASSWORD);
    panel.get(&server, "/admin");
    assert!(panel.post(&server, "/admin/versions", &[("title", "x"), ("what", "newest")]).contains(" 400 "));
    panel.get(&server, "/admin");
    panel.post(&server, "/admin/versions", &[("title", TITLE), ("what", "newest")]);
    assert_eq!(login(&server, "Alpha", "0.5.0").status, UPDATE);

    // The release was taken back.
    out(&server, &[("0.5.0", 90_000)]);
    assert_eq!(login(&server, "Alpha", "0.5.0").status, 0);
    assert_eq!(login(&server, "Alpha", "0.4.9").status, UPDATE);
    let log = server.log();
    for part in ["older ones refused from", "older ones allowed by an admin", "older versions may play: testgame"] {
        assert!(log.contains(part), "{part}: {log}");
    }
}

/// A release list on a web server of its own.
#[derive(Default)]
struct List {
    body: String,
    status: u16,
    /// The answers, by status.
    given: Vec<u16>,
}

fn serve(list: &Arc<Mutex<List>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/releases", listener.local_addr().unwrap());
    let list = list.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut head = Vec::new();
            for line in BufReader::new(stream.try_clone().unwrap()).lines() {
                match line.unwrap().to_ascii_lowercase() {
                    line if line.is_empty() => break,
                    line => head.push(line),
                }
            }
            let mut list = list.lock().unwrap();
            let etag =
                format!("\"{}\"", list.body.bytes().fold(7_u32, |sum, byte| sum * 31 % 65_521 + u32::from(byte)));
            let same = list.status == 200 && head.contains(&format!("if-none-match: {etag}"));
            let status = if same { 304 } else { list.status };
            list.given.push(status);
            let body = if same { "" } else { &list.body };
            let size = body.len();
            write!(
                stream,
                "HTTP/1.1 {status} X\r\nETag: {etag}\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n{body}"
            )
            .unwrap();
        }
    });
    url
}

#[test]
fn the_updater_finds_the_releases_that_count() {
    let folder = tempfile::tempdir().unwrap();
    let list = Arc::new(Mutex::new(List { status: 200, ..List::default() }));
    let games = serve(&list);
    let own = serve(&Arc::new(Mutex::new(List { status: 200, body: "[]".into(), given: Vec::new() })));
    let ini = format!(
        "[games]\nfswps2pal=WSFSW1\n[title:fswps2pal]\nreleases={games}\n[title:fswth]\nkey=WSFTH1\n\
         accounts=fswps2pal\nreleases={games}\nlatest_file=second.json\n[update]\nfeed={own}\nlatest_file=latest.json\n\
         state_dir=state\nstatus_file=status.json\nrestart_file=restart.json\nprefix=none\nself_update=0\n"
    );
    std::fs::write(folder.path().join("server.ini"), ini).unwrap();
    let entry = |version: &str, file: &str, draft: bool, prerelease: bool| {
        json!({ "tag_name": format!("v{version}"), "draft": draft, "prerelease": prerelease,
                "assets": [{ "name": file, "state": "uploaded", "browser_download_url": "http://127.0.0.1:1/x" }] })
    };
    const MANIFEST: &str = "FSWLauncher-update.json";
    // One pass with this list; what it says, and what the server finds: the newest and the times.
    let pass = |status: u16, body: String| {
        {
            let mut list = list.lock().unwrap();
            (list.status, list.body) = (status, body);
        }
        let said = text(&run(folder.path(), &["update", "server.ini"], ""));
        let read = |name: &str| -> Value {
            serde_json::from_str(&std::fs::read_to_string(folder.path().join(name)).unwrap()).unwrap()
        };
        let (found, second) = (read("latest.json"), read("second.json"));
        assert_eq!(found["releases"], second["releases"], "both games are in one list");
        let since = |version: &str| {
            let of = found["releases"].as_array().unwrap().iter().find(|release| release["version"] == version);
            of.map(|release| release["since"].as_i64().unwrap())
        };
        (said, found["latest"].as_str().map(str::to_owned), since("0.5.0"), since("0.5.1"))
    };
    let first = json!([
        entry("0.5.0", MANIFEST, false, false),
        entry("0.5.1", "FSWLauncher.zip", false, false),
        entry("0.5.2", MANIFEST, true, false),
        entry("0.5.3", MANIFEST, false, true)
    ])
    .to_string();
    let (said, latest, since, _) = pass(200, first.clone());
    assert!(said.contains("fswth: release 0.5.0 is out"), "{said}");
    assert_eq!(latest.as_deref(), Some("0.5.0"));
    let since = since.unwrap();
    assert!((unix() - 60..=unix()).contains(&since));
    // Seen an hour ago, in the updater's memory.
    let memory = folder.path().join("state/titles.json");
    let older = std::fs::read_to_string(&memory).unwrap().replace(&since.to_string(), &(since - 3600).to_string());
    std::fs::write(&memory, older).unwrap();
    let (_, _, again, _) = pass(200, first.clone());
    assert_eq!(again, Some(since - 3600));
    assert_eq!(list.lock().unwrap().given, [200, 304], "read once for two games, and once more only when it changed");
    let both = json!([entry("0.5.1", MANIFEST, false, false), entry("0.5.0", MANIFEST, false, false)]).to_string();
    let (_, latest, again, new) = pass(200, both.clone());
    assert_eq!((latest.as_deref(), again), (Some("0.5.1"), Some(since - 3600)));
    assert!(new.unwrap() >= since);
    // Out of reach, or an answer that is no list: what was known stays.
    for (status, body) in [(500, "[]"), (404, "{}"), (200, "<html>"), (200, r#"{"message": "x"}"#), (200, "[7]")] {
        let (said, latest, _, still) = pass(status, body.into());
        assert!(said.contains("release list of fswps2pal unavailable"), "{said}");
        assert_eq!((latest.as_deref(), still), (Some("0.5.1"), new), "{status} {body}");
    }
    // Taken back, and later out again: that is a new time.
    let (said, latest, _, gone) = pass(200, first);
    assert!(said.contains("release 0.5.1 is gone"), "{said}");
    assert_eq!((latest.as_deref(), gone), (Some("0.5.0"), None));
    assert_eq!(pass(200, "[]".into()).1, None);
    assert_eq!(pass(200, both).1.as_deref(), Some("0.5.1"));
    let said = text(&run(folder.path(), &["update", "server.ini", "--check-only"], ""));
    assert!(said.contains("fswps2pal: newest release 0.5.1"), "{said}");
}
