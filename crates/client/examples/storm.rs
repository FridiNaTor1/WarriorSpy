// SPDX-License-Identifier: MIT
//! Hostile clients that know the protocols: signed-in players who send every command with wrong, repeated and
//! missing arguments, requests cut off anywhere, negotiations and relay frames out of order, forms with odd fields.
//! Unlike plain noise this reaches the code behind the parsers. Afterwards every service must still answer; the
//! server's log must not have an `ERROR` line (the caller looks).
//!
//! ```text
//! warriorspy configure server.ini --internet --bind 127.0.0.1 --web-port PORT
//! cargo run --release -p warriorspy-client --example storm -- 127.0.0.1 TITLE KEY WEBPORT [seconds] [seed]
//! ```
//! The ports are those of `FSW_WARRIORSPY_PORTS`. Raise `accounts_per_hour`, `handshakes_per_ip`,
//! `udp_packets_per_ip` and `chat_lines` for this test, or the limits end it before it begins.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::Duration;
use warriorspy_client::{Channel, Chat, Endpoints, games, host};
use warriorspy_proto::channel::op;
use warriorspy_proto::{NATNEG_MAGIC, natneg};

/// A small generator (xorshift); a seed gives the same choices again.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn below(&mut self, most: usize) -> usize {
        (self.roll() % most as u64) as usize
    }

    fn pick<'a, T: ?Sized>(&mut self, from: &[&'a T]) -> &'a T {
        from[self.below(from.len())]
    }

    fn bytes(&mut self, most: usize) -> Vec<u8> {
        (0..self.below(most + 1)).map(|_| self.roll() as u8).collect()
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
}

struct Storm {
    server: Endpoints,
    web: u16,
    title: String,
    key: Vec<u8>,
    stop: AtomicBool,
    done: [AtomicU64; 5],
}

const PLAYERS: usize = 12;
const PASSWORD: &str = "STORM1234";

impl Storm {
    fn at(&self, number: usize) -> Endpoints {
        Endpoints { local: Ipv4Addr::new(127, 60, 0, number as u8 + 1), ..self.server }
    }

    fn running(&self) -> bool {
        !self.stop.load(Relaxed)
    }

    fn sign_in(&self, number: usize) -> io::Result<Chat> {
        let nick = format!("Storm{number}");
        let fields = [self.title.as_bytes(), nick.as_bytes(), PASSWORD.as_bytes()];
        Channel::connect(&self.server, None)?.request(op::CREATE, &fields)?;
        let reply = Channel::connect(&self.server, None)?.request(op::LOGIN, &fields)?;
        let ticket = reply.fields.get(2).ok_or(io::ErrorKind::PermissionDenied)?;
        let mut chat = Chat::connect(&self.server, &self.title, &self.key)?;
        chat.sign_in(&nick, ticket)?;
        chat.set_timeout(Duration::from_millis(1))?;
        Ok(chat)
    }

    /// A word for a chat line, more often a sensible one.
    fn word(&self, dice: &mut Dice) -> String {
        let lobby = format!("#GSP!{}", self.title);
        match dice.below(18) {
            0..=2 => lobby,
            3..=5 => format!("{lobby}!room{}", dice.below(4)),
            6..=7 => format!("Storm{}", dice.below(PLAYERS + 2)),
            8..=9 => dice.below(PLAYERS + 3).to_string(),
            10 => {
                dice.pick(&["-1", "0", "1", "4294967295", "99999999999999999999", "-0", "9223372036854775808"]).into()
            }
            11 => dice.pick(&["+k", "-k", "~", "~00", "~000000000000000000000000", ":", "", " ", "@", "*"]).into(),
            12 => dice.pick(&[":\\b_flags\\s", ":\\b_flags\\srvh", "srh", ":\\b_flags\\"]).into(),
            13 => "x".repeat(dice.below(600)),
            14 => {
                dice.pick(&["é", "\u{202e}", "\u{0}", "\u{7f}", "\t", "\r", "\u{ffff}", "😀", "%s%n", "'; --"]).into()
            }
            15 => format!("{lobby}!"),
            16 => dice.pick(&["ADD", "ACCEPT", "REJECT", "BLOCK", "REMOVE", "add", "Remove"]).into(),
            _ => String::from_utf8_lossy(&dice.bytes(20)).into_owned(),
        }
    }

    /// A line that a game could send at some other moment.
    fn sensible(&self, dice: &mut Dice, number: usize) -> String {
        let (room, id) = (format!("#GSP!{}!M0000000{}M", self.title, dice.below(3)), dice.below(PLAYERS) + 1);
        let bit = dice.below(2);
        match dice.below(14) {
            0 | 1 => format!("JOIN {room} "),
            2 => format!("JOIN {room} secret"),
            3 => format!("PART {room}"),
            4 => format!("SETCKEY {room} Storm{number} :\\b_flags\\sr"),
            5 => format!("MODE {room} {}", ["+k secret", "-k secret"][bit]),
            6 => format!("KICK {room} Storm{}", dice.below(PLAYERS)),
            7 => format!("PRIVMSG {room} :{}", self.word(dice)),
            8 => format!("FRIEND ADD Storm{}", dice.below(PLAYERS)),
            9 => format!("FRIEND {} {id}", ["ACCEPT", "ACCEPT", "REJECT", "BLOCK", "REMOVE"][dice.below(5)]),
            10 | 11 => format!("INVITE {id}"),
            12 => format!("{} {id} {bit}", ["ANSWER", "UNINVITE"][dice.below(2)]),
            _ => format!("PRESENCE {bit} {id} {bit} {}", dice.below(2)),
        }
    }

    fn chat(&self, dice: &mut Dice, number: usize) -> io::Result<()> {
        const COMMANDS: [&str; 18] = [
            "JOIN", "JOIN", "PART", "PRIVMSG", "SETCKEY", "MODE", "KICK", "FRIENDS", "FRIEND", "FRIEND", "INVITE",
            "UNINVITE", "ANSWER", "PRESENCE", "USRIP", "NICK", "LOGIN", "PING",
        ];
        let mut chat = self.sign_in(number)?;
        for _ in 0..dice.below(400) {
            let mut line = dice.pick(&COMMANDS).to_owned();
            if dice.chance(2) {
                line = self.sensible(dice, number);
            } else {
                for _ in 0..dice.below(6) {
                    line = format!("{line} {}", self.word(dice));
                }
            }
            self.done[0].fetch_add(1, Relaxed);
            match dice.below(60) {
                0 => chat.send_raw(&dice.bytes(300))?,
                1 => chat.send_raw(line.as_bytes())?,
                2 => return chat.send("QUIT"),
                3 => return Ok(()),
                _ => chat.send(&line)?,
            }
            while match chat.line() {
                Ok(_) => true,
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => false,
                Err(error) => return Err(error),
            } {}
        }
        Ok(())
    }

    fn account(&self, dice: &mut Dice) -> io::Result<()> {
        self.done[1].fetch_add(1, Relaxed);
        if dice.chance(4) {
            // Something else than a handshake, or one that stops.
            let mut stream = self.server.tcp(self.server.account)?;
            let mut hello = warriorspy_proto::channel::client_hello(&[7; 32]).to_vec();
            match dice.below(4) {
                0 => hello.truncate(dice.below(hello.len())),
                1 => hello[4..].fill(0),
                2 => hello = b"\\newuser\\\\email\\a\\nick\\b\\passenc\\\\gamename\\x\\final\\".to_vec(),
                _ => hello.extend(dice.bytes(600)),
            }
            stream.write_all(&hello)?;
            stream.set_read_timeout(Some(Duration::from_millis(30)))?;
            let _ = stream.read(&mut [0; 200]);
            return Ok(());
        }
        let mut channel = Channel::connect(&self.server, None)?;
        let nick = format!("Storm{}", dice.below(PLAYERS));
        let mut fields: Vec<Vec<u8>> =
            vec![self.title.clone().into(), nick.into(), PASSWORD.into(), b"0.3.0".to_vec(), b"Linux".to_vec()];
        for _ in 0..dice.below(5) {
            fields.push(match dice.below(4) {
                0 => dice.below(1 << 25).to_string().into(),
                1 => vec![7; 32],
                2 => b"-1".to_vec(),
                _ => dice.bytes(60),
            });
        }
        if dice.chance(3) {
            let at = dice.below(fields.len());
            fields[at] = dice.bytes(255);
        }
        if dice.chance(3) {
            fields.truncate(dice.below(fields.len()));
        }
        // The device name and the upload's fields in their places now and then.
        let op = [1, 2, 3, 4, 5, 6, 7, 8, 9, 0, 10, 128, 255][dice.below(13)];
        if op == op::CLOUD_UPLOAD && dice.chance(2) {
            fields.truncate(3);
            fields.extend([b"100".to_vec(), vec![1; 32], b"L".to_vec(), b"1".to_vec(), b"P".to_vec(), b"5".to_vec()]);
        }
        let mut request = warriorspy_proto::channel::message(op, &fields.iter().map(Vec::as_slice).collect::<Vec<_>>());
        if dice.chance(4) {
            request.truncate(dice.below(request.len()));
        }
        channel.send(&request)?;
        if let Ok(reply) = channel.receive()
            && op == op::CLOUD_UPLOAD
            && reply == [0]
        {
            for _ in 0..dice.below(4) {
                channel.send(&dice.bytes(60))?;
            }
            let _ = channel.receive();
        }
        Ok(())
    }

    fn datagrams(&self, dice: &mut Dice, number: usize) -> io::Result<()> {
        let server = self.at(number);
        let sockets = [server.udp(server.natneg)?, server.udp(server.natneg)?];
        let report = server.udp(server.master)?;
        for socket in sockets.iter().chain([&report]) {
            socket.set_read_timeout(Some(Duration::from_millis(1)))?;
        }
        let cookie = (dice.below(20) as u32).to_be_bytes();
        let mut tokens: Vec<(usize, Vec<u8>)> = Vec::new();
        let mut packet = [0; 2048];
        for _ in 0..200 {
            self.done[2].fetch_add(1, Relaxed);
            let side = dice.below(2);
            let title = self.title.as_bytes();
            let mut data = match dice.below(7) {
                0..=2 => natneg::init(cookie, dice.below(4) as u8, side as u8, None, title),
                3 => natneg::relay_request(cookie, side as u8, &[side as u8 + 1; 32], title),
                4 => match tokens.get(dice.below(4)) {
                    Some((side, ready)) => {
                        let token = std::array::from_fn(|at| ready[at]);
                        let key = std::array::from_fn(|at| ready[8 + at]);
                        let counter = [dice.below(200) as u64, u64::MAX, 0, u64::MAX - 1][dice.below(4)];
                        natneg::relay_frame(token, *side as u8, counter, &key, &dice.bytes(1500))
                    }
                    None => dice.bytes(100),
                },
                5 => [&NATNEG_MAGIC[..], &[2, 0x43], &cookie, &[side as u8, 0], &dice.bytes(4), title, &[0]].concat(),
                _ => [&NATNEG_MAGIC[..], &[2], &dice.bytes(90)].concat(),
            };
            if dice.chance(5) {
                let at = dice.below(data.len().max(1));
                match dice.below(3) {
                    0 => data.truncate(at),
                    1 => data.iter_mut().skip(at).take(1).for_each(|byte| *byte ^= 1 << dice.below(8)),
                    _ => data.extend(dice.bytes(40)),
                }
            }
            sockets[side].send(&data)?;
            while let Ok(size) = sockets[side].recv(&mut packet) {
                if size == 85 && packet[7] == natneg::RELAY_READY {
                    tokens.truncate(3);
                    tokens.push((side, packet[13..size].to_vec()));
                }
            }
            if dice.chance(10) {
                let values = [("gamename", &*self.title), ("maxplayers", "2"), ("hostname", "\u{7f}<b>"), ("", "")];
                let _ = host(&report, &self.key, [number as u8; 4], &values[..dice.below(4) + 1]);
                let mut more = vec![dice.below(12) as u8];
                more.extend([number as u8; 4]);
                more.extend(dice.bytes(2100));
                report.send(&more)?;
            }
        }
        Ok(())
    }

    fn list(&self, dice: &mut Dice) -> io::Result<()> {
        self.done[3].fetch_add(1, Relaxed);
        let columns: Vec<&str> = (0..dice.below(34)).map(|_| dice.pick(&["hostname", "maxplayers", "", "x"])).collect();
        let (found, mut stream) = games(&self.server, &self.title, &self.key, &columns)?;
        if let Some((address, _)) = found.first() {
            warriorspy_client::invite(&mut stream, *address, [1, 2, 3, 4])?;
        }
        stream.write_all(&dice.bytes(40))
    }

    fn website(&self, dice: &mut Dice) -> io::Result<()> {
        self.done[4].fetch_add(1, Relaxed);
        let mut stream: TcpStream = self.server.tcp(self.web)?;
        let path = dice.pick(&[
            "/",
            "/login",
            "/account",
            "/account/name",
            "/account/password",
            "/account/devices",
            "/logout",
            "/admin",
            "/admin/news",
            "/admin/accounts?q=%25&page=-9",
            "/admin/account?id=99999999999999999999",
            "/static/../x",
            "//evil.example",
            "/%2e%2e/",
            "/static/site.css",
            "/login?next=//evil.example",
            "*",
            "",
        ]);
        let body = String::from_utf8_lossy(&dice.bytes(200)).into_owned();
        let body = format!("csrf={0}&nick={body}&password=x&new=<script>&device=all", "0".repeat(dice.below(40)));
        let length = [body.len(), 0, 5000, 4096, usize::MAX][dice.below(5)];
        let method = dice.pick(&["GET", "POST", "POST", "HEAD", "PUT", "\u{e9}"]);
        let cookie = dice.pick(&["wscsrf=0", "wsid=zz", "wsid=", "=;;=;", "wscsrf=00000000000000000000000000000000"]);
        write!(stream, "{method} {path} HTTP/1.1\r\nHost: x\r\nCookie: {cookie}\r\nContent-Length: {length}\r\n")?;
        if dice.chance(4) {
            write!(stream, "Origin: null\r\nTransfer-Encoding: chunked\r\nX: {}\r\n", "y".repeat(dice.below(9000)))?;
        }
        write!(stream, "\r\n{body}")?;
        stream.shutdown(std::net::Shutdown::Write)?;
        let mut page = Vec::new();
        stream.read_to_end(&mut page)?;
        assert!(!page.windows(8).any(|text| text == b"<script>"), "typed text came back as it was: {path}");
        assert!(!page.starts_with(b"HTTP/1.1 500"), "{method} {path}: {}", String::from_utf8_lossy(&page));
        Ok(())
    }
}

fn main() -> io::Result<()> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [ip, title, key, web, more @ ..] = &words[..] else {
        eprintln!("storm SERVER_IP TITLE KEY WEBPORT [seconds] [seed]");
        std::process::exit(2);
    };
    let number = |at: usize, default: u64| more.get(at).and_then(|text| text.parse().ok()).unwrap_or(default);
    let (seconds, seed) = (number(0, 30), number(1, 1));
    let mut server = Endpoints::at(ip.parse().map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?);
    let ports = std::env::var("FSW_WARRIORSPY_PORTS").unwrap_or_default();
    let ports: Vec<u16> = ports.split(',').filter_map(|port| port.parse().ok()).collect();
    if let [master, natneg, account, chat, list] = ports[..] {
        server = Endpoints { master, natneg, account, chat, list, ..server };
    }
    let storm = Arc::new(Storm {
        server,
        web: web.parse().map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?,
        title: title.clone(),
        key: key.clone().into_bytes(),
        stop: AtomicBool::new(false),
        done: Default::default(),
    });
    let threads: Vec<_> = (0..PLAYERS + 8)
        .map(|number| {
            let storm = storm.clone();
            std::thread::spawn(move || {
                let mut dice = Dice((seed << 8 | number as u64 | 1 << 60).wrapping_mul(0x9e37_79b9_7f4a_7c15));
                while storm.running() {
                    // The server ends most of these connections: that is what is wanted.
                    let _ = match number.checked_sub(PLAYERS) {
                        None => storm.chat(&mut dice, number),
                        Some(0 | 1) => storm.account(&mut dice),
                        Some(2 | 3) => storm.list(&mut dice),
                        Some(4 | 5) => storm.website(&mut dice),
                        Some(more) => storm.datagrams(&mut dice, more),
                    };
                }
            })
        })
        .collect();
    std::thread::sleep(Duration::from_secs(seconds));
    storm.stop.store(true, Relaxed);
    let failed = threads.into_iter().filter_map(|thread| thread.join().err()).count();
    let done = storm.done.each_ref().map(|count| count.load(Relaxed));
    println!(
        "{} chat lines, {} account requests, {} datagrams, {} lists, {} web requests",
        done[0], done[1], done[2], done[3], done[4]
    );
    // It still works for a player who does nothing wrong.
    let nick = format!("Calm{seed}");
    let fields = [title.as_bytes(), nick.as_bytes(), PASSWORD.as_bytes()];
    Channel::connect(&server, None)?.request(op::CREATE, &fields)?;
    let reply = Channel::connect(&server, None)?.request(op::LOGIN, &fields)?;
    let mut chat = Chat::connect(&server, title, key.as_bytes())?;
    chat.sign_in(&nick, reply.fields.get(2).ok_or(io::ErrorKind::PermissionDenied)?)?;
    chat.send(&format!("JOIN #GSP!{title} "))?;
    chat.until(" 366 ")?;
    games(&server, title, key.as_bytes(), &["hostname"])?;
    println!("afterwards: a new player signs in, joins the lobby and sees the list");
    std::process::exit(i32::from(failed > 0));
}
