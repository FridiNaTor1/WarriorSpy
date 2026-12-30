// SPDX-License-Identifier: MIT
//! Tickets for the content server: who gets one, for which room, and what it says.
#![allow(clippy::unwrap_used)]

mod common;

use common::{LOBBY, Server, TITLE};
use warriorspy::core::random::{hex, unhex};
use warriorspy_client::Channel;
use warriorspy_client::Reply;
use warriorspy_proto::channel::{Status, op};
use warriorspy_proto::content::{Ticket, server_name};

const CONTENT: [u8; 32] = [0x5a; 32];

/// A server whose test title uses the content server.
fn server(content: &str) -> Server {
    let mut server = Server::prepare(&format!(
        "[title:{TITLE}]\n{content}\nplayers=4\n[content]\nserver=files.example.org:29911\nkey={}\nday_up=77",
        hex(&CONTENT)
    ));
    server.run();
    for (nick, password) in [("Ada", "SECRET99"), ("Ben", "SECRET98"), ("Cleo", "SECRET97")] {
        assert_eq!(server.register(nick, password).status, 0);
    }
    server
}

fn ask(server: &Server, nick: &str, secret: &[u8], room: &str) -> Reply {
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    channel.request(op::CONTENT, &[TITLE.as_bytes(), nick.as_bytes(), secret, room.as_bytes()]).unwrap()
}

fn ticket(server: &Server, reply: &Reply) -> Ticket {
    assert_eq!((reply.status, reply.fields.len()), (0, 5), "{reply:?}");
    assert_eq!((reply.text(0).as_str(), reply.text(1).as_str()), ("files.example.org", "29911"));
    assert_eq!((reply.fields[2].as_slice(), reply.text(4).as_str()), (CONTENT.as_slice(), "900"));
    let key = server.command(&["public-key", "server.ini", "--tickets"]);
    let key = unhex(String::from_utf8(key.stdout).unwrap().trim()).unwrap().try_into().unwrap();
    let ticket = Ticket::open(&reply.fields[3], &[key]).unwrap();
    assert_eq!((ticket.server, ticket.title.as_str(), ticket.day_up), (server_name(&CONTENT), TITLE, 77));
    assert_eq!(ticket.expires - ticket.issued, 900);
    ticket
}

#[test]
fn a_player_gets_a_ticket_for_its_room() {
    let server = server("content=host\ncontent_bytes=5000");
    let key = server.key("Ada", "SECRET99", "Linux PC");
    let refused = |nick: &str, secret: &[u8], room: &str| ask(&server, nick, secret, room).status;
    assert_eq!(refused("", &key, "table"), Status::Empty as u8, "it is in no room");

    let room = format!("{LOBBY}!table");
    let (mut ada, mut ben) = (server.device(&key), server.player("Ben", "SECRET98"));
    for player in [&mut ada, &mut ben] {
        player.send(&format!("JOIN {room} ")).unwrap();
        player.until(" 366 ").unwrap();
    }
    let hosts = ticket(&server, &ask(&server, "", &key, "table"));
    let guests = ticket(&server, &ask(&server, "Ben", b"SECRET98", &room));
    assert_eq!((hosts.account, hosts.offers, hosts.hosts, hosts.pack_bytes), (1, true, true, 5000));
    assert_eq!((guests.account, guests.offers, guests.hosts), (2, false, false));
    assert_eq!(hosts.room, guests.room);

    assert_eq!(refused("Cleo", b"SECRET97", "table"), Status::Empty as u8, "another player's room");
    assert_eq!(refused("Ben", b"SECRET98", "other"), Status::Empty as u8);
    assert_eq!(refused("Ben", b"WRONG", "table"), Status::Denied as u8);
    assert_eq!(refused("", b"no key", "table"), Status::BadRequest as u8);
    ben.send(&format!("JOIN {LOBBY} ")).unwrap();
    ben.until(" 366 ").unwrap();
    assert_eq!(refused("Ben", b"SECRET98", LOBBY), Status::Empty as u8, "the lobby is no room");

    // The host leaves: the next one is the host. When all are gone, the name begins a new room.
    ada.send(&format!("PART {room} ")).unwrap();
    ada.until(" PART ").unwrap();
    let next = ticket(&server, &ask(&server, "Ben", b"SECRET98", "table"));
    assert!(next.hosts && next.offers && next.room == hosts.room);
    assert_eq!(refused("", &key, "table"), Status::Empty as u8, "it left");
    ben.send(&format!("PART {room} ")).unwrap();
    ben.until(" PART ").unwrap();
    ben.send(&format!("JOIN {room} ")).unwrap();
    ben.until(" 366 ").unwrap();
    assert_ne!(ticket(&server, &ask(&server, "Ben", b"SECRET98", "table")).room, hosts.room);
}

#[test]
fn a_title_chooses() {
    let members = server("content=members");
    let mut both = [members.player("Ada", "SECRET99"), members.player("Ben", "SECRET98")];
    for player in &mut both {
        player.send(&format!("JOIN {LOBBY}!table ")).unwrap();
        player.until(" 366 ").unwrap();
    }
    let guests = ticket(&members, &ask(&members, "Ben", b"SECRET98", "table"));
    assert!(guests.offers && !guests.hosts);
    // A title that says nothing, and a server without a content server.
    let none = server("label=Test");
    assert_eq!(ask(&none, "Ada", b"SECRET99", "table").status, Status::Disabled as u8);
    let plain = Server::start(&format!("[title:{TITLE}]\ncontent=host"));
    plain.register("Ada", "SECRET99");
    assert_eq!(ask(&plain, "Ada", b"SECRET99", "table").status, Status::Disabled as u8);
}
