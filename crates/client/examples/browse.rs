// SPDX-License-Identifier: MIT
//! Many hosts at known distances and many players who read the list with `ws_ping`: is every number right, how long does a
//! list take, and does one address that asks without a pause change that for the others?
//!
//! ```text
//! warriorspy configure server.ini --internet --bind 127.0.0.1
//! cargo run --release -p warriorspy-client --example browse -- 127.0.0.1 TITLE KEY [hosts] [players] [seconds]
//! ```
//! The ports are those of `FSW_WARRIORSPY_PORTS`. Every host and player has a loopback address of its own, so the limits
//! may stay as they are. A host answers after its distance; that is all that a real way would do.

use std::io;
use std::net::{Ipv4Addr, UdpSocket};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::thread::{scope, sleep};
use std::time::{Duration, Instant};
use warriorspy_client::{Endpoints, games, ping};
use warriorspy_proto::gamespy::qr2_response;
use warriorspy_proto::qr2;

struct Test {
    server: Endpoints,
    title: String,
    key: Vec<u8>,
    stop: AtomicBool,
    challenges: AtomicU64,
}

fn local(net: u8, number: usize) -> Ipv4Addr {
    Ipv4Addr::new(127, net, (number / 250) as u8, (number % 250) as u8 + 1)
}

fn distance(host: usize) -> u64 {
    5 + (host as u64 * 37) % 400
}

impl Test {
    /// A host for the whole time: a report each minute, a keep-alive each 20 seconds, an answer to every challenge.
    fn host(&self, number: usize) -> io::Result<()> {
        let server = Endpoints { local: local(70, number), timeout: Duration::from_millis(200), ..self.server };
        let socket: UdpSocket = server.udp(server.master)?;
        let instance = (number as u32).to_be_bytes();
        let name = number.to_string();
        let values = [("gamename", self.title.as_str()), ("hostname", &name), ("numplayers", "1"), ("maxplayers", "2")];
        let mut report = [&[3], &instance[..]].concat();
        report.extend(values.iter().flat_map(|(key, value)| format!("{key}\0{value}\0").into_bytes()));
        report.push(0);
        let (mut reported, mut alive) = (Instant::now(), Instant::now());
        socket.send(&report)?;
        let (mut packet, mut listed) = ([0; 512], false);
        while !self.stop.load(Relaxed) {
            if reported.elapsed() > Duration::from_secs(if listed { 60 } else { 5 }) {
                reported = Instant::now();
                socket.send(&report)?;
            } else if alive.elapsed() > Duration::from_secs(20) {
                alive = Instant::now();
                socket.send(&[&[8], &instance[..]].concat())?;
            }
            let Ok(size) = socket.recv(&mut packet) else { continue };
            let challenge =
                packet[..size].strip_prefix(&[0xfe, 0xfd, 0x01]).and_then(|rest| rest.strip_prefix(&instance));
            listed |= packet[..size].starts_with(&[0xfe, 0xfd, 0x0a]);
            if let Some(challenge) = challenge.and_then(|rest| rest.strip_suffix(&[0])) {
                self.challenges.fetch_add(1, Relaxed);
                sleep(Duration::from_millis(distance(number)));
                socket.send(&[&[1], &instance[..], &qr2_response(challenge, &self.key), &[0]].concat())?;
            }
        }
        Ok(())
    }

    /// One look at the list: how long it took, how many games are measured, and the largest error of a number.
    fn look(&self, player: usize) -> io::Result<(Duration, usize, usize, u64)> {
        let server = Endpoints { local: local(71, player), ..self.server };
        let start = Instant::now();
        let (list, _) = games(&server, &self.title, &self.key, &["hostname", qr2_ping()])?;
        let took = start.elapsed();
        let (mut measured, mut worst) = (0, 0);
        for (_, values) in &list {
            let host: usize = String::from_utf8_lossy(&values[0]).parse().unwrap_or(0);
            if let Some(ms) = qr2::parse_ping(&values[1]) {
                measured += 1;
                worst = worst.max(u64::from(ms).abs_diff(distance(host)));
            }
        }
        Ok((took, list.len(), measured, worst))
    }

    fn crowd(&self, players: usize, seconds: u64) {
        let (times, errors, wrong) = (Mutex::new(Vec::new()), AtomicU64::new(0), AtomicU64::new(0));
        let end = Instant::now() + Duration::from_secs(seconds);
        scope(|scope| {
            for player in 0..players {
                let (times, errors, wrong) = (&times, &errors, &wrong);
                scope.spawn(move || {
                    sleep(Duration::from_millis(player as u64 * 6000 / players as u64));
                    let server = Endpoints { local: local(71, player), ..self.server };
                    if ping(&server, &self.title, 5).is_err() {
                        errors.fetch_add(1, Relaxed);
                    }
                    while Instant::now() < end {
                        match self.look(player) {
                            Ok((took, _, _, worst)) => {
                                times.lock().expect("no panic").push(took);
                                wrong.fetch_max(worst, Relaxed);
                            }
                            Err(_) => _ = errors.fetch_add(1, Relaxed),
                        }
                        sleep(Duration::from_secs(6));
                    }
                });
            }
        });
        let mut times = times.into_inner().expect("no panic");
        times.sort_unstable();
        let at = |part: usize| times.get(times.len() * part / 100).copied().unwrap_or_default();
        println!(
            "{players} players: {} lists, half within {:?}, 99 % within {:?}, longest {:?}; {} errors; the numbers are \
             up to {} ms off",
            times.len(),
            at(50),
            at(99),
            times.last().copied().unwrap_or_default(),
            errors.load(Relaxed),
            wrong.load(Relaxed),
        );
    }
}

fn qr2_ping() -> &'static str {
    std::str::from_utf8(qr2::PING).expect("plain letters")
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let number = |at: usize, otherwise: usize| args.get(at).and_then(|text| text.parse().ok()).unwrap_or(otherwise);
    let mut server = Endpoints::at(args[1].parse().map_err(|_| io::ErrorKind::InvalidInput)?);
    if let Ok(ports) = std::env::var("FSW_WARRIORSPY_PORTS") {
        let ports: Vec<u16> = ports.split(',').filter_map(|port| port.parse().ok()).collect();
        [server.master, server.natneg, server.account, server.chat, server.list] =
            ports.try_into().map_err(|_| io::ErrorKind::InvalidInput)?;
    }
    let (hosts, players, seconds) = (number(4, 100), number(5, 100), number(6, 30) as u64);
    let (stop, challenges) = (AtomicBool::new(false), AtomicU64::new(0));
    let test = &Test { server, title: args[2].clone(), key: args[3].clone().into_bytes(), stop, challenges };
    scope(|scope| {
        for host in 0..hosts {
            scope.spawn(move || test.host(host));
        }
        let start = Instant::now();
        loop {
            sleep(Duration::from_millis(500));
            let (took, listed, measured, worst) = test.look(0)?;
            println!(
                "{:4.1} s: {listed} games, {measured} measured, up to {worst} ms off, in {took:?}",
                start.elapsed().as_secs_f32()
            );
            if measured == hosts || start.elapsed() > Duration::from_secs(20) {
                break;
            }
        }
        test.crowd(players, seconds);
        println!("the same, while one address asks without a pause:");
        let (asked, answered, lists) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
        let over = AtomicBool::new(false);
        std::thread::scope(|rude| {
            for thread in 0..2 {
                let (asked, answered, lists, over) = (&asked, &answered, &lists, &over);
                rude.spawn(move || {
                    let server = Endpoints { local: local(72, 0), timeout: Duration::from_millis(1), ..test.server };
                    let question = [&[9, 0, 0, 0, 0], test.title.as_bytes(), &[0]].concat();
                    let Ok(socket) = server.udp(server.master) else { return };
                    let patient = Endpoints { timeout: Duration::from_secs(2), ..server };
                    while !over.load(Relaxed) {
                        if thread == 0 {
                            asked.fetch_add(1, Relaxed);
                            _ = socket.send(&question);
                            socket.set_nonblocking(true).ok();
                            while socket.recv(&mut [0; 64]).is_ok() {
                                answered.fetch_add(1, Relaxed);
                            }
                            sleep(Duration::from_micros(100));
                        } else if games(&patient, &test.title, &test.key, &[qr2_ping()]).is_ok() {
                            lists.fetch_add(1, Relaxed);
                        }
                    }
                });
            }
            test.crowd(players, seconds);
            over.store(true, Relaxed);
        });
        println!(
            "it asked {} times and got {} answers and {} lists",
            asked.load(Relaxed),
            answered.load(Relaxed),
            lists.load(Relaxed)
        );
        println!("{} challenges for {hosts} hosts", test.challenges.load(Relaxed));
        test.stop.store(true, Relaxed);
        Ok(())
    })
}
