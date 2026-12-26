// SPDX-License-Identifier: MIT
//! What a single hostile or unlucky client can do to everyone else: nothing.
#![allow(clippy::unwrap_used)]

mod common;

use common::{KEY, LOBBY, Server, TITLE};
use socket2::SockRef;
use std::io::Write;
use std::net::{TcpStream, UdpSocket};
use std::time::{Duration, Instant};
use warriorspy_client::{Channel, Chat, games, relay};
use warriorspy_proto::channel::{Status, message, op};
use warriorspy_proto::natneg;

/// Every line up to the answer to a PING-like request, so that all earlier requests have been worked through.
fn settled(player: &mut Chat) -> Vec<String> {
    player.send("USRIP").unwrap();
    player.until(" 302 ").unwrap()
}

#[test]
fn one_player_cannot_take_every_room() {
    let server = Server::start("rooms=40\nchat_lines=1000\n");
    for nick in ["Alpha", "Bravo"] {
        server.register(nick, "SECRET12");
    }
    let mut alpha = server.player("Alpha", "SECRET12");
    for n in 0..60 {
        alpha.send(&format!("JOIN {LOBBY}!hoard{n} ")).unwrap();
    }
    let refused = settled(&mut alpha).iter().filter(|line| line.contains(" 471 ")).count();
    assert!(refused >= 50, "only {refused} of 60 rooms were refused");
    let mut bravo = server.player("Bravo", "SECRET12");
    bravo.send(&format!("JOIN {LOBBY} ")).unwrap();
    bravo.send(&format!("JOIN {LOBBY}!game ")).unwrap();
    let lines = settled(&mut bravo);
    assert!(lines.iter().any(|line| line.contains(" 366 ") && line.contains("!game")), "{lines:?}");
    // Who leaves a room can open another one.
    alpha.send(&format!("PART {LOBBY}!hoard0")).unwrap();
    alpha.send(&format!("JOIN {LOBBY}!other ")).unwrap();
    let lines = settled(&mut alpha);
    assert!(lines.iter().any(|line| line.contains(" 366 ") && line.contains("!other")), "{lines:?}");
}

fn negotiate(socket: &UdpSocket, cookie: u32, sides: &[u8]) {
    for &side in sides {
        for kind in 0..3 {
            socket.send(&natneg::init(cookie.to_be_bytes(), kind, side, None, TITLE.as_bytes())).unwrap();
        }
    }
}

#[test]
fn finished_negotiations_do_not_lock_new_ones_out() {
    let server = Server::start("nat_sessions=20\nudp_packets_per_ip=100000\n");
    let socket = server.endpoints.udp(server.endpoints.natneg).unwrap();
    for cookie in 0..25 {
        negotiate(&socket, cookie, &[0, 1]);
    }
    socket.set_read_timeout(Some(Duration::from_millis(500))).unwrap();
    let mut packet = [0; 200];
    while socket.recv(&mut packet).is_ok() {}
    let player = server.endpoints.udp(server.endpoints.natneg).unwrap();
    player.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
    negotiate(&player, 999, &[0]);
    assert!(player.recv(&mut packet).is_ok(), "a player who wants to join gets no answer");
}

/// Games of 0.1.3 repeat an INIT until it is acknowledged and nothing after that. The socket that waits for CONNECT
/// therefore has no acknowledgement but CONNECT itself, as often as it asks.
#[test]
fn a_lost_connect_comes_again() {
    let server = Server::start("");
    let sockets = [0, 1].map(|_| server.endpoints.udp(server.endpoints.natneg).unwrap());
    let init = |kind, side| natneg::init([1, 2, 3, 4], kind, side, None, TITLE.as_bytes());
    let answers = |socket: &UdpSocket| {
        socket.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        let mut packet = [0; 200];
        let mut kinds = Vec::new();
        while let Ok(size) = socket.recv(&mut packet) {
            assert!(size < init(0, 0).len(), "nobody gets more than was sent");
            kinds.push((natneg::kind(&packet[..size]).unwrap(), packet[12]));
        }
        kinds
    };
    for kind in 0..3 {
        sockets[0].send(&init(kind, 0)).unwrap();
    }
    assert_eq!(answers(&sockets[0]), [(natneg::INIT_ACK, 0), (natneg::INIT_ACK, 2)], "the partner is not there yet");
    sockets[0].send(&init(1, 0)).unwrap();
    assert_eq!(answers(&sockets[0]), []);
    for kind in 0..3 {
        sockets[1].send(&init(kind, 1)).unwrap();
    }
    let kinds = |socket| answers(socket).into_iter().map(|(kind, _)| kind).collect::<Vec<_>>();
    assert_eq!(kinds(&sockets[0]), [natneg::CONNECT]);
    assert_eq!(kinds(&sockets[1]).iter().filter(|&&kind| kind == natneg::CONNECT).count(), 1);
    for _ in 0..3 {
        sockets[0].send(&init(1, 0)).unwrap();
        assert_eq!(kinds(&sockets[0]), [natneg::CONNECT]);
        assert_eq!(kinds(&sockets[1]), [0; 0], "the partner has it already");
    }
}

#[test]
fn a_flood_of_refusals_does_not_flood_the_log() {
    let server = Server::start("clients_per_ip=4\nhandshakes_per_ip=1\n");
    let held: Vec<TcpStream> =
        (0..4).map(|_| TcpStream::connect((server.endpoints.ip, server.endpoints.chat)).unwrap()).collect();
    std::thread::sleep(Duration::from_millis(200));
    for _ in 0..500 {
        drop(TcpStream::connect((server.endpoints.ip, server.endpoints.chat)));
    }
    drop(held);
    std::thread::sleep(Duration::from_millis(300));
    for _ in 0..50 {
        let _ = Channel::connect(&server.endpoints, None);
    }
    std::thread::sleep(Duration::from_millis(300));
    let log = server.log();
    let lines = log.lines().filter(|line| line.contains("refused")).count();
    assert!((1..=20).contains(&lines), "{lines} lines");
    assert!(log.contains("connection limit") && log.contains("rate limit"), "each kind is named once");
}

fn upload<'a>(size: &'a str, sha: &'a [u8], nick: &'a str) -> [&'a [u8]; 9] {
    [TITLE.as_bytes(), nick.as_bytes(), b"SECRET12", size.as_bytes(), sha, b"Linux", b"0.3.0", b"P", b"0"]
}

#[test]
fn uploads_that_do_not_move_make_room() {
    let server = Server::start("cloud_transfers=2\nhandshakes_per_ip=1000\n");
    for nick in ["Alpha", "Bravo"] {
        server.register(nick, "SECRET12");
    }
    let mut held = Vec::new();
    for _ in 0..2 {
        let mut channel = Channel::connect(&server.endpoints, None).unwrap();
        let reply = channel.request(op::CLOUD_UPLOAD, &upload("16000000", &[7; 32], "Alpha")).unwrap();
        assert_eq!(reply.status, Status::Ok as u8);
        held.push(channel);
    }
    // The server says "try again later" after ten seconds, which is also how long a client here waits for an answer.
    let mut patient = server.endpoints;
    patient.timeout = Duration::from_secs(60);
    // Empty records keep a connection busy without moving anything.
    let start = Instant::now();
    let mut done = false;
    while start.elapsed() < Duration::from_secs(50) && !done {
        for channel in &mut held {
            let _ = channel.send(&[]);
        }
        let data = [5; 100];
        let sha = <sha2::Sha256 as sha2::Digest>::digest(data);
        let mut channel = Channel::connect(&patient, None).unwrap();
        if channel.request(op::CLOUD_UPLOAD, &upload("100", &sha, "Bravo")).unwrap().status == 0 {
            channel.send(&data).unwrap();
            done = channel.reply().unwrap().status == 0;
        }
    }
    assert!(done, "two uploads that do not move keep everyone else from saving");
}

#[test]
fn what_a_stranger_does_is_not_sent_to_those_it_asked() {
    let server = Server::start("friend_ops=1000\nchat_lines=1000\n");
    for nick in ["Alpha", "Bravo"] {
        server.register(nick, "SECRET12");
    }
    let (mut alpha, mut bravo) = (server.player("Alpha", "SECRET12"), server.player("Bravo", "SECRET12"));
    alpha.send("FRIEND ADD Bravo").unwrap();
    alpha.until(" 822 ").unwrap();
    settled(&mut bravo);
    for _ in 0..50 {
        alpha.send(&format!("JOIN {LOBBY}!there ")).unwrap();
        alpha.send(&format!("PART {LOBBY}!there")).unwrap();
        alpha.send("PRESENCE 1 5 0 1").unwrap();
    }
    settled(&mut alpha);
    let lists = settled(&mut bravo).iter().filter(|line| line.contains(" 821 ")).count();
    assert_eq!(lists, 0, "Bravo was sent the same list {lists} times");
    // One's own request is always answered.
    bravo.send("FRIENDS").unwrap();
    assert!(bravo.until(" 821 ").unwrap().iter().any(|line| line.contains(" Alpha ")));
}

/// A household, a dormitory or a mobile provider: everybody has the same address, and all come at once.
#[test]
fn eight_players_behind_one_address_get_in() {
    let server = Server::start_as_installed();
    let news = || {
        let mut channel = Channel::connect(&server.endpoints, None)?;
        channel.send(&message(op::NEWS, &[TITLE.as_bytes(), b"0.3.0"]))?;
        channel.receive().map(|plain| plain[0])
    };
    let evening = |n: usize| -> std::io::Result<_> {
        let nick = format!("Family{n}");
        let mut said = vec![news()?];
        let mut ask = |op: u8, password: &str| -> std::io::Result<_> {
            let mut channel = Channel::connect(&server.endpoints, None)?;
            let fields = [TITLE, &nick, password, "0.3.0", "linux", "Linux PC"].map(str::as_bytes);
            let reply = channel.request(op, &fields[..if op == op::KEY { 6 } else { 5 }])?;
            said.push(reply.status);
            Ok(reply)
        };
        ask(op::CREATE, "Secret12")?;
        ask(op::LOGIN, "Secret21")?; // everybody mistypes once
        let reply = ask(op::KEY, "Secret12")?;
        let mut chat = Chat::connect(&server.endpoints, TITLE, KEY)?;
        chat.sign_in(&nick, &reply.fields[2])?;
        chat.send(&format!("JOIN {LOBBY} "))?;
        chat.until(" 366 ")?;
        // The list stays open while a game is chosen.
        let (_, list) = games(&server.endpoints, TITLE, KEY, &["hostname"])?;
        said.push(news()?);
        assert_eq!(said, [0, 0, 2, 0, 0], "{nick}");
        Ok((nick, reply.fields[3].clone(), chat, list))
    };
    let together = |work: &(dyn Fn(usize) + Sync)| {
        std::thread::scope(|scope| {
            for n in 0..8 {
                scope.spawn(move || work(n));
            }
        });
    };
    let players = std::sync::Mutex::new(Vec::new());
    together(&|n| {
        let player = evening(n).unwrap_or_else(|error| panic!("player {n}: {error}\n{}", server.log()));
        players.lock().unwrap().push(player);
    });
    // The server restarted, or the line was gone: all come back in the same second, and once more.
    let players = players.into_inner().unwrap();
    for _ in 0..2 {
        together(&|n| {
            let (nick, key, ..) = &players[n];
            news().unwrap();
            assert_eq!(server.with_key(op::LOGIN, key).status, 0, "{nick}");
        });
    }
    // Two of them have games that seven others play in, all through the relay.
    let public = [9; 32];
    together(&|n| {
        for game in 0..2_u8 {
            let cookie = [1, 2, game, n as u8];
            let sockets = [0, 1].map(|_| server.endpoints.udp(server.endpoints.natneg).unwrap());
            std::thread::scope(|scope| {
                for (side, socket) in sockets.iter().enumerate() {
                    scope.spawn(move || {
                        let patience = Duration::from_secs(8);
                        let joined = relay(socket, TITLE, cookie, side as u8, &public, patience);
                        assert!(joined.is_ok(), "game {game}, guest {n}, side {side}");
                    });
                }
            });
        }
    });
}

/// A connection whose other end went away without a word: the computer sleeps, the router has another address. The
/// player who signs in again must not hear for ten minutes that the account is playing somewhere else.
#[test]
fn a_player_whose_line_died_can_come_back() {
    let server = Server::start("dead_seconds=3\n");
    for nick in ["Alpha", "Bravo"] {
        assert_eq!(server.register(nick, "SECRET12").status, 0);
    }
    let mut bravo = server.player("Bravo", "SECRET12");
    let mut alpha = server.player("Alpha", "SECRET12");
    for player in [&mut alpha, &mut bravo] {
        player.send(&format!("JOIN {LOBBY} ")).unwrap();
        player.until(" 366 ").unwrap();
    }
    // From now on nothing the server sends reaches this one, not even what the kernels say to each other: packets
    // that may have passed a router are dropped, and all look so.
    let dead = |chat: &Chat| chat.with_socket(|socket| SockRef::from(socket).set_min_ttl_v4(255)).unwrap();
    dead(&alpha);
    let start = Instant::now();
    let mut back = loop {
        // Somebody talks all the time, or nobody does: both must be noticed.
        bravo.send(&format!("PRIVMSG {LOBBY} :hello")).unwrap();
        let reply = server.ask(op::LOGIN, "Alpha", "SECRET12");
        let mut chat = Chat::connect(&server.endpoints, TITLE, KEY).unwrap();
        if chat.sign_in("Alpha", &reply.fields[2]).is_ok() {
            break chat;
        }
        assert!(start.elapsed() < Duration::from_secs(12), "the name is still taken");
        std::thread::sleep(Duration::from_millis(300));
    };
    assert!(start.elapsed() > Duration::from_secs(1), "a short break is no reason");
    settled(&mut back);
    // The same without a word from anybody.
    dead(&back);
    std::thread::sleep(Duration::from_secs(6));
    drop(server.player("Alpha", "SECRET12"));
    // Who is only quiet stays.
    settled(&mut bravo);
}

/// Forms that never come to their end: the website has room for others meanwhile.
#[test]
fn slow_forms_of_one_visitor_leave_room_on_the_website() {
    let server = Server::start_behind_proxy("web_connections=40\n");
    let post = "POST /login HTTP/1.1\r\nHost: x\r\nX-Forwarded-For: 192.0.2.9\r\nContent-Length: 100\r\n\r\nnick=";
    let slow: Vec<TcpStream> = (0..60)
        .map(|_| {
            let mut stream = TcpStream::connect((server.endpoints.ip, server.web)).unwrap();
            stream.write_all(post.as_bytes()).unwrap();
            stream
        })
        .collect();
    std::thread::sleep(Duration::from_millis(500));
    let start = Instant::now();
    let page = server.http("GET /login HTTP/1.1\r\nHost: x\r\nX-Forwarded-For: 192.0.2.10\r\n\r\n");
    assert!(page.contains("name=\"csrf\"") && start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
    drop(slow);
}

/// A household has a whole IPv6 network; another address in it is not another visitor.
#[test]
fn an_ipv6_network_is_one_visitor() {
    let server = Server::start_behind_proxy("web_requests=1\n");
    let get = |from: String| server.http(&format!("GET /login HTTP/1.1\r\nHost: x\r\nX-Forwarded-For: {from}\r\n\r\n"));
    let answers: Vec<_> = (0..12).map(|n| get(format!("2001:db8:1:2::{n:x}"))).collect();
    assert!(answers.iter().any(|answer| answer.starts_with("HTTP/1.1 429")));
    assert!(get("2001:db8:1:3::1".into()).starts_with("HTTP/1.1 200"));
}
