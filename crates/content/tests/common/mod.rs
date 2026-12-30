// SPDX-License-Identifier: MIT
//! Runs the real program with a folder of its own on a loopback address, and speaks to it.
#![allow(dead_code, clippy::unwrap_used)] // every test file uses another part of this

use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, TcpListener};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use warriorspy_client::{Channel, Endpoints};
use warriorspy_proto::content::{self, Description, File, Hash, PART, PIECE, Reader, Ticket, TicketKey, kind};

pub const PROGRAM: &str = env!("CARGO_BIN_EXE_warriorspy-content");
/// The main server's account key.
pub const MAIN: [u8; 32] = [7; 32];

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()
}

/// A port that nobody uses, below the numbers that outgoing connections get.
pub fn free_port() -> u16 {
    loop {
        let port = 10_000 + (RandomState::new().build_hasher().finish() % 22_000) as u16;
        if TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok() {
            return port;
        }
    }
}

pub struct Server {
    pub folder: tempfile::TempDir,
    pub port: u16,
    pub key: [u8; 32],
    child: Option<Child>,
}

impl Server {
    /// `more`: lines after the configuration, starting in `[limits]`.
    pub fn start(more: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let mut server = Self { folder, port: free_port(), key: [0; 32], child: None };
        let tickets = warriorspy::core::random::hex(&TicketKey::new(&MAIN).public());
        let usual: String = ["connections_per_ip", "handshakes_per_ip", "disk_free"]
            .iter()
            .zip([10_000, 10_000, 1])
            .filter(|(key, _)| !more.contains(*key))
            .map(|(key, value)| format!("{key}={value}\n"))
            .collect();
        let ini = format!(
            "[server]\nbind=127.0.0.1\nport={}\nkey=content.key\ndata=data\nlog=server.log\n[tickets]\nkey={tickets}\n\
             [update]\nstatus_file=status.json\n[limits]\n{usual}{more}\n",
            server.port
        );
        std::fs::write(server.path("content.ini"), ini).unwrap();
        server.run();
        let key = server.command(&["public-key", "content.ini"]);
        let key = String::from_utf8(key.stdout).unwrap();
        server.key = warriorspy::core::random::unhex(key.trim()).unwrap().try_into().unwrap();
        server
    }

    pub fn run(&mut self) {
        let mut command = Command::new(PROGRAM);
        command.args(["run", "content.ini"]).current_dir(&self.folder).stdout(Stdio::piped()).stderr(Stdio::null());
        let mut child = command.spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "WarriorSpy content ready", "{}", self.log());
        self.child = Some(child);
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.path("server.log")).unwrap_or_default()
    }

    pub fn command(&self, arguments: &[&str]) -> Output {
        Command::new(PROGRAM).args(arguments).current_dir(&self.folder).output().unwrap()
    }

    pub fn pid(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }

    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    pub fn stop(&mut self) -> bool {
        assert!(Command::new("kill").args(["-TERM", &self.pid().to_string()]).status().unwrap().success());
        self.child.take().unwrap().wait().unwrap().success()
    }

    pub fn ticket(&self, account: u64, room: u8) -> Ticket {
        Ticket {
            server: content::server_name(&self.key),
            issued: now(),
            expires: now() + 900,
            account,
            room: [room; 16],
            offers: true,
            hosts: false,
            pack_bytes: u64::MAX,
            day_up: u64::MAX,
            day_down: u64::MAX,
            title: "testgame".into(),
        }
    }

    /// A connection that said nothing yet.
    pub fn connect(&self) -> Client {
        let timeout = Duration::from_secs(10);
        let endpoints = Endpoints { account: self.port, timeout, ..Endpoints::at(Ipv4Addr::LOCALHOST) };
        Client { channel: Channel::connect(&endpoints, Some(&self.key)).unwrap() }
    }

    /// Shows a ticket; the connection and the first answer.
    pub fn enter(&self, ticket: &Ticket) -> (Client, Vec<u8>) {
        let mut client = self.connect();
        let sealed = TicketKey::new(&MAIN).sign(ticket);
        client.send(kind::HELLO, &[&[content::VERSION], &sealed]);
        let answer = client.next();
        (client, answer)
    }

    pub fn player(&self, account: u64, room: u8) -> Client {
        let (client, answer) = self.enter(&self.ticket(account, room));
        assert_eq!(answer[0], kind::WELCOME, "{answer:?}");
        client
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Bytes that are the same for the same `seed` and do not repeat.
pub fn noise(seed: u64, size: usize) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut out = Vec::with_capacity(size + 8);
    while out.len() < size {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend_from_slice(&state.to_le_bytes());
    }
    out.truncate(size);
    out
}

pub struct Pack {
    pub files: Vec<Vec<u8>>,
    pub known: Description,
    pub text: Vec<u8>,
    pub id: Hash,
}

impl Pack {
    pub fn of(files: Vec<Vec<u8>>) -> Self {
        let pieces = files.iter().flat_map(|file| file.chunks(PIECE)).map(content::hash).collect();
        let entry = |(at, file): (usize, &Vec<u8>)| File {
            name: format!("folder/file {at}"),
            size: file.len() as u64,
            hash: content::hash(file),
        };
        let known = Description { files: files.iter().enumerate().map(entry).collect(), pieces };
        let text = known.encode();
        Self { id: content::hash(&text), files, known, text }
    }

    pub fn piece(&self, at: usize) -> &[u8] {
        self.files.iter().flat_map(|file| file.chunks(PIECE)).nth(at).unwrap()
    }

    pub fn pieces(&self) -> usize {
        self.known.pieces.len()
    }
}

pub struct Client {
    pub channel: Channel,
}

impl Client {
    pub fn send(&mut self, kind: u8, parts: &[&[u8]]) {
        self.channel.send(&content::message(kind, parts)).unwrap();
    }

    pub fn next(&mut self) -> Vec<u8> {
        self.channel.receive().unwrap()
    }

    /// The next message of a kind; others are skipped. A refusal that is not looked for is an error.
    pub fn until(&mut self, wanted: u8) -> Vec<u8> {
        loop {
            let message = self.next();
            if message[0] == wanted {
                return message[1..].to_vec();
            }
            assert_ne!(message[0], kind::REFUSED, "{message:?}");
        }
    }

    /// Why the server refuses something: number and reason.
    pub fn refused(&mut self) -> (u32, u8) {
        let body = self.until(kind::REFUSED);
        (u32::from_be_bytes(body[..4].try_into().unwrap()), body[4])
    }

    pub fn announce(&mut self, number: u32, pack: &Pack) {
        self.send(kind::OFFER, &[&number.to_be_bytes(), &pack.id, &(pack.text.len() as u32).to_be_bytes()]);
        for part in pack.text.chunks(PART) {
            self.send(kind::TEXT, &[&number.to_be_bytes(), part]);
        }
    }

    pub fn send_piece(&mut self, number: u32, at: u32, bytes: &[u8]) {
        for (part, bytes) in bytes.chunks(PART).enumerate() {
            let place = (part * PART) as u32;
            self.send(kind::PIECE, &[&number.to_be_bytes(), &at.to_be_bytes(), &place.to_be_bytes(), bytes]);
        }
    }

    /// Offers a pack and sends what the server asks for until it has everything; the pieces it asked for.
    pub fn offer(&mut self, number: u32, pack: &Pack) -> Vec<u32> {
        self.announce(number, pack);
        let mut sent = Vec::new();
        loop {
            let message = self.next();
            let mut body = Reader(&message[1..]);
            match message[0] {
                kind::WANT => {
                    assert_eq!(body.u32(), Some(number));
                    while let Some(at) = body.u32() {
                        self.send_piece(number, at, pack.piece(at as usize));
                        sent.push(at);
                    }
                }
                kind::STORED => {
                    let (_, stored, all) = (body.u32(), body.u32(), body.u32());
                    if stored == all {
                        return sent;
                    }
                }
                kind::REFUSED => panic!("refused: {message:?}"),
                _ => {}
            }
        }
    }

    pub fn need(&mut self, number: u32, id: &Hash) -> Description {
        self.send(kind::NEED, &[&number.to_be_bytes(), id]);
        let head = self.until(kind::PACK);
        let size = u32::from_be_bytes(head[4..8].try_into().unwrap()) as usize;
        let mut text = Vec::new();
        while text.len() < size {
            text.extend_from_slice(&self.until(kind::TEXT)[4..]);
        }
        assert_eq!(content::hash(&text), *id);
        Description::decode(&text).unwrap()
    }

    pub fn ask(&mut self, number: u32, pieces: &[u32]) {
        let list: Vec<u8> = pieces.iter().flat_map(|at| at.to_be_bytes()).collect();
        self.send(kind::ASK, &[&number.to_be_bytes(), &list]);
    }

    /// The next whole piece: which one, and its bytes.
    pub fn piece(&mut self, known: &Description) -> (u32, Vec<u8>) {
        let (sizes, mut bytes) = (known.sizes(), Vec::new());
        loop {
            let part = self.until(kind::PIECE);
            let mut body = Reader(&part);
            let (_, at, place) = (body.u32().unwrap(), body.u32().unwrap(), body.u32().unwrap());
            assert_eq!(place as usize, bytes.len());
            bytes.extend_from_slice(body.0);
            if bytes.len() == sizes[at as usize] as usize {
                assert_eq!(content::hash(&bytes), known.pieces[at as usize]);
                return (at, bytes);
            }
        }
    }

    /// Fetches a whole pack, 16 pieces ahead.
    pub fn fetch(&mut self, number: u32, id: &Hash) -> usize {
        let known = self.need(number, id);
        let all = known.pieces.len() as u32;
        let ahead = all.min(16);
        self.ask(number, &(0..ahead).collect::<Vec<_>>());
        let (mut asked, mut bytes) = (ahead, 0);
        for _ in 0..all {
            bytes += self.piece(&known).1.len();
            if asked < all {
                self.ask(number, &[asked]);
                asked += 1;
            }
        }
        bytes
    }

    /// Whether the server closed the connection.
    pub fn is_over(&mut self) -> bool {
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until {
            if self.channel.receive().is_err() {
                return true;
            }
        }
        false
    }
}
