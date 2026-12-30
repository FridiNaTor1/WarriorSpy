// SPDX-License-Identifier: MIT
//! Packs from one player to others: who gets what, what is sent once, what a restart leaves.
#![allow(clippy::unwrap_used)]

mod common;

use common::{Pack, Server, noise, now};
use std::time::{Duration, Instant};
use warriorspy_proto::content::{PIECE, Refusal, Ticket, kind};

fn pack(seed: u64, pieces: usize) -> Pack {
    Pack::of(vec![noise(seed, 5000), Vec::new(), noise(seed + 1, pieces * PIECE + 77)])
}

#[test]
fn a_pack_goes_from_the_host_to_a_guest() {
    let server = Server::start("");
    let pack = pack(1, 5);
    let mut host = server.player(1, 1);
    let sent = host.offer(1, &pack);
    assert_eq!(sent.len(), pack.pieces());
    let mut guest = server.player(2, 1);
    assert_eq!(guest.need(9, &pack.id), pack.known);
    guest.ask(9, &[2, 0]);
    let first = guest.piece(&pack.known);
    assert_eq!((first.0, first.1.as_slice()), (2, pack.piece(2)));
    assert_eq!(guest.piece(&pack.known).1, pack.files[0]);
    // The host is gone; the pack stays for the room.
    drop(host);
    let bytes = pack.known.bytes() as usize;
    assert_eq!(server.player(3, 1).fetch(1, &pack.id), bytes);
}

#[test]
fn a_guest_does_not_wait_for_the_end_of_the_upload() {
    let server = Server::start("");
    let pack = pack(1, 20);
    let mut guest = server.player(2, 1);
    // It needs the pack before anybody has it.
    guest.send(kind::NEED, &[&1u32.to_be_bytes(), &pack.id]);
    let mut host = server.player(1, 1);
    host.announce(1, &pack);
    let known = {
        let head = guest.until(kind::PACK);
        assert_eq!(head.len(), 8);
        guest.until(kind::TEXT);
        &pack.known
    };
    // What the guest asks for comes before the rest.
    guest.ask(1, &[17]);
    let mut wanted = Vec::new();
    while !wanted.contains(&17) {
        let message = host.until(kind::WANT);
        for at in message[4..].chunks(4).map(|at| u32::from_be_bytes(at.try_into().unwrap())) {
            wanted.push(at);
            host.send_piece(1, at, pack.piece(at as usize));
        }
    }
    assert!(wanted.len() < 20, "{wanted:?}");
    assert_eq!(guest.piece(known).0, 17);
}

#[test]
fn what_is_there_is_never_sent_twice() {
    let server = Server::start("");
    let (first, shared) = (pack(1, 4), noise(2, 4 * PIECE + 77));
    server.player(1, 1).offer(1, &first);
    // Another room, another host, the same pack: nothing to send.
    assert!(server.player(5, 2).offer(1, &first).is_empty());
    // Another pack with one file in common, and one file twice.
    let new = noise(50, 300_000);
    let second = Pack::of(vec![new.clone(), shared, new]);
    assert_eq!(server.player(1, 1).offer(1, &second).len(), 2);
    assert_eq!(server.player(2, 1).fetch(1, &second.id) as u64, second.known.bytes());

    // Two hosts at the same time: together they send each piece once.
    let third = pack(70, 30);
    let sent: usize = std::thread::scope(|threads| {
        let hosts = [11, 12].map(|account| {
            let (server, third) = (&server, &third);
            threads.spawn(move || server.player(account, account as u8).offer(1, third).len())
        });
        hosts.into_iter().map(|host| host.join().unwrap()).sum()
    });
    assert_eq!(sent, third.pieces());
}

#[test]
fn a_ticket_opens_one_room_only() {
    let server = Server::start("");
    let pack = pack(1, 1);
    server.player(1, 1).offer(1, &pack);
    let mut stranger = server.player(3, 2);
    stranger.send(kind::NEED, &[&1u32.to_be_bytes(), &pack.id]);
    stranger.send(kind::PING, &[b"x"]);
    assert_eq!(stranger.until(kind::PONG), b"x", "no word about the pack");

    let good = server.ticket(3, 1);
    let bad = [
        Ticket { expires: now() - 1, ..good.clone() },
        Ticket { issued: now() + 4000, expires: now() + 4900, ..good.clone() },
        Ticket { expires: now() + 1_000_000, ..good.clone() },
        Ticket { server: [0; 8], ..good.clone() },
        Ticket { account: 0, ..good.clone() },
    ];
    for ticket in bad {
        let (mut client, answer) = server.enter(&ticket);
        assert_eq!((answer[0], answer[5]), (kind::REFUSED, Refusal::Ticket as u8), "{ticket:?}");
        assert!(client.is_over());
    }
    // A guest may not offer when its ticket does not say so.
    let (mut guest, _) = server.enter(&Ticket { offers: false, ..good });
    guest.announce(4, &pack);
    assert_eq!(guest.refused(), (4, Refusal::NotAllowed as u8));
}

#[test]
fn a_ticket_ends_and_can_be_renewed() {
    let server = Server::start("");
    let short = Ticket { expires: now() + 3, ..server.ticket(1, 1) };
    let ((mut ends, _), (mut stays, _)) = (server.enter(&short), server.enter(&short));
    let other = warriorspy_proto::content::TicketKey::new(&common::MAIN);
    stays.send(kind::TICKET, &[&other.sign(&server.ticket(1, 1))]);
    stays.until(kind::WELCOME);
    assert_eq!(ends.refused(), (0, Refusal::Ticket as u8));
    std::thread::sleep(Duration::from_millis(1500));
    stays.send(kind::PING, &[b""]);
    stays.until(kind::PONG);
    // A ticket for another room is none here.
    stays.send(kind::TICKET, &[&other.sign(&server.ticket(1, 2))]);
    assert_eq!(stays.refused(), (0, Refusal::Ticket as u8));
}

#[test]
fn a_restart_in_the_middle() {
    let mut server = Server::start("");
    let pack = pack(1, 30);
    let mut host = server.player(1, 1);
    host.announce(1, &pack);
    let mut sent = 0;
    while sent < 12 {
        for at in host.until(kind::WANT)[4..].chunks(4).map(|at| u32::from_be_bytes(at.try_into().unwrap())) {
            host.send_piece(1, at, pack.piece(at as usize));
            sent += 1;
        }
    }
    host.send(kind::PING, &[b""]);
    host.until(kind::PONG);
    std::thread::sleep(Duration::from_millis(300));
    server.kill(); // as a power cut does
    let half = server.path("data/incoming/99");
    std::fs::write(&half, b"half a piece").unwrap();
    server.run();
    assert!(!half.exists());
    // The room and the pack are known; a guest gets what is there before the host is back.
    let mut guest = server.player(2, 1);
    guest.need(1, &pack.id);
    guest.ask(1, &[0]);
    guest.piece(&pack.known);
    let again = server.player(1, 1).offer(1, &pack).len();
    assert!(again <= pack.pieces() - sent + 1, "{again} of {} pieces sent again, {sent} were there", pack.pieces());
    guest.ask(1, &[30]);
    assert_eq!(guest.piece(&pack.known).0, 30);
}

#[test]
fn a_damaged_file_on_the_disk_is_noticed() {
    let mut server = Server::start("");
    let pack = Pack::of(vec![noise(1, 1000), noise(2, 1000)]);
    server.player(1, 1).offer(1, &pack);
    server.stop();
    let name = warriorspy::core::random::hex(&pack.known.pieces[0]);
    let path = server.path("data/pieces").join(&name[..2]).join(&name[2..]);
    std::fs::write(&path, noise(9, 1000)).unwrap();
    server.run();
    let mut guest = server.player(2, 1);
    guest.need(1, &pack.id);
    guest.ask(1, &[0, 1]);
    assert_eq!(guest.piece(&pack.known).0, 1);
    let mut host = server.player(1, 1);
    assert_eq!(host.offer(1, &pack), [0]);
    assert_eq!(guest.piece(&pack.known).0, 0);
}

#[test]
fn a_host_that_stops_sending_makes_room_for_another() {
    let server = Server::start("");
    let pack = pack(1, 3);
    let mut silent = server.player(1, 1);
    silent.announce(1, &pack);
    silent.until(kind::WANT);
    let mut other = server.player(2, 1);
    other.announce(1, &pack);
    // The first one is gone without having sent anything.
    drop(silent);
    let start = Instant::now();
    let wanted = other.until(kind::WANT);
    assert!(wanted.len() > 4 && start.elapsed() < Duration::from_secs(5));
}

#[test]
fn taking_back() {
    let server = Server::start("");
    let (one, two) = (pack(1, 2), pack(10, 2));
    let mut host = server.player(1, 1);
    host.offer(1, &one);
    host.offer(2, &two);
    let mut guest = server.player(2, 1);
    guest.need(1, &one.id);
    // Only who offered it, or the room's host, takes a pack back.
    guest.send(kind::WITHDRAW, &[&7u32.to_be_bytes(), &one.id]);
    guest.ask(1, &[0]);
    guest.piece(&one.known);
    host.send(kind::WITHDRAW, &[&1u32.to_be_bytes(), &one.id]);
    assert_eq!(guest.refused(), (1, Refusal::Gone as u8));
    guest.need(2, &two.id);
    host.send(kind::FORGET, &[]);
    assert_eq!(guest.refused(), (2, Refusal::Gone as u8));
    let files = || std::fs::read_dir(server.path("data/packs")).unwrap().count();
    let until = Instant::now() + Duration::from_secs(5);
    while files() > 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(files(), 0);
}
