// SPDX-License-Identifier: MIT
//! Players who do what no client of ours does: they must not get more of the server than their share.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Client, Pack, Server, noise};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use warriorspy_proto::content::{self, PART, PIECE, Refusal, Ticket, kind};

/// Kilobytes of memory that the server uses.
fn memory(server: &Server) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{}/status", server.pid())).unwrap();
    let line = status.lines().find(|line| line.starts_with("VmRSS")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

/// Seconds of processor time that the server used.
fn worked(server: &Server) -> f64 {
    let stat = std::fs::read_to_string(format!("/proc/{}/stat", server.pid())).unwrap();
    let words: Vec<&str> = stat.rsplit(')').next().unwrap().split_whitespace().collect();
    (words[11].parse::<f64>().unwrap() + words[12].parse::<f64>().unwrap()) / 100.0
}

fn ping(client: &mut Client) -> Duration {
    let start = Instant::now();
    client.send(kind::PING, &[b"x"]);
    client.until(kind::PONG);
    start.elapsed()
}

/// A pack that says it has `pieces` pieces, which nobody has.
fn promise(seed: u64, pieces: usize) -> Pack {
    let mut pack = Pack::of(vec![noise(seed, 10)]);
    let file =
        |at: usize| content::File { name: at.to_string(), size: (4000.min(pieces - at) * PIECE) as u64, hash: [1; 32] };
    pack.known.files = (0..pieces).step_by(4000).map(file).collect();
    pack.known.pieces = (0..pieces as u64).map(|n| content::hash(&noise(seed << 32 | n, 16))).collect();
    pack.text = pack.known.encode();
    pack.id = content::hash(&pack.text);
    pack
}

/// Sends what `more` sends for some seconds; the share of a processor core that this kept busy.
fn busy(server: &Server, client: &mut Client, mut more: impl FnMut(&mut Client)) -> f64 {
    let (before, start) = (worked(server), Instant::now());
    while start.elapsed() < Duration::from_secs(3) {
        more(client);
    }
    (worked(server) - before) / start.elapsed().as_secs_f64()
}

#[test]
fn answers_that_nobody_reads_do_not_pile_up() {
    let server = Server::start("");
    let pack = Pack::of(vec![noise(1, 64 * PIECE)]);
    let mut client = server.player(1, 1);
    client.offer(1, &pack);
    client.need(2, &pack.id);
    client.ask(2, &(0..64).collect::<Vec<_>>());
    std::thread::sleep(Duration::from_millis(1500));
    let before = memory(&server);
    let start = Instant::now();
    let ping = content::message(kind::PING, &[&[0; 16]]);
    let mut sent = 0;
    while start.elapsed() < Duration::from_secs(4) && client.channel.send(&ping).is_ok() {
        sent += 1;
    }
    let after = memory(&server);
    assert!(after < before + 1000, "{before} -> {after} KB after {sent} pings");
}

#[test]
fn many_needs_leave_nothing_behind() {
    let server = Server::start("");
    let mut client = server.player(1, 1);
    let mut next = 0u64;
    let share = busy(&server, &mut client, |client| {
        for number in 1..=60u32 {
            next += 1;
            client.send(kind::NEED, &[&number.to_be_bytes(), &content::hash(&next.to_be_bytes())]);
        }
        ping(client);
        for number in 1..=60u32 {
            client.send(kind::DONE, &[&number.to_be_bytes()]);
        }
        ping(client);
    });
    assert!(share < 0.3, "{share:.2} of a core for {next} needs");
}

/// What one short message makes the server do does not grow with what the server has.
#[test]
fn short_messages_are_little_work() {
    let server = Server::start("");
    let mut client = server.player(1, 1);
    (1..=40).for_each(|n| client.announce(n, &promise(n.into(), 380)));
    ping(&mut client);
    let share = busy(&server, &mut client, |client| {
        ping(client);
    });
    assert!(share < 0.3, "{share:.2} of a core for pings");
    let share = busy(&server, &mut client, |client| {
        (0..100).for_each(|_| client.send(kind::WITHDRAW, &[&999u32.to_be_bytes(), &[0; 32]]));
        ping(client);
    });
    assert!(share < 0.3, "{share:.2} of a core for withdrawals of nothing");
}

#[test]
fn descriptions_count_as_what_they_are() {
    let server = Server::start("account_up=4000000");
    let (mut guest, _) = server.enter(&Ticket { offers: false, ..server.ticket(1, 1) });
    let before = memory(&server);
    // Who may offer nothing is told so at once, and what it sends all the same is not kept.
    let size = content::MAX_DESCRIPTION as u32;
    guest.send(kind::OFFER, &[&1u32.to_be_bytes(), &[1; 32], &size.to_be_bytes()]);
    assert_eq!(guest.refused(), (1, Refusal::NotAllowed as u8));
    let start = Instant::now();
    for part in vec![0; content::MAX_DESCRIPTION].chunks(PART) {
        guest.send(kind::TEXT, &[&1u32.to_be_bytes(), part]);
    }
    ping(&mut guest);
    assert!(start.elapsed() > Duration::from_millis(900), "at the speed of the account: {:?}", start.elapsed());
    assert!(memory(&server) < before + 3000, "{before} -> {} KB", memory(&server));
    // Longer than any pack within the limits can need.
    let mut host = server.player(2, 1);
    host.send(kind::OFFER, &[&1u32.to_be_bytes(), &[1; 32], &size.to_be_bytes()]);
    assert_eq!(host.refused(), (1, Refusal::TooLarge as u8));
    // Fetching one counts for the day, too.
    let server = Server::start("day_down=100000");
    let pack = promise(1, 1000);
    let mut host = server.player(1, 1);
    host.announce(1, &pack);
    let mut guest = server.player(2, 1);
    (1..=4).for_each(|number| _ = guest.need(number, &pack.id));
    guest.send(kind::NEED, &[&9u32.to_be_bytes(), &pack.id]);
    assert_eq!(guest.refused(), (9, Refusal::Limited as u8));
}

#[test]
fn promises_take_no_place() {
    let server = Server::start("disk_bytes=40000000\nroom_bytes=30000000");
    let old = Pack::of(vec![noise(900, 8 * PIECE)]);
    let mut first = server.player(1, 50);
    first.offer(1, &old);
    first.send(kind::WITHDRAW, &[&1u32.to_be_bytes(), &old.id]);
    ping(&mut first);
    for room in 1..=8 {
        let mut host = server.player(2, room);
        host.announce(1, &promise(room.into(), 110));
        assert_eq!(host.until(kind::WANT).len() % 4, 0);
    }
    let mut honest = server.player(3, 99);
    assert_eq!(honest.offer(1, &Pack::of(vec![noise(5, 20 * PIECE)])).len(), 20);
    assert!(honest.offer(2, &old).is_empty(), "and nothing was cleaned away for them");
}

#[test]
fn an_account_has_a_share_of_all_rooms() {
    let server = Server::start("account_bytes=20000000");
    let of = |seed| promise(seed, 30);
    let mut stays = server.player(1, 1);
    stays.announce(1, &of(1));
    stays.until(kind::WANT);
    let mut second = server.player(1, 2);
    second.announce(1, &of(2));
    second.until(kind::WANT);
    let mut third = server.player(1, 3);
    third.announce(1, &of(3));
    assert_eq!(third.refused(), (1, Refusal::Full as u8));
    // A room that everybody has left makes room.
    drop(second);
    std::thread::sleep(Duration::from_millis(300));
    third.announce(2, &of(3));
    third.until(kind::WANT);
    ping(&mut stays);
    server.player(2, 2).announce(1, &of(9)); // others are not touched
    let rooms = std::fs::read_dir(server.path("data/rooms")).unwrap().count();
    assert!((2..=3).contains(&rooms), "{rooms}");
}

#[test]
fn tiny_files_count_as_blocks_of_the_disk() {
    let server = Server::start("disk_bytes=4000000");
    let tiny = |seed: u64| Pack::of((0..100).map(|n| noise(seed + n, 3)).collect());
    let mut host = server.player(1, 1);
    assert_eq!(host.offer(1, &tiny(1)).len(), 100);
    host.announce(2, &tiny(1001));
    assert_eq!(host.refused(), (2, Refusal::Full as u8));
    // So they do for the day.
    let server = Server::start("day_up=1000000");
    let mut host = server.player(1, 1);
    host.announce(1, &tiny(1));
    let sent = loop {
        let message = host.next();
        match message[0] {
            kind::WANT => {
                for at in message[5..].chunks(4).map(|at| u32::from_be_bytes(at.try_into().unwrap())) {
                    host.send_piece(1, at, tiny(1).piece(at as usize));
                }
            }
            kind::REFUSED => break message[5],
            _ => {}
        }
    };
    assert_eq!(sent, Refusal::Limited as u8);
}

#[test]
fn a_number_is_used_once() {
    let server = Server::start("");
    let mut host = server.player(1, 1);
    host.announce(1, &promise(1, 20));
    host.until(kind::WANT);
    host.send(kind::OFFER, &[&1u32.to_be_bytes(), &[1; 32], &1u32.to_be_bytes()]);
    assert_eq!(host.refused(), (0, Refusal::BadRequest as u8));
}

#[test]
fn blocking_an_account_takes_its_packs() {
    let server = Server::start("");
    let pack = Pack::of(vec![noise(1, 1000)]);
    let mut host = server.player(3, 1);
    host.offer(1, &pack);
    let mut guest = server.player(4, 1);
    guest.need(1, &pack.id);
    assert!(server.command(&["admin", "content.ini", "block", "3"]).status.success());
    assert_eq!(guest.refused(), (1, Refusal::Gone as u8));
    assert_eq!(host.refused(), (1, Refusal::Blocked as u8));
}

/// Asked for pieces, a player of another room sends nothing but pings.
#[test]
fn a_silent_player_does_not_hold_up_another_room() {
    let server = Server::start("");
    let pack = Pack::of(vec![noise(1, 3 * PIECE)]);
    let mut silent = server.player(1, 1);
    silent.announce(1, &pack);
    silent.until(kind::WANT);
    let over = AtomicBool::new(false);
    std::thread::scope(|threads| {
        threads.spawn(|| {
            while !over.load(Ordering::Relaxed) {
                ping(&mut silent);
                std::thread::sleep(Duration::from_millis(200));
            }
        });
        let mut honest = server.player(2, 2);
        honest.announce(1, &pack);
        let start = Instant::now();
        let mut wanted = false;
        while !wanted && start.elapsed() < Duration::from_secs(50) {
            honest.send(kind::PING, &[b"x"]);
            wanted = honest.next()[0] == kind::WANT;
            std::thread::sleep(Duration::from_millis(100));
        }
        over.store(true, Ordering::Relaxed);
        assert!(wanted, "nobody asked the honest one in {:?}", start.elapsed());
    });
}
