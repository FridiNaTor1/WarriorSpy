// SPDX-License-Identifier: MIT
//! What the content server refuses: too much of everything, nonsense, and what an administrator blocked.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Client, Pack, Server, noise, now};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
use warriorspy::core::random::hex;
use warriorspy_proto::content::{self, MAX_ASKED, PART, PIECE, Refusal, Ticket, kind};

fn small(seed: u64) -> Pack {
    Pack::of(vec![noise(seed, 1000)])
}

fn eventually(mut what: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(8);
    while !what() {
        assert!(Instant::now() < until, "it did not happen");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn pieces_on_disk(server: &Server) -> usize {
    let folders = std::fs::read_dir(server.path("data/pieces")).unwrap();
    folders.map(|folder| std::fs::read_dir(folder.unwrap().path()).unwrap().count()).sum()
}

fn refuses(client: &mut Client, number: u32, pack: &Pack, why: Refusal) {
    client.announce(number, pack);
    assert_eq!(client.refused(), (number, why as u8));
}

#[test]
fn sizes_and_numbers() {
    let server = Server::start("file_bytes=300000\npack_bytes=500000\npack_files=3\nroom_packs=2\nroom_bytes=700000");
    let mut host = server.player(1, 1);
    refuses(&mut host, 1, &Pack::of(vec![noise(1, 300_001)]), Refusal::TooLarge);
    refuses(&mut host, 2, &Pack::of(vec![noise(1, 260_000), noise(2, 260_000)]), Refusal::TooLarge);
    refuses(&mut host, 3, &Pack::of((0..4).map(|n| noise(n, 10)).collect()), Refusal::TooLarge);
    let half = |seed| Pack::of(vec![noise(seed, 250_000), noise(seed + 1, 200_000)]);
    host.offer(4, &half(10));
    refuses(&mut host, 5, &half(20), Refusal::TooLarge);
    host.offer(6, &small(30));
    refuses(&mut host, 7, &small(40), Refusal::TooLarge);
    // What the main server allows counts, too.
    let (mut other, _) = server.enter(&Ticket { pack_bytes: 999, ..server.ticket(2, 2) });
    refuses(&mut other, 1, &small(50), Refusal::TooLarge);
    assert_eq!(std::fs::read_dir(server.path("data/packs")).unwrap().count(), 2);
}

#[test]
fn a_days_allowance() {
    let server = Server::start("day_down=600000");
    let pack = Pack::of(vec![noise(1, 3 * PIECE)]);
    server.player(1, 1).offer(1, &pack);
    let mut guest = server.player(2, 1);
    guest.need(1, &pack.id);
    guest.ask(1, &[0, 1, 2]);
    guest.piece(&pack.known);
    guest.piece(&pack.known);
    guest.piece(&pack.known); // the one during which it ran out still comes
    guest.ask(1, &[0]);
    let body = guest.until(kind::REFUSED);
    let again = u32::from_be_bytes(body[5..].try_into().unwrap());
    assert_eq!(body[4], Refusal::Limited as u8);
    assert_eq!(u64::from(again) / 10, (86_400 - now() % 86_400) / 10);
    // Another connection does not help; another player is not touched.
    let mut same = server.player(2, 1);
    same.send(kind::NEED, &[&1u32.to_be_bytes(), &pack.id]);
    assert_eq!(same.refused().1, Refusal::Limited as u8);
    let mut other = server.player(3, 1);
    other.need(1, &pack.id);
    other.ask(1, &[0]);
    other.piece(&pack.known);
    // The main server's limit for sending.
    let (mut host, _) = server.enter(&Ticket { day_up: 300_000, ..server.ticket(4, 1) });
    let large = Pack::of(vec![noise(9, 12 * PIECE)]);
    host.announce(1, &large);
    let refused = loop {
        let message = host.next();
        match message[0] {
            kind::WANT => {
                for at in message[5..].chunks(4).map(|at| u32::from_be_bytes(at.try_into().unwrap())) {
                    host.send_piece(1, at, large.piece(at as usize));
                }
            }
            kind::REFUSED => break message[5],
            _ => {}
        }
    };
    assert_eq!(refused, Refusal::Limited as u8);
}

#[test]
fn connections() {
    let server = Server::start("connections_per_account=2\nconnections_per_ip=5\nhandshakes_per_ip=100");
    let _held = [server.player(1, 1), server.player(1, 1)];
    let (mut third, answer) = server.enter(&server.ticket(1, 1));
    assert_eq!((answer[0], answer[5]), (kind::REFUSED, Refusal::Full as u8));
    assert!(third.is_over());
    drop(third);
    let _more: Vec<_> = (2..5).map(|account| server.player(account, 1)).collect();
    let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
    assert_eq!(stream.read(&mut [0; 10]).unwrap_or(0), 0);
}

#[test]
fn old_pieces_make_room() {
    let server = Server::start("disk_bytes=2500000");
    let of = |seed| Pack::of(vec![noise(seed, 1_000_000)]);
    let mut host = server.player(1, 1);
    host.offer(1, &of(1));
    host.offer(2, &of(2));
    refuses(&mut host, 3, &of(3), Refusal::Full); // both are in use
    host.send(kind::WITHDRAW, &[&1u32.to_be_bytes(), &of(1).id]);
    assert_eq!(host.offer(4, &of(3)).len(), 4);
    assert!(pieces_on_disk(&server) <= 9);
    assert!(
        host.offer(5, &Pack::of(vec![noise(2, 1_000_000), Vec::new()])).is_empty(),
        "the second one is still there"
    );
}

#[test]
fn a_disk_without_room() {
    let server = Server::start("disk_free=9000000000000000");
    let mut host = server.player(1, 1);
    refuses(&mut host, 1, &small(1), Refusal::Full);
    host.send(kind::PING, &[b"x"]);
    assert_eq!(host.until(kind::PONG), b"x");
    assert_eq!(std::fs::read_dir(server.path("data/rooms")).unwrap().count(), 0);
}

#[test]
fn a_disk_that_fails_while_a_pack_comes_in() {
    let server = Server::start("");
    let (known, new) = (small(1), Pack::of(vec![noise(5, 4 * PIECE)]));
    let mut host = server.player(1, 1);
    host.offer(1, &known);
    host.announce(2, &new);
    host.until(kind::WANT);
    std::fs::remove_dir_all(server.path("data/incoming")).unwrap();
    host.send_piece(2, 0, new.piece(0));
    assert_eq!(host.refused(), (2, Refusal::Full as u8));
    // What is there is still passed on.
    assert_eq!(server.player(2, 1).fetch(1, &known.id), 1000);
}

#[test]
fn pieces_that_are_not_what_they_should_be() {
    let server = Server::start("");
    let pack = Pack::of(vec![noise(1, 1000), noise(2, 1000)]);
    let mut host = server.player(1, 1);
    host.announce(1, &pack);
    host.until(kind::WANT);
    host.send_piece(1, 0, &noise(3, 1000));
    assert_eq!(host.refused(), (1, Refusal::Damaged as u8));
    assert_eq!(pieces_on_disk(&server), 0);
    // An honest player can offer the same pack.
    assert_eq!(server.player(2, 1).offer(1, &pack).len(), 2);
    // Somebody lies about a piece's size: others are not touched by it.
    let mut lie = small(7);
    let truth = Pack::of(vec![noise(7, 1000)]);
    lie.known.files[0].size = 999;
    lie.text = lie.known.encode();
    lie.id = content::hash(&lie.text);
    let mut liar = server.player(3, 3);
    liar.announce(1, &lie);
    liar.until(kind::WANT);
    assert_eq!(server.player(4, 4).offer(1, &truth).len(), 1);
}

/// Each of these ends the connection with an answer or without one, and nothing else.
#[test]
fn nonsense() {
    let server = Server::start("");
    let pack = Pack::of(vec![noise(1, 2 * PIECE)]);
    server.player(1, 1).offer(1, &pack);
    let one = 1u32.to_be_bytes();
    let (id, many) = (pack.id.as_slice(), 0u32.to_be_bytes().repeat(MAX_ASKED + 1));
    let huge = u32::MAX.to_be_bytes();
    type Message<'a> = (u8, Vec<&'a [u8]>);
    let cases: Vec<Vec<Message>> = vec![
        vec![(kind::OFFER, vec![&one])],
        vec![(kind::OFFER, vec![&one, id, &huge])],
        vec![(kind::OFFER, vec![&[0; 4], id, &one])],
        vec![(kind::OFFER, vec![&one, id, &one]), (kind::OFFER, vec![&one, id, &one])],
        vec![(kind::OFFER, vec![&one, id, &one]), (kind::TEXT, vec![&one, b"xy"])],
        vec![(kind::OFFER, vec![&one, id, &one]), (kind::TEXT, vec![&one, b"x"])],
        vec![(kind::TEXT, vec![&one, b"x"])],
        vec![(kind::NEED, vec![&one, b"short"])],
        vec![(kind::NEED, vec![&one, id]), (kind::NEED, vec![&one, id])],
        vec![(kind::ASK, vec![b"xx"])],
        vec![(kind::NEED, vec![&one, id]), (kind::PING, vec![]), (kind::ASK, vec![&one, &many])],
        vec![(kind::NEED, vec![&one, id]), (kind::PING, vec![]), (kind::ASK, vec![&one, &huge])],
        vec![(kind::SPEED, vec![b"x"])],
        vec![(kind::PIECE, vec![b"x"])],
        vec![(kind::TICKET, vec![b"none"])],
        vec![(kind::HELLO, vec![]), (kind::DONE, vec![])],
    ];
    for (number, case) in cases.into_iter().enumerate() {
        let mut client = server.player(2, 1);
        for (kind, parts) in case {
            client.send(kind, &parts);
            if kind == kind::PING {
                client.until(kind::PACK); // so that the server has found the pack
            }
        }
        assert!(client.is_over(), "case {number}");
    }
    // Kinds of a later version, pieces that nobody asked for and requests about packs that are gone do no harm.
    let mut client = server.player(2, 1);
    client.send(0x7f, &[b"later"]);
    client.send(kind::PIECE, &[&one, &one, &[0; 4], b"unasked"]);
    client.send(kind::ASK, &[&huge, &one]);
    client.send(kind::DONE, &[&huge]);
    client.send(kind::SPEED, &[&1_000_000u64.to_be_bytes()]);
    assert_eq!(client.fetch(1, &pack.id), 2 * PIECE);
    // A piece in the wrong order.
    let next = Pack::of(vec![noise(3, PIECE)]);
    client.announce(5, &next);
    client.until(kind::WANT);
    let (five, zero) = (5u32.to_be_bytes(), 0u32.to_be_bytes());
    client.send(kind::PIECE, &[&five, &zero, &(PART as u32).to_be_bytes(), &next.files[0][PART..2 * PART]]);
    assert_eq!(client.refused(), (0, Refusal::BadRequest as u8));
}

#[test]
fn bytes_that_are_no_protocol() {
    let server = Server::start("");
    for size in [0, 3, 4, 35, 36, 5000] {
        for start in [b"WSA1".as_slice(), b"GET / HTTP/1.1\r\n", b"\x16\x03\x01"] {
            let mut stream = TcpStream::connect(("127.0.0.1", server.port)).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(15))).unwrap();
            let _ = stream.write_all(&[start, &noise(size as u64, size)].concat());
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let mut answer = Vec::new();
            let _ = stream.read_to_end(&mut answer);
            assert!(answer.len() <= 108, "{} bytes", answer.len()); // at most a hello and a refusal
        }
    }
    // No ticket after a good handshake.
    for size in [1, 2, 17, 200, 30_000] {
        let mut client = server.connect();
        client.channel.send(&noise(size as u64, size)).unwrap();
        assert!(client.is_over());
    }
    assert!(server.player(1, 1).offer(1, &small(1)).len() == 1, "it still works");
}

#[test]
fn an_administrator_blocks_and_deletes() {
    let server = Server::start("");
    let (bad, good) = (Pack::of(vec![noise(1, 1000), noise(2, 1000)]), Pack::of(vec![noise(2, 1000)]));
    let mut host = server.player(1, 1);
    host.offer(1, &bad);
    host.offer(2, &good);
    let mut guest = server.player(2, 1);
    guest.need(1, &bad.id);
    let listed = String::from_utf8(server.command(&["admin", "content.ini", "list"]).stdout).unwrap();
    assert!(listed.contains(&hex(&bad.id)) && listed.contains("by account 1") && listed.contains("folder/file 1"));

    // One of its files is blocked: the pack goes, the other one stays with the piece that both have.
    let file = hex(&bad.known.files[0].hash);
    assert!(server.command(&["admin", "content.ini", "block", &file, "asked", "for"]).status.success());
    assert_eq!(guest.refused(), (1, Refusal::Gone as u8));
    eventually(|| pieces_on_disk(&server) == 1);
    refuses(&mut server.player(3, 2), 1, &bad, Refusal::Blocked);
    assert_eq!(guest.fetch(2, &good.id), 1000);
    server.command(&["admin", "content.ini", "unblock", &file]);
    eventually(|| !std::fs::read_to_string(server.path("data/blocked")).unwrap().contains(&file));
    std::thread::sleep(Duration::from_millis(1200));
    let mut third = server.player(3, 2);
    assert_eq!(third.offer(1, &bad).len(), 1);

    // A blocked account's packs go. It may offer nothing, but can still get packs.
    server.command(&["admin", "content.ini", "block", "3"]);
    eventually(|| server.log().contains("0 hashes, 1 accounts; 1 packs removed"));
    assert_eq!(third.refused(), (1, Refusal::Blocked as u8));
    refuses(&mut server.player(3, 2), 1, &small(9), Refusal::Blocked);
    assert_eq!(server.player(3, 1).fetch(1, &good.id), 1000);

    // Everything of an account.
    assert!(server.command(&["admin", "content.ini", "delete", "1"]).status.success());
    assert!(server.command(&["admin", "content.ini", "delete", &hex(&bad.id)]).status.success());
    eventually(|| pieces_on_disk(&server) == 0);
}

#[test]
fn the_commands() {
    let server = Server::start("");
    let health = |more: &[&str]| server.command(&[&["healthcheck", "--config", "content.ini"], more].concat());
    assert!(health(&["--key", &hex(&server.key)]).status.success());
    assert!(!health(&["--key", &"00".repeat(32)]).status.success());
    assert!(server.command(&["check", "content.ini"]).status.success());
    let key = "0a".repeat(32);
    assert!(server.command(&["configure", "new.ini", "--tickets", &key, "--bind", "::"]).status.success());
    assert!(!server.command(&["configure", "new.ini", "--tickets", &key]).status.success(), "it is there already");
    assert!(!server.command(&["configure", "other.ini"]).status.success(), "without the main server's key");
    assert!(server.command(&["check", "new.ini"]).status.success());
    // Asking for the key does not make one: root's would be none that the service can read.
    let other = server.folder.path().join("other");
    std::fs::create_dir(&other).unwrap();
    let ini = std::fs::read_to_string(server.path("new.ini")).unwrap().replace("content.key", "other/content.key");
    std::fs::write(server.path("new.ini"), ini).unwrap();
    assert!(!server.command(&["public-key", "new.ini"]).status.success());
    assert_eq!(std::fs::read_dir(other).unwrap().count(), 0);
    let mut server = server;
    assert!(server.stop());
    assert!(!server.command(&["healthcheck", "--config", "content.ini"]).status.success());
}
