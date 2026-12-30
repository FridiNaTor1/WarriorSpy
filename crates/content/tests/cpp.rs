// SPDX-License-Identifier: MIT
//! The C++ client of `clients/cpp` against the real server. Skipped where there is no compiler or no OpenSSL.
#![allow(clippy::unwrap_used)]

mod common;

use common::{MAIN, Server};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use warriorspy::core::random::hex;
use warriorspy_proto::content::{Ticket, TicketKey};

fn tool() -> Option<&'static Path> {
    static TOOL: OnceLock<Option<PathBuf>> = OnceLock::new();
    TOOL.get_or_init(|| {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../clients/cpp");
        let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("content_tool");
        let files = ["content.cpp", "pack.cpp", "channel.cpp", "tests/content_tool.cpp"].map(|file| source.join(file));
        let has_ssl = Command::new("c++")
            .args(["-std=c++20", "-E", "-include", "openssl/evp.h", "-x", "c++", "/dev/null"])
            .output()
            .is_ok_and(|done| done.status.success());
        if !has_ssl {
            println!("skipped: no C++ compiler with OpenSSL");
            return None;
        }
        let mut command = Command::new("c++");
        command.args(["-std=c++20", "-O1", "-g", "-Wall", "-Wextra", "-Werror", "-fsanitize=address,undefined"]);
        command.args(files).args(["-pthread", "-lcrypto", "-o"]).arg(&out);
        assert!(command.status().unwrap().success(), "the client compiles");
        Some(out)
    })
    .as_deref()
}

struct Player {
    child: Child,
    lines: Receiver<String>,
}

impl Player {
    fn start(arguments: &[&str]) -> Self {
        let mut command = Command::new(tool().unwrap());
        let mut child = command.args(arguments).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let (send, lines) = channel();
        let output = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || output.lines().map_while(Result::ok).try_for_each(|line| send.send(line)));
        Self { child, lines }
    }

    /// The next line that `fits`.
    fn line(&self, fits: impl Fn(&str) -> bool) -> String {
        let until = Instant::now() + Duration::from_secs(40);
        let mut seen = Vec::new();
        loop {
            match self.lines.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(line) if fits(&line) => return line,
                Ok(line) => seen.push(line),
                Err(_) => panic!("never said; but: {seen:#?}"),
            }
        }
    }

    fn say(&mut self, line: &str) {
        writeln!(self.child.stdin.as_mut().unwrap(), "{line}").unwrap();
    }

    fn kill(mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    fn good(mut self) -> bool {
        drop(self.child.stdin.take());
        self.child.wait().unwrap().success()
    }
}

fn ticket(server: &Server, name: &str, ticket: &Ticket) -> String {
    let path = server.path(name);
    let sealed = hex(&TicketKey::new(&MAIN).sign(ticket));
    std::fs::write(&path, format!("127.0.0.1 {} {} {sealed} 900\n", server.port, hex(&server.key))).unwrap();
    path.to_str().unwrap().into()
}

fn noise(size: usize, mut seed: u32) -> Vec<u8> {
    let mut next = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 24) as u8
    };
    (0..size).map(|_| next()).collect()
}

/// A folder with a pack of `size` bytes and some.
fn files(server: &Server, size: usize) -> String {
    let folder = server.path("host");
    std::fs::create_dir_all(folder.join("textures")).unwrap();
    std::fs::write(folder.join("map.json"), "{}").unwrap();
    std::fs::write(folder.join("empty.json"), "").unwrap();
    std::fs::write(folder.join("textures/big.png"), noise(size, 5)).unwrap();
    folder.to_str().unwrap().into()
}

const NAMES: [&str; 3] = ["map.json", "textures/big.png", "empty.json"];

fn same(server: &Server, folder: &str) {
    for name in NAMES {
        let read = |folder: &str| std::fs::read(server.path(folder).join(name)).unwrap();
        assert!(read("host") == read(folder), "{name}");
    }
}

fn offer(server: &Server, folder: &str, more: &[&str]) -> (Player, String) {
    let ticket = ticket(server, "host.ticket", &server.ticket(1, 1));
    let host = Player::start(&[&["offer", &ticket, folder][..], &NAMES, more].concat());
    let id = host.line(|line| line.starts_with("id "))[3..].to_owned();
    (host, id)
}

fn into(server: &Server, name: &str) -> String {
    server.path(name).to_str().unwrap().into()
}

#[test]
fn a_pack_goes_from_player_to_player() {
    if tool().is_none() {
        return;
    }
    let server = Server::start("");
    let (mut host, id) = offer(&server, &files(&server, 9_000_000), &[]);
    let guests: Vec<Player> = (2..5)
        .map(|n| {
            let ticket = ticket(&server, &format!("{n}.ticket"), &server.ticket(n, 1));
            Player::start(&["need", &ticket, &id, &into(&server, &format!("guest{n}")), "--seconds", "40"])
        })
        .collect();
    host.line(|line| line.starts_with("done 9000002/9000002"));
    for guest in guests {
        guest.line(|line| line.starts_with("done 9000002/9000002"));
        assert!(guest.good());
    }
    (2..5).for_each(|n| same(&server, &format!("guest{n}")));

    // Another room gets nothing, and after the host took it back this one does not either.
    let other = ticket(&server, "other.ticket", &server.ticket(9, 2));
    let other = Player::start(&["need", &other, &id, &into(&server, "other"), "--seconds", "2"]);
    other.line(|line| line.starts_with("waiting 0/0"));
    assert!(!other.good());
    host.say("withdraw");
    std::thread::sleep(Duration::from_millis(500));
    let late = ticket(&server, "late.ticket", &server.ticket(10, 1));
    let late = Player::start(&["need", &late, &id, &into(&server, "late"), "--seconds", "2"]);
    late.line(|line| line.starts_with("waiting 0/0"));
    assert!(!late.good());
    assert!(host.good());
}

#[test]
fn a_restart_and_a_new_start_go_on_where_they_were() {
    if tool().is_none() {
        return;
    }
    let mut server = Server::start("");
    let (host, id) = offer(&server, &files(&server, 12_000_000), &["--greedy", "--up", "3000000"]);
    let ticket = ticket(&server, "guest.ticket", &server.ticket(2, 1));
    let folder = into(&server, "guest");
    let need = ["need", &ticket, &id, &folder, "--seconds", "40"];
    let guest = Player::start(&need);
    guest.line(|line| line.starts_with("running"));
    // The server dies without a word, then the guest's game does.
    server.kill();
    std::thread::sleep(Duration::from_millis(300));
    server.run();
    guest.line(|line| line.starts_with("running") && line.ends_with("B/s "));
    guest.kill();
    let part = std::fs::metadata(server.path("guest/textures/big.png.part")).unwrap().len();
    assert!(part > 0);
    let guest = Player::start(&need);
    guest.line(|line| line.starts_with("done 12000002/12000002"));
    assert!(guest.good());
    assert!(host.good());
    same(&server, "guest");
    let log = server.log();
    let accounts = log.lines().filter(|line| line.contains("pieces are new")).count();
    assert!(accounts >= 2, "the host came back by itself: {log}");
}

#[test]
fn the_direct_way_and_the_server_share_the_work() {
    if tool().is_none() {
        return;
    }
    let server = Server::start("account_down=8000000");
    let folder = files(&server, 20_000_000);
    let ticket = |name, account| ticket(&server, name, &server.ticket(account, 1));
    let name = "textures/big.png";
    let host = Player::start(&["offer", &ticket("host.ticket", 1), &folder, name, "--greedy"]);
    let id = host.line(|line| line.starts_with("id "))[3..].to_owned();
    host.line(|line| line.starts_with("done"));
    let need =
        ["need", &ticket("guest.ticket", 2), &id, &into(&server, "guest"), "--greedy", "--direct", &folder, name];
    let guest = Player::start(&need);
    guest.line(|line| line.starts_with("done 20000000/20000000"));
    let line = guest.line(|line| line.starts_with("direct "));
    let direct: usize = line[7..].parse().unwrap();
    let all = 20_000_000_usize.div_ceil(256 * 1024);
    assert!((3..all - 3).contains(&direct), "{direct} of {all}");
    assert!(guest.good() && host.good());
    assert!(
        std::fs::read(server.path("host").join(name)).unwrap()
            == std::fs::read(server.path("guest").join(name)).unwrap()
    );
}

#[test]
fn a_server_with_another_key_gets_nothing() {
    if tool().is_none() {
        return;
    }
    let server = Server::start("");
    let path = ticket(&server, "guest.ticket", &server.ticket(2, 1));
    let wrong = std::fs::read_to_string(&path).unwrap().replacen(&hex(&server.key), &hex(&[9; 32]), 1);
    std::fs::write(&path, wrong).unwrap();
    let guest = Player::start(&["need", &path, &hex(&[1; 32]), &into(&server, "guest"), "--seconds", "2"]);
    guest.line(|line| line.contains("no connection to the content server"));
    assert!(!guest.good());
}

#[test]
fn what_needs_no_server() {
    if tool().is_none() {
        return;
    }
    let folder = tempfile::tempdir().unwrap();
    let player = Player::start(&["self", folder.path().to_str().unwrap()]);
    player.line(|line| line == "all right");
    assert!(player.good());
}
