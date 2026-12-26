// SPDX-License-Identifier: MIT
//! A restart ends the games that run over the relay, so it waits for them. Tried with the real program and a real
//! relay session; a script stands for systemctl.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Browser, PROGRAM, Server, TITLE};
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};
use warriorspy_client::{Relay, relay};

fn wait_until(what: &str, seconds: u64, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + Duration::from_secs(seconds);
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Both players ask for the relay; `None` when the server does not give them one.
fn game(server: &Server, cookie: [u8; 4], patience: Duration) -> Option<[Relay; 2]> {
    let ask = |side: u8| {
        let socket = server.endpoints.udp(server.endpoints.natneg).unwrap();
        relay(&socket, TITLE, cookie, side, &[side + 1; 32], patience).ok()
    };
    std::thread::scope(|threads| {
        let guest = threads.spawn(|| ask(0));
        let host = ask(1);
        Some([guest.join().unwrap()?, host?])
    })
}

#[test]
fn a_restart_waits_until_an_admin_says_now() {
    let mut server = Server::prepare("");
    let ini = std::fs::read_to_string(server.path("server.ini")).unwrap();
    let more = "[update]\nstate_dir=state\nrestart_minutes=0\ngrace_minutes=0\nrelay_new_hours=0\n";
    std::fs::write(server.path("server.ini"), ini.replace("[update]\n", more)).unwrap();
    server.run();
    assert_eq!(server.register("Alpha", "Secret12").status, 0);
    assert!(server.command(&["admin", "server.ini", "grant", "Alpha"]).status.success());
    let mut admin = Browser::sign_in(&server, "Alpha", "Secret12");
    assert!(!admin.get(&server, "/admin").contains("Restart ahead"));
    assert!(admin.post(&server, "/admin/restart", &[]).contains("No restart is ahead"));

    assert!(game(&server, *b"runs", Duration::from_secs(10)).is_some());
    let status = || std::fs::read_to_string(server.path("status.json")).unwrap_or_default().replace(' ', "");
    wait_until("the status file knows of the game", 40, || status().contains("\"relays\":1"));

    let script = server.path("systemctl");
    std::fs::write(&script, "#!/bin/sh\necho \"$@\" > restarted\n").unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut update = Command::new(PROGRAM)
        .args(["update", "server.ini", "--restart"])
        .current_dir(&server.folder)
        .env("SYSTEMCTL", &script)
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    wait_until("the restart is ahead", 10, || server.path("restart.json").exists());
    assert!(game(&server, *b"late", Duration::from_secs(2)).is_none(), "no new game over the relay");
    assert!(admin.get(&server, "/admin").contains("A planned restart is ahead"));
    assert!(update.try_wait().unwrap().is_none() && !server.path("restarted").exists(), "it waits");

    let page = admin.post(&server, "/admin/restart", &[]);
    assert!(page.contains("The server restarts within a minute"), "{page}");
    assert!(update.wait().unwrap().success());
    assert_eq!(std::fs::read_to_string(server.path("restarted")).unwrap().trim(), "restart warriorspy.service");
    assert!(!server.path("restart.json").exists() && !server.path("restart.json.now").exists());
    assert!(game(&server, *b"next", Duration::from_secs(10)).is_some(), "new games again");
}
