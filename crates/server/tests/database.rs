// SPDX-License-Identifier: MIT
//! The database through moves, crashes and full disks.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Server, TITLE, run, text};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use warriorspy_client::Channel;
use warriorspy_proto::channel::{Status, op};

/// Accounts as the first releases of the first server wrote them (schema 1: no ids that matter, scrypt 2^14).
fn first_schema(path: &std::path::Path) {
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute_batch(
        "CREATE TABLE accounts (id INTEGER PRIMARY KEY, game BLOB, nick TEXT COLLATE NOCASE,
         salt BLOB, verifier BLOB, UNIQUE(game,nick));",
    )
    .unwrap();
    for n in 0..50 {
        db.execute(
            "INSERT INTO accounts(game,nick,salt,verifier) VALUES(?,?,?,?)",
            rusqlite::params![TITLE.as_bytes(), format!("Player{n}"), [n as u8; 16], [n as u8; 64]],
        )
        .unwrap();
    }
}

#[test]
fn a_dry_run_changes_nothing_and_the_move_can_be_undone() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("old.sqlite3");
    first_schema(&path);
    let before = std::fs::read(&path).unwrap();
    let dry = run(folder.path(), &["db", "migrate", "old.sqlite3", "--dry-run"], "");
    assert!(dry.status.success(), "{}", text(&dry));
    assert_eq!(std::fs::read(&path).unwrap(), before, "not one byte changed");
    assert_eq!(std::fs::read_dir(folder.path()).unwrap().count(), 1, "the trial copy is gone");
    let moved = run(folder.path(), &["db", "migrate", "old.sqlite3"], "");
    assert!(moved.status.success() && text(&moved).contains("accounts: 50 rows"), "{}", text(&moved));
    let back = run(folder.path(), &["db", "downgrade", "old.sqlite3"], "");
    assert!(back.status.success(), "{}", text(&back));
    let db = rusqlite::Connection::open(&path).unwrap();
    let count = |sql: &str| db.query_row(sql, [], |row| row.get::<_, i64>(0)).unwrap();
    assert_eq!(count("SELECT COUNT(*) FROM sqlite_master WHERE name GLOB 'title_*'"), 0);
    assert_eq!(count("SELECT COUNT(*) FROM accounts WHERE nick LIKE 'Player%' AND length(verifier)=64"), 50);
    assert_eq!(count("PRAGMA user_version"), 5);
}

#[test]
fn a_damaged_or_newer_database_is_left_alone() {
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("old.sqlite3");
    first_schema(&path);
    rusqlite::Connection::open(&path).unwrap().pragma_update(None, "user_version", 6).unwrap();
    let before = std::fs::read(&path).unwrap();
    let newer = run(folder.path(), &["db", "migrate", "old.sqlite3"], "");
    assert!(!newer.status.success());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    let mut damaged = before;
    let half = damaged.len() / 2;
    damaged[half..].fill(0x5a);
    std::fs::write(&path, &damaged).unwrap();
    let result = run(folder.path(), &["db", "migrate", "old.sqlite3"], "");
    assert!(!result.status.success(), "{}", text(&result));
    assert_eq!(std::fs::read(&path).unwrap(), damaged);
}

/// A power cut in the middle of a change leaves a journal beside the database. The commands that only read it, and with
/// them the updater's backup, have to get along with that: the server may not run just because of it.
#[test]
fn a_database_that_was_cut_off_can_be_read_and_moved() {
    let folder = tempfile::tempdir().unwrap();
    let live = folder.path().join("live.sqlite3");
    first_schema(&live);
    let mut db = rusqlite::Connection::open(&live).unwrap();
    // A small cache, so that the change reaches the file before its end.
    db.pragma_update(None, "cache_size", 1).unwrap();
    let change = db.transaction().unwrap();
    change.execute("UPDATE accounts SET verifier=zeroblob(3000)", []).unwrap();
    for name in ["checked", "copied", "moved"] {
        for end in ["", "-journal"] {
            let from = folder.path().join(format!("live.sqlite3{end}"));
            std::fs::copy(from, folder.path().join(format!("{name}.sqlite3{end}"))).unwrap();
        }
    }
    drop(change);
    for command in [
        &["db", "backup", "copied.sqlite3", "copy.sqlite3"][..],
        &["db", "migrate", "moved.sqlite3", "--dry-run"],
        &["db", "check", "checked.sqlite3"],
    ] {
        let done = run(folder.path(), command, "");
        assert!(done.status.success(), "{command:?}: {}", text(&done));
    }
    let copy = rusqlite::Connection::open(folder.path().join("copy.sqlite3")).unwrap();
    let whole = "SELECT COUNT(*) FROM accounts WHERE length(verifier)=64";
    assert_eq!(copy.query_row(whole, [], |row| row.get::<_, i64>(0)).unwrap(), 50);
}

/// Everything the server said yes to must be there after it was killed in the middle of its work.
#[test]
fn nothing_that_was_confirmed_is_lost_when_the_server_is_killed() {
    let mut server = Server::prepare(
        "accounts_per_hour=1000000\naccounts_per_day=1000000\nhandshakes_per_ip=1000000\naccount_failures=1000000\ncloud_ops=1000000\n",
    );
    let confirmed = Arc::new(Mutex::new(Vec::<(String, usize)>::new()));
    let next = Arc::new(AtomicUsize::new(0));
    for round in 0..12 {
        server.run();
        let stop = Arc::new(AtomicBool::new(false));
        let workers: Vec<_> = (0..4)
            .map(|_| {
                let (stop, confirmed, next) = (stop.clone(), confirmed.clone(), next.clone());
                let at = server.endpoints;
                std::thread::spawn(move || {
                    while !stop.load(Ordering::Relaxed) {
                        let nick = format!("Crash{}", next.fetch_add(1, Ordering::Relaxed));
                        let Ok(mut channel) = Channel::connect(&at, None) else { continue };
                        let login: [&[u8]; 3] = [TITLE.as_bytes(), nick.as_bytes(), b"SECRET12"];
                        if channel.request(op::CREATE, &login).is_ok_and(|reply| reply.status == Status::Ok as u8) {
                            confirmed.lock().unwrap().push((nick, round));
                        }
                    }
                })
            })
            .collect();
        // However slow the machine is: some of each round are confirmed, and the work goes on when the end comes.
        let end = Instant::now() + Duration::from_secs(60);
        while confirmed.lock().unwrap().iter().filter(|(_, of)| *of == round).count() < 5 {
            assert!(Instant::now() < end, "round {round}: not five accounts in a minute\n{}", server.log());
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(37 * round as u64));
        server.kill();
        stop.store(true, Ordering::Relaxed);
        workers.into_iter().for_each(|worker| worker.join().unwrap());
    }
    server.run();
    let confirmed = confirmed.lock().unwrap();
    assert!(confirmed.len() > 50, "only {} accounts were made", confirmed.len());
    let check = server.command(&["db", "check", "server.ini"]);
    assert!(check.status.success(), "{}", text(&check));
    let db = rusqlite::Connection::open(server.path("accounts.sqlite3")).unwrap();
    for (nick, round) in confirmed.iter() {
        let found = db.query_row("SELECT COUNT(*) FROM accounts WHERE nick=?", [nick], |row| row.get::<_, i64>(0));
        assert_eq!(found.unwrap(), 1, "{nick} of round {round} was confirmed and is gone");
    }
    // One of the last accounts can sign in.
    drop(server.player(&confirmed.last().unwrap().0, "SECRET12"));
}

#[test]
fn a_backup_of_a_busy_server_is_whole() {
    let server = Server::start("accounts_per_hour=100000\naccounts_per_day=100000\nhandshakes_per_ip=100000\n");
    let stop = Arc::new(AtomicBool::new(false));
    let worker = {
        let (stop, at) = (stop.clone(), server.endpoints);
        std::thread::spawn(move || {
            for n in 0.. {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                let mut channel = Channel::connect(&at, None).unwrap();
                channel.request(op::CREATE, &[TITLE.as_bytes(), format!("Busy{n}").as_bytes(), b"SECRET12"]).unwrap();
            }
        })
    };
    for n in 0..5 {
        std::thread::sleep(Duration::from_millis(60));
        let name = format!("copy{n}.sqlite3");
        let copied = server.command(&["db", "backup", "server.ini", &name]);
        assert!(copied.status.success(), "{}", text(&copied));
        let check = server.command(&["db", "check", &name]);
        assert!(check.status.success(), "{}", text(&check));
    }
    stop.store(true, Ordering::Relaxed);
    worker.join().unwrap();
}

#[test]
fn the_check_complains_about_what_the_first_server_left() {
    let mut server = Server::start("accounts_per_hour=3\naccounts_per_day=10");
    server.stop();
    assert!(server.log().contains("configuration: [limits] accounts_per_day=10"), "{}", server.log());
    for command in [&["check", "server.ini"][..], &["db", "check", "server.ini"]] {
        let output = server.command(command);
        let said = text(&output);
        assert!(!output.status.success() && said.contains("PROBLEM [limits] accounts_per_hour=3"), "{said}");
    }
    assert!(server.command(&["db", "check", "accounts.sqlite3"]).status.success());
    let ini = std::fs::read_to_string(server.path("server.ini")).unwrap();
    std::fs::write(server.path("server.ini"), ini.replace("accounts_per_hour=3\naccounts_per_day=10", "")).unwrap();
    assert!(server.command(&["check", "server.ini"]).status.success());
    assert!(server.command(&["db", "check", "server.ini"]).status.success());
    std::fs::write(server.path("server.ini"), ini.replace("[limits]", "[where]\nchat=nowhere\n[limits]")).unwrap();
    let said = text(&server.command(&["check", "server.ini"]));
    assert!(said.contains("[where] chat=nowhere: expected HOST:PORT"), "{said}");
}
