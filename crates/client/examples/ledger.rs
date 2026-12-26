// SPDX-License-Identifier: MIT
//! Makes accounts, device keys, friendships and saves as fast as it can and writes down what the server confirmed.
//! After the server was killed, ran out of disk or lost its clock, `check` asks for everything on the list.
//!
//! ```text
//! cargo run --release -p warriorspy-client --example ledger -- 127.0.0.1 TITLE KEY run LEDGER WORKERS SECONDS
//! cargo run --release -p warriorspy-client --example ledger -- 127.0.0.1 TITLE KEY check LEDGER
//! ```

#![allow(clippy::unwrap_used)] // a tool for tests
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::net::Ipv4Addr;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use warriorspy_client::{Channel, Chat, Endpoints, Reply};
use warriorspy_proto::channel::op;

const PASSWORD: &[u8] = b"LEDGER123";

struct Book {
    server: Endpoints,
    title: String,
    key: Vec<u8>,
    file: Mutex<std::fs::File>,
    /// What happened, and how often: "create 0" is an account that was made.
    counts: Mutex<BTreeMap<String, u64>>,
    longest: Mutex<Duration>,
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Vec<u8> {
    (0..text.len() / 2).filter_map(|at| u8::from_str_radix(&text[2 * at..2 * at + 2], 16).ok()).collect()
}

fn refused(what: &str, status: u8) -> io::Error {
    io::Error::other(format!("{what} {status}"))
}

impl Book {
    fn note(&self, line: &str) {
        self.file.lock().unwrap().write_all(format!("{line}\n").as_bytes()).unwrap();
    }

    fn count(&self, what: String) {
        *self.counts.lock().unwrap().entry(what).or_default() += 1;
    }

    fn ask(&self, what: &str, op: u8, fields: &[&[u8]]) -> io::Result<Reply> {
        let start = Instant::now();
        let mut all = vec![self.title.as_bytes()];
        all.extend(fields);
        let reply = Channel::connect(&self.server, None).and_then(|mut channel| channel.request(op, &all));
        let mut longest = self.longest.lock().unwrap();
        *longest = longest.max(start.elapsed());
        drop(longest);
        self.count(match &reply {
            Ok(reply) => format!("{what} {}", reply.status),
            Err(error) => format!("{what} {:?}", error.kind()),
        });
        reply
    }

    fn done(&self, what: &str, op: u8, fields: &[&[u8]]) -> io::Result<Reply> {
        let reply = self.ask(what, op, fields)?;
        if reply.status == 0 { Ok(reply) } else { Err(refused(what, reply.status)) }
    }

    fn save(&self, nick: &str, data: &[u8]) -> io::Result<()> {
        let (size, sha) = (data.len().to_string(), Sha256::digest(data));
        self.note(&format!("try {nick} {}", hex(&sha)));
        let mut channel = Channel::connect(&self.server, None)?;
        let head: [&[u8]; 9] = [
            self.title.as_bytes(),
            nick.as_bytes(),
            PASSWORD,
            size.as_bytes(),
            &sha,
            b"Linux",
            b"9.0.0",
            b"Ledger",
            b"5",
        ];
        let mut status = channel.request(op::CLOUD_UPLOAD, &head)?.status;
        if status == 0 {
            channel.send(data)?;
            status = channel.reply()?.status;
        }
        self.count(format!("save {status}"));
        if status != 0 {
            return Err(refused("save", status));
        }
        self.note(&format!("save {nick} {}", hex(&sha)));
        Ok(())
    }

    fn chat(&self, nick: &str) -> io::Result<Chat> {
        let reply = self.done("ticket", op::LOGIN, &[nick.as_bytes(), PASSWORD])?;
        let mut chat = Chat::connect(&self.server, &self.title, &self.key)?;
        chat.sign_in(nick, &reply.fields[2])?;
        Ok(chat)
    }

    /// The answer to one `FRIEND` command: `:s 822 NAME OP STATUS ID`.
    fn friend(chat: &mut Chat, line: &str) -> io::Result<String> {
        chat.send(line)?;
        chat.until(" 822 ")?.pop().ok_or_else(|| io::ErrorKind::UnexpectedEof.into())
    }

    /// One player's first minutes; `before` is a player who is asked for friendship.
    fn play(&self, nick: &str, number: u64, before: Option<&str>) -> io::Result<()> {
        let name = nick.as_bytes();
        self.done("create", op::CREATE, &[name, PASSWORD, b"9.0.0", b"Linux"])?;
        self.note(&format!("account {nick}"));
        let key = |device: &[u8]| self.done("key", op::KEY, &[name, PASSWORD, b"9.0.0", b"Linux", device]);
        let (one, two) = (key(b"One")?, key(b"Two")?);
        self.note(&format!("key {nick} {}", hex(&one.fields[3])));
        self.done("end key", op::END_KEY, &[&two.fields[3]])?;
        self.note(&format!("ended {nick} {}", hex(&two.fields[3])));
        for turn in 0..2 {
            // Nothing that packs well: it is there to take room.
            let mut block = Sha256::digest(format!("{nick} {turn}"));
            let mut data = Vec::new();
            for _ in 0..400 + number % 400 {
                data.extend_from_slice(&block);
                block = Sha256::digest(block);
            }
            self.save(nick, &data)?;
        }
        if let Some(other) = before {
            let (mut me, mut them) = (self.chat(nick)?, self.chat(other)?);
            Self::friend(&mut me, &format!("FRIEND ADD {other}"))?;
            let answer = Self::friend(&mut them, &format!("FRIEND ADD {nick}"))?;
            self.count(format!("friend {}", answer.split(' ').nth(4).unwrap_or("?")));
            if answer.split(' ').nth(4) == Some("0") {
                self.note(&format!("friends {nick} {other}"));
            }
        }
        Ok(())
    }

    fn work(&self, worker: usize, seconds: u64) {
        let (begin, mut before) = (Instant::now(), None::<String>);
        let stamp = std::process::id();
        for turn in 0.. {
            if begin.elapsed() > Duration::from_secs(seconds) {
                return;
            }
            let nick = format!("L{stamp}x{worker}x{turn}");
            match self.play(&nick, turn * 100 + worker as u64, before.as_deref()) {
                Ok(()) => before = Some(nick),
                Err(error) => {
                    self.count(format!("stopped: {error}"));
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }

    /// What is on the list and not on the server; `sessions`: how many entries of each kind are asked for at most.
    fn check(&self, text: &str) -> io::Result<u64> {
        let (mut wrong, mut asked) = (0, 0);
        let mut saves: HashMap<&str, Vec<&str>> = HashMap::new();
        let mut fail = |what: &str| {
            println!("MISSING {what}");
            wrong += 1;
        };
        for line in text.lines() {
            let words: Vec<&str> = line.split(' ').collect();
            asked += 1;
            match words[..] {
                ["account", nick] => {
                    if self.ask("login", op::LOGIN, &[nick.as_bytes(), PASSWORD])?.status != 0 {
                        fail(line);
                    }
                }
                ["key", _, key] => {
                    if self.ask("with key", op::LOGIN, &[b"", &unhex(key)])?.status != 0 {
                        fail(line);
                    }
                }
                ["ended", _, key] => {
                    if self.ask("with ended key", op::LOGIN, &[b"", &unhex(key)])?.status != 2 {
                        fail(line);
                    }
                }
                ["try", nick, sha] => saves.entry(nick).or_default().push(sha),
                // The last confirmed save, or one that was sent after it.
                ["save", nick, sha] => saves.insert(nick, vec![sha]).map_or((), drop),
                ["friends", one, two] => {
                    let mut chat = self.chat(one)?;
                    let list = chat.until(" 821 ")?;
                    let found = list.iter().any(|line| {
                        let words: Vec<&str> = line.split(' ').collect();
                        words.get(1) == Some(&"820") && words.iter().any(|word| word.eq_ignore_ascii_case(two))
                    });
                    if !found {
                        fail(line);
                    }
                }
                _ => fail(line),
            }
        }
        for (nick, allowed) in saves {
            let reply = self.ask("info", op::CLOUD_INFO, &[nick.as_bytes(), PASSWORD])?;
            let sha = reply.fields.iter().find(|field| field.len() == 32).map(|field| hex(field));
            let confirmed = text.contains(&format!("save {nick} "));
            if !sha.as_deref().map_or(!confirmed, |sha| allowed.contains(&sha)) {
                fail(&format!("save of {nick}: {} {:?}, allowed {allowed:?}", reply.status, sha));
            }
        }
        println!("{asked} lines checked, {wrong} wrong");
        Ok(wrong)
    }
}

fn main() -> io::Result<()> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [ip, title, key, mode, path, more @ ..] = &words[..] else {
        panic!("ledger SERVER_IP TITLE KEY run|check LEDGER [WORKERS SECONDS]")
    };
    let ip = ip.parse().map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))?;
    let mut server = Endpoints { timeout: Duration::from_secs(30), ..Endpoints::at(ip) };
    server.local = Ipv4Addr::LOCALHOST;
    let ports = std::env::var("FSW_WARRIORSPY_PORTS").unwrap_or_default();
    let ports: Vec<u16> = ports.split(',').filter_map(|port| port.parse().ok()).collect();
    if let [master, natneg, account, chat, list, ..] = ports[..] {
        server = Endpoints { master, natneg, account, chat, list, ..server };
    }
    let file = Mutex::new(OpenOptions::new().append(true).create(true).open(path)?);
    let (counts, longest) = Default::default();
    let book = Book { server, title: title.clone(), key: key.clone().into_bytes(), file, counts, longest };
    let number = |at: usize, default: u64| more.get(at).and_then(|text| text.parse().ok()).unwrap_or(default);
    let mut wrong = 0;
    if mode == "run" {
        std::thread::scope(|scope| {
            for worker in 0..number(0, 4) as usize {
                let book = &book;
                scope.spawn(move || book.work(worker, number(1, 5)));
            }
        });
    } else {
        wrong = book.check(&std::fs::read_to_string(path)?)?;
    }
    for (what, count) in book.counts.lock().unwrap().iter() {
        println!("  {count:6} {what}");
    }
    println!("  longest answer {:.2} s", book.longest.lock().unwrap().as_secs_f64());
    std::process::exit(i32::from(wrong > 0))
}
