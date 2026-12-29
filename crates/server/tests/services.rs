// SPDX-License-Identifier: MIT
//! The whole server from the outside, through the client that other projects would use.
#![allow(clippy::unwrap_used)]

mod common;

use common::{KEY, LOBBY, Server, TITLE, text};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant};
use warriorspy_client::{Channel, Chat, games, host, invite, ping};
use warriorspy_proto::channel::{Status, op};
use warriorspy_proto::qr2::parse_ping;
use warriorspy_proto::way::{Quality, Way};

#[test]
fn players_meet_in_the_lobby_and_become_friends() {
    let mut server = Server::start("");
    for (nick, password) in [("Alpha", "SECRET12"), ("Bravo", "SECRET34")] {
        assert_eq!(server.register(nick, password).status, Status::Ok as u8);
    }
    assert_ne!(server.register("alpha", "SECRET12").status, 0, "names do not differ in case only");
    assert_ne!(server.ask(op::LOGIN, "Alpha", "WRONG").status, 0);
    let mut alpha = server.player("Alpha", "SECRET12");
    let mut bravo = server.player("Bravo", "SECRET34");
    for player in [&mut alpha, &mut bravo] {
        player.send(&format!("JOIN {LOBBY} ")).unwrap();
        player.until(" 366 ").unwrap();
    }
    alpha.until("JOIN").unwrap();
    alpha.send(&format!("PRIVMSG {LOBBY} :hello there")).unwrap();
    let heard = bravo.until("PRIVMSG").unwrap();
    assert!(heard.last().unwrap().ends_with(":hello there"), "{heard:?}");
    alpha.send("FRIEND ADD bravo").unwrap();
    // Bravo is sent its new list: Alpha with a request that was received.
    let asked = bravo.until(" 821 ").unwrap();
    assert!(asked.iter().any(|line| line.contains(" Alpha 2147483648 ")), "{asked:?}");
    bravo.send("FRIENDS").unwrap();
    bravo.until(" 821 ").unwrap();

    // A player who only wants to look around, under a guest name.
    let mut guest = Chat::connect(&server.endpoints, TITLE, KEY).unwrap();
    guest.send("NICK Alpha").unwrap();
    assert!(!guest.line().unwrap().contains(" 001 "), "a guest must not take an account's name");
    let log = server.log();
    assert!(!log.contains("SECRET"), "no passwords in the log");
    assert!(server.stop(), "it ends in order");
}

#[test]
fn a_listed_game_can_be_joined() {
    let server = Server::start("");
    let socket = server.endpoints.udp(server.endpoints.master).unwrap();
    let values =
        [("gamename", TITLE), ("hostname", "Room"), ("maxplayers", "2"), ("numplayers", "1"), ("statechanged", "3")];
    host(&socket, KEY, [1, 2, 3, 4], &values).unwrap();
    let (found, mut list) = games(&server.endpoints, TITLE, KEY, &["hostname", "numplayers"]).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].0.port(), socket.local_addr().unwrap().port());
    assert_eq!(found[0].1, [b"Room".to_vec(), b"1".to_vec()]);
    invite(&mut list, found[0].0, [9, 8, 7, 6]).unwrap();
    let mut packet = [0; 100];
    let size = socket.recv(&mut packet).unwrap();
    assert_eq!(packet[..size][size - 4..], [9, 8, 7, 6]);
}

#[test]
fn a_player_sees_how_far_a_host_is() {
    let server = Server::start("");
    let socket = server.endpoints.udp(server.endpoints.master).unwrap();
    // A host that takes 50 ms for each answer and claims to be nearer.
    let values = [("gamename", TITLE), ("maxplayers", "2"), ("ws_ping", "1")];
    let slow = |socket: &std::net::UdpSocket| {
        let mut packet = [0; 2048];
        let size = socket.recv(&mut packet).unwrap();
        let text = packet[..size].strip_prefix(b"\xfe\xfd\x01\x01\x02\x03\x04").unwrap().strip_suffix(b"\0").unwrap();
        std::thread::sleep(Duration::from_millis(50));
        let answer = warriorspy_proto::gamespy::qr2_response(text, KEY);
        socket.send(&[b"\x01\x01\x02\x03\x04", answer.as_slice(), b"\0"].concat()).unwrap();
    };
    let mut report = b"\x03\x01\x02\x03\x04".to_vec();
    report.extend(values.iter().flat_map(|(name, value)| format!("{name}\0{value}\0").into_bytes()));
    socket.send(&[report.as_slice(), b"\0"].concat()).unwrap();
    slow(&socket);
    assert!(socket.recv(&mut [0; 100]).is_ok(), "listed");
    let (found, _) = games(&server.endpoints, TITLE, KEY, &["maxplayers", "ws_ping", "ws_later"]).unwrap();
    let far = parse_ping(&found[0].1[1]).unwrap();
    assert!((50..500).contains(&far), "{far}");
    assert_eq!((found[0].1[0].as_slice(), found[0].1[2].as_slice()), (b"2".as_slice(), b"".as_slice()));
    slow(&socket); // the server asks again by itself

    let near = ping(&server.endpoints, TITLE, 5).unwrap();
    assert!(near < 50, "{near}");
    let quality = Way::new(near, far).quality(&[80, 200, 300]);
    assert!(matches!(quality, Quality::Sure(0 | 1) | Quality::AtLeast(1)), "{quality:?}");
}

#[test]
fn the_server_says_a_hosts_region_and_ping() {
    let server = Server::start("[title:rerun]\nregion=North-1\nkey=TESTKEY");
    let socket = server.endpoints.udp(server.endpoints.master).unwrap();
    for ping in ["90000", "off"] {
        let values = [("gamename", "rerun"), ("ws_region", "South"), ("ws_ping", ping)];
        host(&socket, KEY, [1, 2, 3, 4], &values).unwrap();
        let (found, _) = games(&server.endpoints, "rerun", KEY, &["ws_region", "ws_ping"]).unwrap();
        let [(_, fields)] = found.as_slice() else { panic!("{found:?}") };
        assert_eq!(fields[0], b"North-1");
        assert!(ping != "off" || fields[1].is_empty(), "a host may hide it");
        assert!(ping == "off" || parse_ping(&fields[1]).unwrap() < 30_000);
    }
}

#[test]
fn the_health_check_sees_every_service() {
    let mut server = Server::prepare("");
    let web = format!("http://127.0.0.1:{}/", server.web);
    let ports = server.endpoints;
    let list =
        [ports.master, ports.natneg, ports.account, ports.chat, ports.list].map(|port| port.to_string()).join(",");
    let check = |key: Option<&str>| {
        let mut command = std::process::Command::new(common::PROGRAM);
        command.args(["healthcheck", "--game", TITLE, "--timeout", "2", "--web", &web]);
        if let Some(key) = key {
            command.args(["--key", key]);
        }
        command.arg("127.0.0.1").env("FSW_WARRIORSPY_PORTS", &list).output().unwrap()
    };
    assert!(!check(None).status.success());
    server.run();
    let key = text(&server.command(&["public-key", "server.ini"]));
    let good = check(Some(key.trim()));
    assert!(good.status.success(), "{}", text(&good));
    assert!(!check(Some(&"0".repeat(64))).status.success(), "another key is another server");
}

#[test]
fn slow_and_broken_clients_do_not_hold_anyone_up() {
    let server = Server::start("clients=400\nweb_connections=64\n");
    server.register("Alpha", "SECRET12");
    let (at, web) = (server.endpoints, server.web);
    let mut held = Vec::new();
    for port in [at.account, at.chat, at.list, web] {
        for n in 0..60 {
            let mut stream = TcpStream::connect((at.ip, port)).unwrap();
            // Some say nothing, some half a request, some nonsense.
            let part: &[u8] = [&b""[..], b"GET / HT", b"CRYPT des 1 ", b"\xff\x00\xff\x00", b"\x00\x20\x00"][n % 5];
            let _ = stream.write_all(part);
            held.push(stream);
        }
    }
    let start = Instant::now();
    let mut alpha = server.player("Alpha", "SECRET12");
    alpha.send(&format!("JOIN {LOBBY} ")).unwrap();
    alpha.until(" 366 ").unwrap();
    assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    drop(held);
    assert!(server.http("GET / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 200 "));
}

#[test]
fn a_full_server_says_so_and_recovers() {
    let server = Server::start("clients=5\n");
    let held: Vec<TcpStream> =
        (0..5).map(|_| TcpStream::connect((server.endpoints.ip, server.endpoints.chat)).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(200));
    let mut refused = TcpStream::connect((server.endpoints.ip, server.endpoints.chat)).unwrap();
    refused.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    assert!(matches!(refused.read(&mut [0; 16]), Ok(0) | Err(_)));
    drop(held);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(server.register("Alpha", "SECRET12").status, 0);
}

#[test]
fn records_that_were_changed_end_the_connection() {
    let server = Server::start("");
    let mut channel = Channel::connect(&server.endpoints, None).unwrap();
    channel.send(&[]).unwrap();
    assert!(channel.reply().map_or(true, |reply| reply.status != 0));
    let mut stream = TcpStream::connect((server.endpoints.ip, server.endpoints.account)).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    stream.write_all(&warriorspy_proto::channel::client_hello(&[7; 32])).unwrap();
    let mut hello = [0; warriorspy_proto::channel::HELLO];
    stream.read_exact(&mut hello).unwrap();
    stream.write_all(&[0, 40]).unwrap();
    stream.write_all(&[1; 40]).unwrap();
    assert!(matches!(stream.read(&mut [0; 16]), Ok(0) | Err(_)), "nothing is said to a record that does not open");
}

#[test]
fn games_that_type_only_capitals_hear_that_they_are_too_old() {
    let server = Server::start(&format!("[title:{TITLE}]\nsmall_letters=0.3\nlatest=0.3.1\n"));
    let ask = |op: u8, nick: &str, password: &str, version: &str| {
        let mut channel = Channel::connect(&server.endpoints, None).unwrap();
        let fields = [TITLE, nick, password, version, "Linux"].map(str::as_bytes);
        channel.request(op, if version.is_empty() { &fields[..3] } else { &fields }).unwrap()
    };
    let status = |op, nick, password, version| ask(op, nick, password, version).status;
    assert_eq!(status(op::CREATE, "Alpha", "Secret12", "0.3.0"), 0);
    assert_eq!(status(op::LOGIN, "ALPHA", "Secret12", "0.3.0"), 0);
    assert_eq!(status(op::LOGIN, "ALPHA", "SECRET12", "0.3.0"), Status::Denied as u8);
    let old = ask(op::LOGIN, "ALPHA", "SECRET12", "0.1.3");
    assert_eq!((old.status, old.text(0), old.text(1)), (Status::UpdateRequired as u8, "0.3.1".into(), "0.3.0".into()));
    assert_eq!(status(op::LOGIN, "ALPHA", "SECRET12", ""), Status::Disabled as u8);
    // An account made by an old game: any case, in every version.
    assert_eq!(status(op::CREATE, "BRAVO", "SECRET12", "0.1.3"), 0);
    for (password, version) in [("SECRET12", "0.1.3"), ("secret12", "0.3.0"), ("Secret12", "0.3.0")] {
        assert_eq!(status(op::LOGIN, "bravo", password, version), 0, "{password} {version}");
    }
    assert_eq!(status(op::CREATE, "bravo", "Other1234", "0.3.0"), Status::Taken as u8);
    assert!(!server.log().contains("ecret12") && !server.log().contains("SECRET12"));
}

#[test]
fn a_game_hears_where_the_services_are() {
    let ask = |server: &Server, fields: &[&[u8]]| {
        let reply = Channel::connect(&server.endpoints, None).unwrap().request(op::WHERE, fields).unwrap();
        (reply.status, (0..reply.fields.len()).map(|at| reply.text(at)).collect::<Vec<_>>())
    };
    let game: [&[u8]; 2] = [TITLE.as_bytes(), b"0.5.0"];
    let server = Server::start("");
    assert_eq!(ask(&server, &game), (0, vec![]), "where they always were");
    assert_eq!(ask(&server, &[b"nobody", b"0.5.0"]), (Status::Disabled as u8, vec![]));
    assert_eq!(ask(&server, &game[..1]), (Status::BadRequest as u8, vec![]));
    let server = Server::start("[where]\nchat=chat.example.org:6668\nreports=eu.example.org:27900");
    assert_eq!(
        ask(&server, &game),
        (0, vec!["chat chat.example.org 6668".into(), "reports eu.example.org 27900".into()])
    );
}
