// SPDX-License-Identifier: MIT
//! Many accounts that exist already (`Load0`, `Load1`, ... with the password `LOADTEST1`) sign in at once, as after
//! a restart. Some of them then open and leave a room as fast as they may, which every friend's list shows, while a
//! last one measures how long its own requests take. It ends when standard input does, so that the server can be
//! stopped with everyone on it.
//!
//! ```text
//! cargo run --release -p warriorspy-client --example crowd -- 127.0.0.1 TITLE KEY PLAYERS ACTORS SECONDS
//! ```

use std::io::{self, Read};
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Duration, Instant};
use warriorspy_client::{Channel, Chat, Endpoints};
use warriorspy_proto::channel::op;

struct Crowd {
    server: Endpoints,
    title: String,
    key: Vec<u8>,
    ready: AtomicU64,
    lists: AtomicU64,
    closed: AtomicU64,
}

impl Crowd {
    fn at(&self, number: usize) -> Endpoints {
        Endpoints { local: Ipv4Addr::new(127, 70, (number / 250) as u8, (number % 250) as u8 + 1), ..self.server }
    }

    fn sign_in(&self, number: usize) -> io::Result<Chat> {
        let (server, nick) = (self.at(number), format!("Load{number}"));
        let fields = [self.title.as_bytes(), nick.as_bytes(), b"LOADTEST1"];
        let reply = Channel::connect(&server, None)?.request(op::LOGIN, &fields)?;
        let ticket = reply.fields.get(2).ok_or_else(|| io::Error::other(format!("status {}", reply.status)))?;
        let mut chat = Chat::connect(&server, &self.title, &self.key)?;
        chat.sign_in(&nick, ticket)?;
        chat.send(&format!("JOIN #GSP!{} ", self.title))?;
        chat.until(" 366 ")?;
        self.ready.fetch_add(1, Relaxed);
        Ok(chat)
    }

    fn player(&self, number: usize, acts: bool, until: Instant) -> io::Result<()> {
        let mut chat = self.sign_in(number)?;
        chat.set_timeout(Duration::from_millis(if acts { 1 } else { 1000 }))?;
        let (mut turn, mut next) = (number, Instant::now());
        loop {
            match chat.line() {
                Ok(line) if line.contains(" 821 ") => drop(self.lists.fetch_add(1, Relaxed)),
                Ok(_) => {}
                Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
                Err(error) => {
                    self.closed.fetch_add(1, Relaxed);
                    return Err(error);
                }
            }
            if acts && Instant::now() >= next && Instant::now() < until {
                next = Instant::now() + Duration::from_millis(55);
                turn += 1;
                let room = format!("#GSP!{}!M{number:08}M", self.title);
                chat.send(&if turn % 2 == 0 { format!("JOIN {room} ") } else { format!("PART {room}") })?;
            }
        }
    }
}

fn show(what: &str, mut times: Vec<f64>) {
    times.sort_by(f64::total_cmp);
    let at = |part: f64| times.get(((times.len() as f64 - 1.0) * part) as usize).copied().unwrap_or(f64::NAN);
    println!(
        "  {what:8} {:4} times: half {:7.1} ms  99 % {:7.1}  longest {:7.1}",
        times.len(),
        at(0.5),
        at(0.99),
        at(1.0)
    );
}

fn main() -> io::Result<()> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [ip, title, key, more @ ..] = &words[..] else { panic!("crowd SERVER_IP TITLE KEY PLAYERS ACTORS SECONDS") };
    let number = |at: usize, default: usize| more.get(at).and_then(|text| text.parse().ok()).unwrap_or(default);
    let (players, actors, seconds) = (number(0, 100), number(1, 1), number(2, 10) as u64);
    let ip = ip.parse().map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut server = Endpoints { timeout: Duration::from_secs(90), ..Endpoints::at(ip) };
    let ports = std::env::var("FSW_WARRIORSPY_PORTS").unwrap_or_default();
    let ports: Vec<u16> = ports.split(',').filter_map(|port| port.parse().ok()).collect();
    if let [master, natneg, account, chat, list, ..] = ports[..] {
        server = Endpoints { master, natneg, account, chat, list, ..server };
    }
    let (ready, lists, closed) = Default::default();
    let crowd = Arc::new(Crowd { server, title: title.clone(), key: key.clone().into_bytes(), ready, lists, closed });
    let begin = Instant::now();
    let until = begin + Duration::from_secs(seconds + 60);
    for n in 0..players - 1 {
        let crowd = crowd.clone();
        std::thread::spawn(move || {
            if let Err(error) = crowd.player(n, n < actors, until)
                && crowd.closed.load(Relaxed) < 5
            {
                eprintln!("player {n}: {error}");
            }
        });
    }
    while crowd.ready.load(Relaxed) < players as u64 - 1 && begin.elapsed() < Duration::from_secs(100) {
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("{} of {} signed in after {:.1} s", crowd.ready.load(Relaxed), players - 1, begin.elapsed().as_secs_f64());
    let mut chat = crowd.sign_in(players - 1)?;
    let (mut own, mut news) = (Vec::new(), Vec::new());
    let (begin, before) = (Instant::now(), crowd.lists.load(Relaxed));
    while begin.elapsed() < Duration::from_secs(seconds) {
        let start = Instant::now();
        chat.send("FRIEND ADD nobody")?;
        chat.until(" 822 ")?;
        own.push(start.elapsed().as_secs_f64() * 1000.0);
        let start = Instant::now();
        Channel::connect(&crowd.at(players), None)?.request(op::NEWS, &[title.as_bytes(), b"0.3.0"]).ok();
        news.push(start.elapsed().as_secs_f64() * 1000.0);
        std::thread::sleep(Duration::from_millis(600));
    }
    show("friends", own);
    show("news", news);
    let lists = (crowd.lists.load(Relaxed) - before) as f64 / seconds as f64;
    println!("  {lists:.0} lists a second were sent, {} connections closed", crowd.closed.load(Relaxed));
    io::stdin().read_to_end(&mut Vec::new())?;
    println!("  at the end {} connections had been closed", crowd.closed.load(Relaxed));
    Ok(())
}
