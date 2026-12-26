// SPDX-License-Identifier: MIT
//! The load test: hundreds of players, slow clients and hostile ones against a private server, while a probe
//! measures what one more player feels. Every client has a loopback address of its own, so the server runs with its
//! normal limits.
//!
//! ```text
//! warriorspy configure server.ini --internet --bind 127.0.0.1 --web-port 8090
//! cargo run --release -p warriorspy-client --example load -- 127.0.0.1 TITLE KEY PID [players] [seconds]
//! ```
//! `PID` is the server's process, for its memory and processor time. `FSW_WARRIORSPY_PORTS` names other ports than the
//! usual ones, with the website's as the sixth.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use warriorspy_client::{Channel, Chat, Endpoints, games, relay};
use warriorspy_proto::channel::op;
use warriorspy_proto::natneg;

#[derive(Default)]
struct Counts {
    signed_in: AtomicU64,
    refused: AtomicU64,
    lost: AtomicU64,
    lines: AtomicU64,
    frames_sent: AtomicU64,
    frames_received: AtomicU64,
    relays: AtomicU64,
    hostile: AtomicU64,
}

struct Test {
    server: Endpoints,
    web: u16,
    title: String,
    key: Vec<u8>,
    stop: AtomicBool,
    counts: Counts,
}

impl Test {
    /// A client's own address: 127.`group`.x.y.
    fn from(&self, group: u8, number: usize) -> Endpoints {
        Endpoints { local: Ipv4Addr::new(127, group, (number / 250) as u8, (number % 250) as u8 + 1), ..self.server }
    }

    fn running(&self) -> bool {
        !self.stop.load(Relaxed)
    }

    fn account(&self, server: &Endpoints, op: u8, nick: &str) -> io::Result<warriorspy_client::Reply> {
        Channel::connect(server, None)?.request(op, &[self.title.as_bytes(), nick.as_bytes(), b"LOADTEST1"])
    }

    fn sign_in(&self, server: &Endpoints, nick: &str) -> io::Result<Chat> {
        self.account(server, op::CREATE, nick)?;
        let mut login = self.account(server, op::LOGIN, nick)?;
        for _ in 0..50 {
            if login.status == 0 {
                break;
            }
            self.counts.refused.fetch_add(1, Relaxed);
            std::thread::sleep(Duration::from_millis(500)); // busy: too many password checks at once
            login = self.account(server, op::LOGIN, nick)?;
        }
        let ticket = login.fields.get(2).cloned().ok_or(io::ErrorKind::PermissionDenied)?;
        let mut chat = Chat::connect(server, &self.title, &self.key)?;
        chat.sign_in(nick, &ticket)?;
        self.counts.signed_in.fetch_add(1, Relaxed);
        Ok(chat)
    }

    /// Sits in the lobby, says something now and then, looks at the game list.
    fn player(&self, number: usize) -> io::Result<()> {
        let server = self.from(10, number);
        let mut chat = self.sign_in(&server, &format!("Load{number}"))?;
        chat.send(&format!("JOIN #GSP!{} ", self.title))?;
        chat.set_timeout(Duration::from_millis(200))?;
        let mut next = Instant::now() + Duration::from_millis(number as u64 * 37 % 10_000);
        let mut turn = number;
        while self.running() {
            match chat.line() {
                Ok(_) => drop(self.counts.lines.fetch_add(1, Relaxed)),
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= next {
                next += Duration::from_secs(10);
                turn += 1;
                match turn % 3 {
                    0 => chat.send(&format!("PRIVMSG #GSP!{} :hello from {number}", self.title))?,
                    1 => chat.send("PRESENCE 0 0 0 1")?,
                    _ => drop(games(&server, &self.title, &self.key, &["hostname", "numplayers"])?),
                }
            }
        }
        Ok(())
    }

    /// Two players whose game crosses the relay: 30 frames a second each way.
    fn pair(&self, number: usize) -> io::Result<()> {
        let cookie = cookie(number as u16 + 1);
        let sockets: Vec<(UdpSocket, warriorspy_client::Relay)> = std::thread::scope(|scope| {
            let sides = [0u8, 1].map(|side| {
                scope.spawn(move || {
                    let server = self.from(20 + side, number);
                    let socket = server.udp(server.natneg)?;
                    let ready = relay(&socket, &self.title, cookie, side, &[side + 1; 32], Duration::from_secs(20))?;
                    io::Result::Ok((socket, ready))
                })
            });
            sides.into_iter().map(|side| side.join().expect("no panic")).collect::<io::Result<_>>()
        })?;
        self.counts.relays.fetch_add(1, Relaxed);
        let mut packet = [0; 2048];
        for counter in 1.. {
            if !self.running() {
                break;
            }
            let end = Instant::now() + Duration::from_millis(33);
            for (side, (socket, relay)) in sockets.iter().enumerate() {
                socket.send(&natneg::relay_frame(relay.token, side as u8, counter, &relay.key, &[7; 300]))?;
                self.counts.frames_sent.fetch_add(1, Relaxed);
            }
            for (socket, _) in &sockets {
                let left = end.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
                socket.set_read_timeout(Some(left))?;
                while let Ok(size) = socket.recv(&mut packet) {
                    if packet.get(7) == Some(&natneg::RELAY_DATA) && size > natneg::RELAY_HEADER {
                        self.counts.frames_received.fetch_add(1, Relaxed);
                        break;
                    }
                }
            }
            std::thread::sleep(end.saturating_duration_since(Instant::now()));
        }
        Ok(())
    }

    /// Holds connections open and sends a byte every second, or reads nothing.
    fn slow(&self, number: usize) -> io::Result<()> {
        let server = self.from(30, number);
        let port = [server.account, server.chat, server.list, self.web][number % 4];
        while self.running() {
            let Ok(mut stream) = server.tcp(port) else { continue };
            let text: &[u8] =
                [&b"WSA2"[..], b"CRYPT des 1 ", b"\x00\x40\x00\x01", b"GET / HTTP/1.1\r\nX: "][number % 4];
            for byte in text.iter().chain(std::iter::repeat(&b'a')) {
                if !self.running() || stream.write_all(&[*byte]).is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_secs(1));
            }
        }
        Ok(())
    }

    /// As fast as it can: connections with noise, sign-ins with wrong passwords, junk datagrams.
    fn hostile(&self, number: usize) -> io::Result<()> {
        let mut noise = 0x9e37_79b9_7f4a_7c15_u64 ^ number as u64;
        let mut random = move || {
            noise ^= noise << 13;
            noise ^= noise >> 7;
            noise ^= noise << 17;
            noise
        };
        let mut attack = 0usize;
        while self.running() {
            attack += 1;
            let server = self.from(40, number * 50 + attack % 50); // it has fifty addresses
            self.counts.hostile.fetch_add(1, Relaxed);
            let junk: Vec<u8> = (0..random() % 1200).map(|_| random() as u8).collect();
            match number % 4 {
                0 => {
                    let port = [server.account, server.chat, server.list, self.web][attack % 4];
                    if let Ok(mut stream) = server.tcp(port) {
                        let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
                        let _ = stream.write_all(&junk);
                        let _ = stream.read(&mut [0; 64]);
                    }
                }
                1 => drop(self.account(&server, op::LOGIN, &format!("Load{}", random() % 400))),
                _ => {
                    let port = [server.master, server.natneg][attack % 2];
                    let socket = server.udp(port)?;
                    for _ in 0..200 {
                        let mut packet = junk.clone();
                        if random() % 2 == 0 && packet.len() > 8 {
                            packet[..8].copy_from_slice(&[
                                0xfd,
                                0xfc,
                                0x1e,
                                0x66,
                                0x6a,
                                0xb2,
                                2,
                                random() as u8 & 0x47,
                            ]);
                        }
                        let _ = socket.send(&packet);
                    }
                }
            }
        }
        Ok(())
    }

    /// One more player; how long each thing takes, in milliseconds.
    fn probe(&self, seconds: u64) -> io::Result<Vec<(&'static str, Vec<f64>)>> {
        let server = self.from(50, 0);
        let mut chat = self.sign_in(&server, "Probe")?;
        let mut out: Vec<(&'static str, Vec<f64>)> =
            ["chat", "news", "list", "website", "sign-in"].map(|n| (n, vec![])).into();
        // A new negotiation each time: a relay's frame counters never start again.
        let cookie = cookie(0xff00 | self.counts.relays.fetch_add(1, Relaxed) as u16);
        let sockets = [0u8, 1].map(|side| self.from(51 + side, 0).udp(server.natneg));
        let [guest, host] = sockets;
        let (guest, host) = (guest?, host?);
        let sides = std::thread::scope(|scope| {
            let other = scope.spawn(|| relay(&host, &self.title, cookie, 1, &[1; 32], Duration::from_secs(20)));
            let guest = relay(&guest, &self.title, cookie, 0, &[2; 32], Duration::from_secs(20));
            (guest, other.join().expect("no panic"))
        });
        let sender = sides.0?;
        sides.1?;
        host.set_read_timeout(Some(Duration::from_millis(250)))?;
        let (mut lost, mut relayed) = (0, Vec::new());
        let end = Instant::now() + Duration::from_secs(seconds);
        let mut packet = [0; 2048];
        for turn in 1u64.. {
            if Instant::now() > end {
                break;
            }
            let mut time = |at: usize, work: &mut dyn FnMut() -> io::Result<()>| -> io::Result<()> {
                let start = Instant::now();
                work().map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", out[at].0)))?;
                out[at].1.push(start.elapsed().as_secs_f64() * 1000.0);
                Ok(())
            };
            time(0, &mut || chat.send("USRIP").and_then(|()| chat.until(" 302 ").map(|_| ())))?;
            let start = Instant::now();
            guest.send(&natneg::relay_frame(sender.token, 0, turn, &sender.key, &[1; 200]))?;
            // Datagrams may be lost, as on any network: that is counted, not an error.
            let expected = turn.to_be_bytes();
            loop {
                match host.recv(&mut packet) {
                    Ok(size) if size > 200 && packet[17..25] == expected => break,
                    Ok(_) => {}
                    Err(_) => {
                        lost += 1;
                        break;
                    }
                }
            }
            let took = start.elapsed();
            if took < Duration::from_millis(250) {
                relayed.push(took.as_secs_f64() * 1000.0);
            }
            if turn % 10 == 0 {
                time(1, &mut || {
                    Channel::connect(&server, None)?
                        .request(op::NEWS, &[self.title.as_bytes()])
                        .or_else(|_| {
                            Ok(warriorspy_client::Reply { status: 0, fields: vec![] }) // the plain news of old games
                        })
                        .map(|_| ())
                })?;
                time(2, &mut || games(&server, &self.title, &self.key, &["hostname"]).map(|_| ()))?;
                time(3, &mut || {
                    let mut stream = server.tcp(self.web)?;
                    stream.write_all(b"GET / HTTP/1.1\r\n\r\n")?;
                    let mut page = String::new();
                    stream.read_to_string(&mut page)?;
                    if page.starts_with("HTTP/1.1 200") { Ok(()) } else { Err(io::ErrorKind::InvalidData.into()) }
                })?;
            }
            if turn % 40 == 0 {
                time(4, &mut || match self.account(&server, op::LOGIN, "Probe")?.status {
                    0 => Ok(()),
                    _ => Err(io::ErrorKind::PermissionDenied.into()),
                })?;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        out.push(("relay", relayed));
        println!("  relay frames of the probe that were lost: {lost}");
        Ok(out)
    }
}

fn show(name: &str, times: Vec<(&'static str, Vec<f64>)>) {
    println!("{name} (milliseconds)");
    for (what, mut times) in times {
        times.sort_by(f64::total_cmp);
        let at = |part: f64| times.get(((times.len() as f64 - 1.0) * part) as usize).copied().unwrap_or(f64::NAN);
        println!(
            "  {what:8} {:5} times: half {:7.2}  99 % {:7.2}  longest {:7.2}",
            times.len(),
            at(0.5),
            at(0.99),
            at(1.0)
        );
    }
}

fn process(pid: &str) -> String {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap_or_default();
    let line = |name: &str| status.lines().find(|line| line.starts_with(name)).unwrap_or("").replace('\t', " ");
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    let fields: Vec<&str> = stat.rsplit(')').next().unwrap_or("").split_whitespace().collect();
    let ticks: f64 = [11, 12].iter().filter_map(|&at| fields.get(at)?.parse::<f64>().ok()).sum();
    let files = std::fs::read_dir(format!("/proc/{pid}/fd")).map_or(0, |files| files.count());
    format!(
        "{}, {}, {}, {files} files, {:.1} s of processor time",
        line("VmRSS"),
        line("VmHWM"),
        line("Threads"),
        ticks / 100.0
    )
}

/// Not the same in the next run: the server keeps a silent relay session for a minute.
fn cookie(number: u16) -> [u8; 4] {
    ((std::process::id() << 16) | u32::from(number)).to_be_bytes()
}

fn main() -> io::Result<()> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [ip, title, key, pid, more @ ..] = &words[..] else {
        eprintln!("load SERVER_IP TITLE KEY PID [players] [seconds]");
        std::process::exit(2);
    };
    let number = |at: usize, default: usize| more.get(at).and_then(|text| text.parse().ok()).unwrap_or(default);
    let (players, seconds) = (number(0, 400), number(1, 30) as u64);
    let ip = ip.parse().map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut server = Endpoints { timeout: Duration::from_secs(60), ..Endpoints::at(ip) };
    let ports = std::env::var("FSW_WARRIORSPY_PORTS").unwrap_or_default();
    let ports: Vec<u16> = ports.split(',').filter_map(|port| port.parse().ok()).collect();
    if let [master, natneg, account, chat, list, ..] = ports[..] {
        server = Endpoints { master, natneg, account, chat, list, ..server };
    }
    let test = Arc::new(Test {
        server,
        web: ports.get(5).copied().unwrap_or(8090),
        title: title.clone(),
        key: key.clone().into_bytes(),
        stop: AtomicBool::new(false),
        counts: Counts::default(),
    });
    println!("server: {}", process(pid));
    show("alone", test.probe(10)?);
    let mut threads = Vec::new();
    let mut start = |count: usize, work: fn(&Test, usize) -> io::Result<()>| {
        for n in 0..count {
            let test = test.clone();
            threads.push(std::thread::spawn(move || {
                if let Err(error) = work(&test, n) {
                    eprintln!("client {n}: {error}");
                    test.counts.lost.fetch_add(1, Relaxed);
                }
            }));
        }
    };
    let begin = Instant::now();
    start(players, Test::player);
    start(players / 8, Test::pair);
    while test.counts.signed_in.load(Relaxed) < players as u64 && begin.elapsed() < Duration::from_secs(120) {
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("{players} players signed in after {:.1} s", begin.elapsed().as_secs_f64());
    println!("server: {}", process(pid));
    show("with the players", test.probe(seconds)?);
    start(200, Test::slow);
    start(8, Test::hostile);
    std::thread::sleep(Duration::from_secs(3));
    show("with 200 slow and 8 hostile clients too", test.probe(seconds)?);
    println!("server: {}", process(pid));
    test.stop.store(true, Relaxed);
    for thread in threads {
        let _ = thread.join();
    }
    let c = &test.counts;
    let read = |count: &AtomicU64| count.load(Relaxed);
    println!(
        "{} sign-ins ({} told to wait), {} chat lines, {} relays: {} frames sent, {} received ({:.2} % lost), {} attacks, {} clients lost",
        read(&c.signed_in),
        read(&c.refused),
        read(&c.lines),
        read(&c.relays),
        read(&c.frames_sent),
        read(&c.frames_received),
        100.0 - 100.0 * read(&c.frames_received) as f64 / read(&c.frames_sent).max(1) as f64,
        read(&c.hostile),
        read(&c.lost)
    );
    std::thread::sleep(Duration::from_secs(3));
    println!("server: {}", process(pid));
    Ok(())
}
