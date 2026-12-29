// SPDX-License-Identifier: MIT
//! Runs the real program with a configuration, a database and an account key of its own on a loopback address.
#![allow(dead_code, clippy::unwrap_used)] // every test file uses another part of this

use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hasher, RandomState};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;
use warriorspy_client::{Channel, Chat, Endpoints, Reply};
use warriorspy_proto::channel::op;

pub const PROGRAM: &str = match option_env!("WARRIORSPY_OLD_PROGRAM") {
    // For making tests/data only: another release's program.
    Some(old) => old,
    None => env!("CARGO_BIN_EXE_warriorspy"),
};
pub const TITLE: &str = "testgame";
pub const KEY: &[u8] = b"TESTKEY";
pub const LOBBY: &str = "#GSP!testgame";

pub struct Server {
    pub folder: tempfile::TempDir,
    pub endpoints: Endpoints,
    pub web: u16,
    child: Option<Child>,
}

fn free(count: usize) -> Vec<u16> {
    // Both kinds of socket on the same number, held until every port is chosen. Below the numbers that outgoing
    // connections get: one of those could take the port before the server does.
    let mut held = Vec::new();
    while held.len() < count {
        let port = 10_000 + (RandomState::new().build_hasher().finish() % 22_000) as u16;
        let at = (Ipv4Addr::LOCALHOST, port);
        if let (Ok(tcp), Ok(udp)) = (TcpListener::bind(at), UdpSocket::bind(at)) {
            held.push((port, tcp, udp));
        }
    }
    held.iter().map(|(port, ..)| *port).collect()
}

impl Server {
    /// With the limits a real server has when its configuration says nothing.
    pub fn start_as_installed() -> Self {
        Self::start("# not even clients_per_ip and login_failures")
    }

    /// `more`: lines after the configuration, starting in `[limits]`; they go before the usual limits of the tests.
    pub fn start(more: &str) -> Self {
        let mut server = Self::prepare(more);
        server.run();
        server
    }

    pub fn prepare(more: &str) -> Self {
        let ports = free(6);
        let folder = tempfile::tempdir().unwrap();
        // Every test client comes from one address.
        let usual: String = ["clients_per_ip", "login_failures"]
            .iter()
            .filter(|key| !more.contains(*key))
            .map(|key| format!("{key}=10000\n"))
            .collect();
        let ini = format!(
            "[server]\nbind=127.0.0.1\nallow=any\ndatabase=accounts.sqlite3\nkey=account.key\nlog=server.log\n\
             password_cost=4\n[ports]\nmaster={}\nnatneg={}\naccount={}\nchat={}\nlist={}\n[web]\nbind=127.0.0.1\n\
             port={}\nsecure=0\n[games]\n{TITLE}={}\n[update]\nstatus_file=status.json\nrestart_file=restart.json\n\
             [limits]\n{usual}{more}\n",
            ports[0],
            ports[1],
            ports[2],
            ports[3],
            ports[4],
            ports[5],
            std::str::from_utf8(KEY).unwrap(),
        );
        std::fs::write(folder.path().join("server.ini"), ini).unwrap();
        let endpoints = Endpoints {
            local: Ipv4Addr::UNSPECIFIED,
            ip: Ipv4Addr::LOCALHOST,
            master: ports[0],
            natneg: ports[1],
            account: ports[2],
            chat: ports[3],
            list: ports[4],
            timeout: Duration::from_secs(10),
        };
        Self { folder, endpoints, web: ports[5], child: None }
    }

    /// Behind a reverse proxy, which names the visitors' addresses.
    pub fn start_behind_proxy(more: &str) -> Self {
        let mut server = Self::prepare(more);
        let ini = std::fs::read_to_string(server.path("server.ini")).unwrap();
        std::fs::write(server.path("server.ini"), ini.replace("secure=0", "secure=0\nproxy=1")).unwrap();
        server.run();
        server
    }

    pub fn run(&mut self) {
        // Another test may be trying one of the ports in this moment, to choose its own.
        let mut tries = 0;
        loop {
            let mut command = Command::new(PROGRAM);
            command.args(["run", "server.ini"]).current_dir(&self.folder).stdout(Stdio::piped());
            command.stderr(std::fs::File::create(self.path("stderr.txt")).unwrap());
            let mut child = command.spawn().unwrap();
            let mut line = String::new();
            BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
            if line.trim() == "WarriorSpy ready" {
                self.child = Some(child);
                return;
            }
            child.wait().unwrap();
            let said = std::fs::read_to_string(self.path("stderr.txt")).unwrap_or_default();
            assert!(said.contains("Address already in use") && tries < 20, "{line}{said}");
            tries += 1;
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.folder.path().join(name)
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.path("server.log")).unwrap_or_default()
    }

    pub fn pid(&self) -> u32 {
        self.child.as_ref().unwrap().id()
    }

    pub fn signal(&self, name: &str) {
        assert!(Command::new("kill").args([name, &self.pid().to_string()]).status().unwrap().success());
    }

    /// Ends it as a power cut does: at once.
    pub fn kill(&mut self) {
        if let Some(mut child) = self.child.take() {
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    /// Asks it to end; whether it said that all went well.
    pub fn stop(&mut self) -> bool {
        self.signal("-TERM");
        self.child.take().unwrap().wait().unwrap().success()
    }

    pub fn command(&self, arguments: &[&str]) -> Output {
        run(self.folder.path(), arguments, "")
    }

    pub fn register(&self, nick: &str, password: &str) -> Reply {
        self.ask(op::CREATE, nick, password)
    }

    pub fn ask(&self, op: u8, nick: &str, password: &str) -> Reply {
        let mut channel = Channel::connect(&self.endpoints, None).unwrap();
        channel.request(op, &[TITLE.as_bytes(), nick.as_bytes(), password.as_bytes()]).unwrap()
    }

    /// Signs in with the password and gets a key for a device.
    pub fn key(&self, nick: &str, password: &str, device: &str) -> Vec<u8> {
        let mut channel = Channel::connect(&self.endpoints, None).unwrap();
        let fields = [TITLE, nick, password, "0.3.0", "linux", device].map(str::as_bytes);
        let mut reply = channel.request(op::KEY, &fields).unwrap();
        assert_eq!((reply.status, reply.fields.len()), (0, 5), "{nick}");
        reply.fields.swap_remove(3)
    }

    /// A request that has a key in place of the password.
    pub fn with_key(&self, op: u8, key: &[u8]) -> Reply {
        let mut channel = Channel::connect(&self.endpoints, None).unwrap();
        channel.request(op, &[TITLE.as_bytes(), b"", key]).unwrap()
    }

    /// A chat connection signed in with a device's key.
    pub fn device(&self, key: &[u8]) -> Chat {
        let reply = self.with_key(op::LOGIN, key);
        assert_eq!(reply.status, 0);
        let mut chat = Chat::connect(&self.endpoints, TITLE, KEY).unwrap();
        chat.sign_in(&reply.text(1), &reply.fields[2]).unwrap();
        chat
    }

    /// A chat connection signed in to an account.
    pub fn player(&self, nick: &str, password: &str) -> Chat {
        let reply = self.ask(op::LOGIN, nick, password);
        assert_eq!(reply.status, 0, "{nick}: {}", reply.text(0));
        let mut chat = Chat::connect(&self.endpoints, TITLE, KEY).unwrap();
        chat.sign_in(&reply.text(1), &reply.fields[2]).unwrap();
        chat
    }

    /// One HTTP exchange: everything the site answers.
    pub fn http(&self, request: &str) -> String {
        let mut stream = TcpStream::connect((self.endpoints.ip, self.web)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut out = Vec::new();
        stream.read_to_end(&mut out).unwrap();
        String::from_utf8_lossy(&out).into_owned()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Runs the program in `folder`.
pub fn run(folder: &Path, arguments: &[&str], input: &str) -> Output {
    let mut command = Command::new(PROGRAM);
    command.args(arguments).current_dir(folder);
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    // A program that refuses its arguments may be gone before it reads anything.
    if let Err(error) = child.stdin.take().unwrap().write_all(input.as_bytes()) {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe, "{error}");
    }
    child.wait_with_output().unwrap()
}

pub fn text(output: &Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
}

/// A browser on the website: it keeps its cookies and sends every form with the page's token.
#[derive(Default)]
pub struct Browser {
    cookies: BTreeMap<String, String>,
    token: String,
}

impl Browser {
    /// The answer to a request; the token of the forms on it is remembered.
    pub fn send(&mut self, server: &Server, method: &str, path: &str, body: &str) -> String {
        let cookies: Vec<_> = self.cookies.iter().map(|(name, value)| format!("{name}={value}")).collect();
        let answer = server.http(&format!(
            "{method} {path} HTTP/1.1\r\nHost: x\r\nCookie: {}\r\nContent-Type: application/x-www-form-urlencoded\r\n\
             Content-Length: {}\r\n\r\n{body}",
            cookies.join("; "),
            body.len()
        ));
        for line in answer.lines().take_while(|line| !line.is_empty()) {
            if let Some(cookie) = line.strip_prefix("Set-Cookie: ") {
                let (name, value) = cookie.split(';').next().unwrap().split_once('=').unwrap();
                self.cookies.insert(name.into(), value.into());
            }
        }
        if let Some((_, rest)) = answer.split_once("name=\"csrf\" value=\"") {
            self.token = rest.split('"').next().unwrap().into();
        }
        answer
    }

    pub fn get(&mut self, server: &Server, path: &str) -> String {
        self.send(server, "GET", path, "")
    }

    /// Sends a form; the page it leads to.
    pub fn post(&mut self, server: &Server, path: &str, fields: &[(&str, &str)]) -> String {
        let mut body = format!("csrf={}", self.token);
        for (name, value) in fields {
            body += &format!("&{name}={value}");
        }
        let answer = self.send(server, "POST", path, &body);
        match answer.lines().find_map(|line| line.strip_prefix("Location: ")) {
            Some(next) => self.get(server, next),
            None => answer,
        }
    }

    pub fn sign_in(server: &Server, nick: &str, password: &str) -> Self {
        let mut browser = Self::default();
        browser.get(server, "/login");
        let page = browser.post(server, "/login", &[("nick", nick), ("password", password)]);
        assert!(page.contains("Sign out"), "{page}");
        browser
    }
}
