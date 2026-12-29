// SPDX-License-Identifier: MIT
//! A small blocking client for the WarriorSpy protocols (`docs/PROTOCOL.md`). The health check, the tests and the
//! load test use it, and it shows other projects how the pieces go together.
//!
//! ```no_run
//! use warriorspy_client::{Channel, Chat, Endpoints};
//! use warriorspy_proto::channel::{Status, op};
//!
//! let server = Endpoints::at("127.0.0.1".parse().unwrap());
//! let mut channel = Channel::connect(&server, None)?;
//! let reply = channel.request(op::LOGIN, &[b"mygame", b"Player", b"SECRET12"])?;
//! assert_eq!(reply.status, Status::Ok as u8);
//! let (nick, ticket) = (reply.text(1), reply.fields[2].clone());
//! let mut chat = Chat::connect(&server, "mygame", b"mykey")?;
//! chat.sign_in(&nick, &ticket)?;
//! chat.send("JOIN #GSP!mygame ")?;
//! # Ok::<(), std::io::Error>(())
//! ```

pub mod activity;

use socket2::{Domain, Protocol, Socket, Type};
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream, UdpSocket};
use std::time::{Duration, Instant};
use warriorspy_proto::channel::{self, Keys, message, parse_message};
use warriorspy_proto::gamespy::{ChatStream, ListCipher};
use warriorspy_proto::{natneg, qr2};

/// Where a server is.
#[derive(Clone, Copy, Debug)]
pub struct Endpoints {
    pub ip: Ipv4Addr,
    /// The own address to connect from; `UNSPECIFIED` lets the system choose.
    pub local: Ipv4Addr,
    /// UDP: host reports.
    pub master: u16,
    /// UDP: NAT negotiation and relay.
    pub natneg: u16,
    pub account: u16,
    pub chat: u16,
    pub list: u16,
    pub timeout: Duration,
}

impl Endpoints {
    /// The ports every public server uses.
    pub fn at(ip: Ipv4Addr) -> Self {
        let timeout = Duration::from_secs(10);
        let local = Ipv4Addr::UNSPECIFIED;
        Self { ip, local, master: 27900, natneg: 27901, account: 29901, chat: 6667, list: 28910, timeout }
    }

    /// A plain connection to one of the server's ports.
    pub fn tcp(&self, port: u16) -> io::Result<TcpStream> {
        let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
        socket.bind(&SocketAddr::from((self.local, 0)).into())?;
        socket.connect_timeout(&SocketAddr::from((self.ip, port)).into(), self.timeout)?;
        let stream = TcpStream::from(socket);
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;
        stream.set_nodelay(true)?;
        Ok(stream)
    }

    /// A UDP socket that talks to one of the server's ports.
    pub fn udp(&self, port: u16) -> io::Result<UdpSocket> {
        let socket = UdpSocket::bind((self.local, 0))?;
        socket.set_read_timeout(Some(self.timeout))?;
        socket.connect((self.ip, port))?;
        Ok(socket)
    }
}

fn random<const N: usize>() -> [u8; N] {
    let mut out = [0; N];
    getrandom::fill(&mut out).expect("the operating system's random source works");
    out
}

fn wrong(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// An answer of the account channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: u8,
    pub fields: Vec<Vec<u8>>,
}

impl Reply {
    /// A field as text; empty when it is missing.
    pub fn text(&self, at: usize) -> String {
        self.fields.get(at).map(|field| String::from_utf8_lossy(field).into_owned()).unwrap_or_default()
    }
}

/// One connection of the encrypted account channel.
pub struct Channel {
    stream: TcpStream,
    keys: Keys,
    /// The key the server showed. A client that is not a test must pin it.
    pub server_key: [u8; 32],
}

impl Channel {
    /// `pinned`: the server's public key as the client knows it.
    pub fn connect(server: &Endpoints, pinned: Option<&[u8; 32]>) -> io::Result<Self> {
        let mut stream = server.tcp(server.account)?;
        let secret = random();
        stream.write_all(&channel::client_hello(&secret))?;
        let mut hello = [0; channel::HELLO];
        stream.read_exact(&mut hello)?;
        let (server_key, keys) =
            channel::connect(&secret, &hello, pinned).map_err(|_| wrong("the server did not prove its key"))?;
        Ok(Self { stream, keys, server_key })
    }

    pub fn send(&mut self, plain: &[u8]) -> io::Result<()> {
        let record = self.keys.outbound.seal(plain);
        self.stream.write_all(&record)
    }

    pub fn receive(&mut self) -> io::Result<Vec<u8>> {
        let mut size = [0; 2];
        self.stream.read_exact(&mut size)?;
        let mut sealed = vec![0; usize::from(u16::from_be_bytes(size))];
        self.stream.read_exact(&mut sealed)?;
        self.keys.inbound.open(&sealed).ok_or_else(|| wrong("a damaged record"))
    }

    /// An answer made of fields.
    pub fn reply(&mut self) -> io::Result<Reply> {
        let plain = self.receive()?;
        let (status, fields) = parse_message(&plain).ok_or_else(|| wrong("a damaged answer"))?;
        Ok(Reply { status, fields: fields.into_iter().map(Into::into).collect() })
    }

    pub fn request(&mut self, op: u8, fields: &[&[u8]]) -> io::Result<Reply> {
        self.send(&message(op, fields))?;
        self.reply()
    }
}

/// One connection of the chat service.
pub struct Chat {
    stream: TcpStream,
    outbound: ChatStream,
    inbound: ChatStream,
    buffer: Vec<u8>,
}

impl Chat {
    /// `key`: the title's public protocol constant.
    pub fn connect(server: &Endpoints, title: &str, key: &[u8]) -> io::Result<Self> {
        let mut stream = server.tcp(server.chat)?;
        stream.write_all(format!("CRYPT des 1 {title}\r\n").as_bytes())?;
        let mut hello = Vec::new();
        while !hello.ends_with(b"\r\n") {
            let mut byte = [0];
            stream.read_exact(&mut byte)?;
            hello.push(byte[0]);
            if hello.len() > 256 {
                return Err(wrong("a chat greeting without an end"));
            }
        }
        let hello = String::from_utf8_lossy(&hello).into_owned();
        let words: Vec<&str> = hello.split_whitespace().collect();
        let [":s", "705", "*", to_server, to_client] = words[..] else { return Err(wrong("not a chat greeting")) };
        let cipher = |challenge: &str| ChatStream::new(challenge.as_bytes(), key);
        Ok(Self { outbound: cipher(to_server), inbound: cipher(to_client), stream, buffer: Vec::new() })
    }

    pub fn send(&mut self, line: &str) -> io::Result<()> {
        self.send_raw(format!("{line}\r\n").as_bytes())
    }

    /// Sends bytes that need not be a line.
    pub fn send_raw(&mut self, data: &[u8]) -> io::Result<()> {
        let mut data = data.to_vec();
        self.outbound.apply(&mut data);
        self.stream.write_all(&data)
    }

    /// The next line; an error when the server closed the connection or says nothing in time.
    pub fn line(&mut self) -> io::Result<String> {
        loop {
            if let Some(at) = self.buffer.windows(2).position(|pair| pair == b"\r\n") {
                let line = self.buffer.drain(..at + 2).take(at).collect::<Vec<u8>>();
                return String::from_utf8(line).map_err(|_| wrong("a line that is not UTF-8"));
            }
            let mut chunk = [0; 4096];
            let size = self.stream.read(&mut chunk)?;
            if size == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            self.inbound.apply(&mut chunk[..size]);
            self.buffer.extend_from_slice(&chunk[..size]);
        }
    }

    /// Reads up to and including the first line that contains `text`; all lines read.
    pub fn until(&mut self, text: &str) -> io::Result<Vec<String>> {
        let mut lines = Vec::new();
        loop {
            lines.push(self.line()?);
            if lines.last().is_some_and(|line| line.contains(text)) {
                return Ok(lines);
            }
        }
    }

    /// Signs in with a ticket from the account channel and takes the account's name.
    pub fn sign_in(&mut self, nick: &str, ticket: &[u8]) -> io::Result<()> {
        let ticket: String = ticket.iter().map(|byte| format!("{byte:02x}")).collect();
        self.send(&format!("LOGIN 1 * {ticket} :{nick}@warriorspy"))?;
        self.until(" 707 ")?;
        self.take_name(nick)
    }

    pub fn take_name(&mut self, nick: &str) -> io::Result<()> {
        self.send(&format!("NICK {nick}"))?;
        self.until(" 001 ").map(|_| ())
    }

    /// For options of the connection that this client knows nothing about.
    pub fn with_socket<R>(&self, work: impl FnOnce(&TcpStream) -> R) -> R {
        work(&self.stream)
    }

    /// For tests: no line may take longer than this.
    pub fn set_timeout(&mut self, timeout: Duration) -> io::Result<()> {
        self.stream.set_read_timeout(Some(timeout))
    }
}

/// A game on the list: its address and the requested values.
pub type Game = (SocketAddrV4, Vec<Vec<u8>>);

/// Asks for the game list; the games and the connection, on which [`invite`] may follow.
pub fn games(server: &Endpoints, title: &str, key: &[u8], columns: &[&str]) -> io::Result<(Vec<Game>, TcpStream)> {
    let mut stream = server.tcp(server.list)?;
    let seed: [u8; 8] = random::<8>().map(|byte| b'a' + byte % 26);
    let mut request = vec![0, 0, 0, 1, 3, 0, 0, 0, 0];
    request.extend_from_slice(format!("{title}\0{title}\0").as_bytes());
    request.extend_from_slice(&seed);
    request.extend_from_slice(b"\0");
    request.extend(columns.iter().flat_map(|name| format!("\\{name}").into_bytes()));
    request.extend_from_slice(&[0, 0, 0, 0, 0]);
    let size = u16::try_from(request.len()).map_err(|_| wrong("too many columns"))?;
    request[..2].copy_from_slice(&size.to_be_bytes());
    stream.write_all(&request)?;

    let mut head = [0; 2];
    stream.read_exact(&mut head)?;
    let mut salt = vec![0; usize::from(head[1] ^ 0xea)];
    stream.read_exact(&mut salt)?;
    let mut reader = Plain { cipher: ListCipher::new(&seed, key, &salt), stream: &mut stream };
    let mut own = [0; 7]; // the viewer's address and the number of columns
    reader.read(&mut own)?;
    for _ in 0..own[6] {
        reader.byte()?;
        reader.text()?;
    }
    reader.byte()?;
    let mut games = Vec::new();
    loop {
        let flags = reader.byte()?;
        let mut address = [0; 6];
        if flags == 0 {
            reader.read(&mut address[..4])?;
            return Ok((games, stream));
        }
        reader.read(&mut address)?;
        let game = endpoint(address);
        if flags & 0x02 != 0 {
            reader.read(&mut address)?; // the LAN address
        }
        let mut values = Vec::new();
        for _ in columns {
            reader.byte()?;
            values.push(reader.text()?);
        }
        games.push((game, values));
    }
}

fn endpoint(bytes: [u8; 6]) -> SocketAddrV4 {
    let [a, b, c, d, high, low] = bytes;
    SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), u16::from_be_bytes([high, low]))
}

struct Plain<'a> {
    stream: &'a mut TcpStream,
    cipher: ListCipher,
}

impl Plain<'_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<()> {
        self.stream.read_exact(out)?;
        self.cipher.decrypt(out);
        Ok(())
    }

    fn byte(&mut self) -> io::Result<u8> {
        let mut byte = [0];
        self.read(&mut byte)?;
        Ok(byte[0])
    }

    /// Up to the next zero byte.
    fn text(&mut self) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            match self.byte()? {
                0 => return Ok(out),
                byte => out.push(byte),
            }
        }
    }
}

/// The round trip to the server in milliseconds, rounded up: the shortest of `times` questions whether the service for
/// host reports is there. With the [`qr2::PING`] column of a listed game it makes a [`warriorspy_proto::way::Way`].
pub fn ping(server: &Endpoints, title: &str, times: usize) -> io::Result<u32> {
    let question = [&[9, 0, 0, 0, 0], title.as_bytes(), &[0]].concat();
    let (mut shortest, mut packet) = (None, [0; 64]);
    for _ in 0..times {
        // A socket each: the answer does not say which question it belongs to, and a late one would look quick.
        let socket = server.udp(server.master)?;
        let asked = Instant::now();
        socket.send(&question)?;
        match socket.recv(&mut packet) {
            Ok(size) if packet[..size].starts_with(&qr2::availability(true)[..6]) => {
                let trip = asked.elapsed();
                shortest = Some(shortest.map_or(trip, |known: Duration| known.min(trip)));
            }
            Ok(_) => return Err(wrong("not an answer")),
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(error) => return Err(error),
        }
    }
    let shortest = shortest.ok_or(io::ErrorKind::TimedOut)?;
    Ok(u32::try_from(shortest.as_micros().div_ceil(1000)).unwrap_or(u32::MAX))
}

/// Tells the host of a listed game, through the server, that this player wants to negotiate with `cookie`.
pub fn invite(list: &mut TcpStream, host: SocketAddrV4, cookie: [u8; 4]) -> io::Result<()> {
    let mut message = vec![0, 0x13, 0x02];
    natneg::push_endpoint(&mut message, host);
    message.extend_from_slice(&warriorspy_proto::NATNEG_MAGIC);
    message.extend_from_slice(&cookie);
    list.write_all(&message)
}

/// Lists a game: reports it, answers the challenge and waits for the confirmation.
pub fn host(socket: &UdpSocket, key: &[u8], instance: [u8; 4], values: &[(&str, &str)]) -> io::Result<()> {
    let mut report = vec![3];
    report.extend_from_slice(&instance);
    for (name, value) in values {
        report.extend_from_slice(format!("{name}\0{value}\0").as_bytes());
    }
    report.push(0);
    socket.send(&report)?;
    let mut packet = [0; 2048];
    let size = socket.recv(&mut packet)?;
    let challenge = packet[..size].strip_prefix(&[0xfe, 0xfd, 0x01]).and_then(|rest| rest.strip_prefix(&instance));
    let challenge = challenge.and_then(|rest| rest.strip_suffix(&[0])).ok_or_else(|| wrong("not a challenge"))?;
    let mut answer = vec![1];
    answer.extend_from_slice(&instance);
    answer.extend_from_slice(&warriorspy_proto::gamespy::qr2_response(challenge, key));
    answer.push(0);
    socket.send(&answer)?;
    let size = socket.recv(&mut packet)?;
    if packet[..size] == warriorspy_proto::qr2::registered(instance) { Ok(()) } else { Err(wrong("not listed")) }
}

/// A player's side of a relay session: what [`warriorspy_proto::natneg::relay_frame`] needs.
#[derive(Clone, Copy, Debug)]
pub struct Relay {
    pub token: natneg::Token,
    /// The key of the check that the server verifies on every frame.
    pub key: [u8; 32],
    /// The partner's X25519 key: the payloads are sealed between the players, the server cannot read them.
    pub partner: [u8; 32],
}

/// Registers `side` (0 guest, 1 host) of the negotiation `cookie` on a gameplay socket and asks for the relay until
/// the server has both players or `patience` ends.
pub fn relay(
    socket: &UdpSocket,
    title: &str,
    cookie: natneg::Cookie,
    side: u8,
    public: &[u8; 32],
    patience: Duration,
) -> io::Result<Relay> {
    let end = Instant::now() + patience;
    let before = socket.read_timeout()?;
    socket.set_read_timeout(Some(Duration::from_millis(250)))?;
    let mut packet = [0; 2048];
    while Instant::now() < end {
        // The server wants all three registrations of both sides; one socket may send them all.
        for kind in 0..3 {
            socket.send(&natneg::init(cookie, kind, side, None, title.as_bytes()))?;
        }
        socket.send(&natneg::relay_request(cookie, side, public, title.as_bytes()))?;
        while let Ok(size) = socket.recv(&mut packet) {
            let head = [&warriorspy_proto::NATNEG_MAGIC[..], &[2, natneg::RELAY_READY], &cookie, &[side]].concat();
            let Some(body) = packet[..size].strip_prefix(&head[..]).and_then(|body| body.first_chunk::<72>()) else {
                continue;
            };
            socket.set_read_timeout(before)?;
            return Ok(Relay {
                token: std::array::from_fn(|at| body[at]),
                key: std::array::from_fn(|at| body[8 + at]),
                partner: std::array::from_fn(|at| body[40 + at]),
            });
        }
    }
    Err(io::ErrorKind::TimedOut.into())
}
