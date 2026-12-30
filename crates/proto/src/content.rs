// SPDX-License-Identifier: MIT
//! The content server's formats: tickets, the description of a pack and the messages of a connection.
//! `docs/CONTENT.md` describes them.
//!
//! A connection begins with the account channel's handshake ([`crate::channel`]) and the content server's own key.
//! Then every record in either direction is one message: a kind and its body. Numbers are big endian.

use crate::channel;
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use sha2::{Digest, Sha256};
use std::ops::Range;
use zeroize::Zeroizing;

/// The version a client names in [`kind::HELLO`].
pub const VERSION: u8 = 1;
/// The bytes of a piece. Only the last one of a file is smaller.
pub const PIECE: usize = 256 * 1024;
/// The most bytes of a piece in one message.
pub const PART: usize = 16 * 1024;
/// The largest message.
pub const MAX_MESSAGE: usize = 32 * 1024;
/// The most files of a pack.
pub const MAX_FILES: usize = 4096;
/// The longest description: 25 GiB of pieces or so.
pub const MAX_DESCRIPTION: usize = 4 << 20;
/// The most pieces a client may have asked for and not received.
pub const MAX_ASKED: usize = 64;

pub type Hash = [u8; 32];

pub fn hash(bytes: &[u8]) -> Hash {
    Sha256::digest(bytes).into()
}

/// The first byte of a message. Whoever does not know a kind skips the message.
pub mod kind {
    /// Client: version (1), ticket.
    pub const HELLO: u8 = 0x01;
    /// Client: a newer ticket for the same room.
    pub const TICKET: u8 = 0x02;
    /// Client: I have this pack: number (4), id (32), bytes of the description (4). [`TEXT`] follows.
    pub const OFFER: u8 = 0x03;
    /// Client: number (4), id (32): the room has this pack no more.
    pub const WITHDRAW: u8 = 0x04;
    /// Client: I need this pack: number (4), id (32).
    pub const NEED: u8 = 0x05;
    /// Client: number (4), pieces (4 each): send these.
    pub const ASK: u8 = 0x06;
    /// Client: number (4): I need no more of it.
    pub const DONE: u8 = 0x07;
    /// Client: the most bytes a second to send me (8); 0: no limit.
    pub const SPEED: u8 = 0x08;
    /// Client: up to 16 bytes that come back at once as [`PONG`].
    pub const PING: u8 = 0x09;
    /// Client: forget everything that this account offered, in every room.
    pub const FORGET: u8 = 0x0a;
    /// Both: number (4), some bytes of a description, in order.
    pub const TEXT: u8 = 0x10;
    /// Both: number (4), piece (4), place in the piece (4), bytes.
    pub const PIECE: u8 = 0x11;
    /// Server: seconds the ticket still counts (4), bytes the account may still send and get today (8, 8).
    pub const WELCOME: u8 = 0x81;
    /// Server: number (4), pieces (4 each): send these, in this order.
    pub const WANT: u8 = 0x82;
    /// Server: number (4), pieces it has (4), of how many (4).
    pub const STORED: u8 = 0x83;
    /// Server: number (4), bytes of the description (4). [`TEXT`] follows.
    pub const PACK: u8 = 0x84;
    /// Server: number (4; 0: the connection), why (1), seconds after which it is worth another try (4; 0: never).
    pub const REFUSED: u8 = 0x85;
    /// Server: the bytes of a [`PING`].
    pub const PONG: u8 = 0x86;
}

/// Why the content server refuses something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Refusal {
    BadRequest = 1,
    /// The ticket is not valid here, or no longer.
    Ticket = 2,
    /// The ticket does not allow it.
    NotAllowed = 3,
    TooLarge = 4,
    /// No room on the disk, or no place for another connection.
    Full = 5,
    /// The account's allowance for today is used up.
    Limited = 6,
    /// An administrator blocked it.
    Blocked = 7,
    /// The pack was taken back.
    Gone = 8,
    /// What came does not have the hash it should have.
    Damaged = 9,
}

/// A message.
pub fn message(kind: u8, parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + parts.iter().map(|part| part.len()).sum::<usize>());
    out.push(kind);
    parts.iter().for_each(|part| out.extend_from_slice(part));
    out
}

/// Reads a message's body from the front.
#[derive(Clone, Copy)]
pub struct Reader<'a>(pub &'a [u8]);

impl<'a> Reader<'a> {
    pub fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count)?;
        self.0 = rest;
        Some(taken)
    }

    pub fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|[byte]| byte)
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_be_bytes)
    }

    pub fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_be_bytes)
    }
}

/// What a ticket allows. The main server signs it; a content server believes it and asks nobody.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    /// The content server it is for: the first bytes of its key's hash.
    pub server: [u8; 8],
    /// Unix time.
    pub issued: u64,
    pub expires: u64,
    pub account: u64,
    /// Names one room for as long as it is open. Another room of the same name has another number.
    pub room: [u8; 16],
    /// The account may offer packs to the room, not only get them.
    pub offers: bool,
    /// The account opened the room, or is its host now: it may take back what others offered.
    pub hosts: bool,
    /// The most bytes of one pack, and of a day in each direction.
    pub pack_bytes: u64,
    pub day_up: u64,
    pub day_down: u64,
    pub title: String,
}

const TICKET_MAGIC: &[u8; 4] = b"WST1";
const TICKET_KEY: &[u8] = b"WarriorSpy content tickets v1";
const SIGNATURE: usize = 64;

/// The name of a content server in tickets.
pub fn server_name(key: &[u8; 32]) -> [u8; 8] {
    hash(key)[..8].try_into().expect("8 bytes")
}

/// The key that signs tickets, made from the main server's account key: one secret to keep, and this one is good for
/// nothing else.
pub struct TicketKey(SigningKey);

impl TicketKey {
    pub fn new(account_key: &[u8; 32]) -> Self {
        let bytes = Zeroizing::new(crate::seal::hkdf64(account_key, b"", TICKET_KEY));
        let seed = Zeroizing::new(<[u8; 32]>::try_from(&bytes[..32]).expect("32 bytes"));
        Self(SigningKey::from_bytes(&seed))
    }

    /// What content servers know it by.
    pub fn public(&self) -> [u8; 32] {
        self.0.verifying_key().to_bytes()
    }

    pub fn sign(&self, ticket: &Ticket) -> Vec<u8> {
        let mut out = ticket.encode();
        let signature = self.0.sign(&out);
        out.extend_from_slice(&signature.to_bytes());
        out
    }
}

impl Ticket {
    fn encode(&self) -> Vec<u8> {
        let title = &self.title.as_bytes()[..self.title.len().min(31)];
        let mut out = TICKET_MAGIC.to_vec();
        out.extend_from_slice(&self.server);
        for number in [self.issued, self.expires, self.account] {
            out.extend_from_slice(&number.to_be_bytes());
        }
        out.extend_from_slice(&self.room);
        out.push(u8::from(self.offers) | u8::from(self.hosts) << 1);
        for number in [self.pack_bytes, self.day_up, self.day_down] {
            out.extend_from_slice(&number.to_be_bytes());
        }
        out.push(title.len() as u8);
        out.extend_from_slice(title);
        out
    }

    /// The ticket, when one of `keys` signed it. Its server and its time are the caller's to check.
    pub fn open(sealed: &[u8], keys: &[[u8; 32]]) -> Option<Self> {
        let (plain, signature) = sealed.split_at_checked(sealed.len().checked_sub(SIGNATURE)?)?;
        let mut read = Reader(plain);
        if read.take(4)? != TICKET_MAGIC {
            return None;
        }
        let signature = Signature::from_bytes(signature.try_into().ok()?);
        let signed = |key: &[u8; 32]| {
            VerifyingKey::from_bytes(key).is_ok_and(|key| key.verify_strict(plain, &signature).is_ok())
        };
        if !keys.iter().any(signed) {
            return None;
        }
        let server = read.array()?;
        let (issued, expires, account) = (read.u64()?, read.u64()?, read.u64()?);
        let (room, flags) = (read.array()?, read.u8()?);
        let (pack_bytes, day_up, day_down) = (read.u64()?, read.u64()?, read.u64()?);
        let size = read.u8()?;
        let title = read.take(size.into()).filter(|title| crate::is_title_name(title))?;
        let title = std::str::from_utf8(title).ok()?.to_owned();
        let (offers, hosts) = (flags & 1 != 0, flags & 2 != 0);
        Some(Self { server, issued, expires, account, room, offers, hosts, pack_bytes, day_up, day_down, title })
    }
}

/// A file of a pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct File {
    /// For the players and their games. The server makes no path of it.
    pub name: String,
    pub size: u64,
    pub hash: Hash,
}

/// What a pack is: its files and the hashes of their pieces.
///
/// ```text
/// "WSP1" | number of files (2) | for each file: size (8), SHA-256 (32), length of the name (1), name | for each piece: SHA-256 (32)
/// ```
///
/// The hash of the description is the pack's id: whoever has the id from the host can check everything else.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Description {
    pub files: Vec<File>,
    /// Those of the first file, then those of the second...
    pub pieces: Vec<Hash>,
}

const PACK_MAGIC: &[u8; 4] = b"WSP1";

/// How many pieces a file of `size` bytes has.
pub fn pieces_of(size: u64) -> u64 {
    size.div_ceil(PIECE as u64)
}

impl Description {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = PACK_MAGIC.to_vec();
        out.extend_from_slice(&(self.files.len() as u16).to_be_bytes());
        for file in &self.files {
            out.extend_from_slice(&file.size.to_be_bytes());
            out.extend_from_slice(&file.hash);
            out.push(file.name.len() as u8);
            out.extend_from_slice(file.name.as_bytes());
        }
        self.pieces.iter().for_each(|piece| out.extend_from_slice(piece));
        out
    }

    /// The description, when it is one: every length adds up and nothing is left over.
    pub fn decode(text: &[u8]) -> Option<Self> {
        let mut read = Reader(text);
        if text.len() > MAX_DESCRIPTION || read.take(4)? != PACK_MAGIC {
            return None;
        }
        let count = usize::from(u16::from_be_bytes(read.array()?));
        if !(1..=MAX_FILES).contains(&count) {
            return None;
        }
        let (mut files, mut pieces) = (Vec::with_capacity(count), 0u64);
        for _ in 0..count {
            let (size, hash, length) = (read.u64()?, read.array()?, read.u8()?);
            let name = std::str::from_utf8(read.take(length.into())?).ok()?;
            if name.is_empty() || name.chars().any(char::is_control) {
                return None;
            }
            pieces = pieces.checked_add(pieces_of(size)).filter(|&pieces| pieces <= (MAX_DESCRIPTION / 32) as u64)?;
            files.push(File { name: name.into(), size, hash });
        }
        let (pieces, rest) = read.0.as_chunks::<32>().0.split_at_checked(pieces as usize)?;
        (rest.is_empty() && read.0.len() == pieces.len() * 32).then(|| Self { files, pieces: pieces.to_vec() })
    }

    /// All bytes of the files. `decode` has checked that they do not overflow.
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }

    /// The bytes of each piece.
    pub fn sizes(&self) -> Vec<u32> {
        let mut out = Vec::with_capacity(self.pieces.len());
        for file in &self.files {
            for piece in 0..pieces_of(file.size) {
                out.push((file.size - piece * PIECE as u64).min(PIECE as u64) as u32);
            }
        }
        out
    }

    /// The pieces of file number `at`.
    pub fn pieces_in(&self, at: usize) -> Range<usize> {
        let first: u64 = self.files[..at].iter().map(|file| pieces_of(file.size)).sum();
        first as usize..(first + pieces_of(self.files[at].size)) as usize
    }
}

/// The reply to [`channel::op::CONTENT`]: where the content server is, its key, the ticket, seconds it counts.
pub fn grant(host: &str, port: u16, key: &[u8; 32], ticket: &[u8], seconds: u64) -> Vec<u8> {
    let (port, seconds) = (port.to_string(), seconds.to_string());
    let fields = [host.as_bytes(), port.as_bytes(), key, ticket, seconds.as_bytes()];
    channel::message(channel::Status::Ok as u8, &fields)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ticket() -> Ticket {
        Ticket {
            server: server_name(&[3; 32]),
            issued: 1000,
            expires: 1900,
            account: 42,
            room: [9; 16],
            offers: true,
            hosts: false,
            pack_bytes: 1 << 30,
            day_up: 5,
            day_down: 6,
            title: "mygame".into(),
        }
    }

    #[test]
    fn only_signed_tickets_open() {
        let key = TicketKey::new(&[7; 32]);
        let sealed = key.sign(&ticket());
        assert!(sealed.len() <= 255, "it fits in a field");
        assert_eq!(Ticket::open(&sealed, &[[1; 32], key.public()]), Some(ticket()));
        assert_eq!(Ticket::open(&sealed, &[TicketKey::new(&[8; 32]).public()]), None);
        assert_eq!(Ticket::open(&sealed, &[]), None);
        for at in 0..sealed.len() {
            let mut changed = sealed.clone();
            changed[at] ^= 1;
            assert_eq!(Ticket::open(&changed, &[key.public()]), None, "byte {at}");
            assert_eq!(Ticket::open(&sealed[..at], &[key.public()]), None, "{at} bytes");
        }
        let longest = Ticket { title: "a".repeat(31), ..ticket() };
        assert!(key.sign(&longest).len() <= 255);
    }

    fn pack() -> Description {
        let file = |name: &str, size| File { name: name.into(), size, hash: [size as u8; 32] };
        let files = vec![file("map.json", 10), file("empty", 0), file("a/b.png", PIECE as u64 * 2 + 1)];
        Description { files, pieces: (0..4).map(|n| [n; 32]).collect() }
    }

    #[test]
    fn descriptions() {
        let text = pack().encode();
        assert_eq!(Description::decode(&text), Some(pack()));
        assert_eq!(pack().sizes(), [10, PIECE as u32, PIECE as u32, 1]);
        assert_eq!((pack().pieces_in(0), pack().pieces_in(1), pack().pieces_in(2)), (0..1, 1..1, 1..4));
        assert_eq!(pack().bytes(), 11 + 2 * PIECE as u64);
        for size in 0..text.len() {
            assert_eq!(Description::decode(&text[..size]), None, "{size} bytes");
        }
        assert_eq!(Description::decode(&[&text[..], &[0]].concat()), None);
        assert_eq!(Description::decode(&[&text[..], &[0; 32]].concat()), None);
    }

    #[test]
    fn descriptions_that_lie() {
        let mut huge = pack();
        huge.files[1].size = u64::MAX;
        assert_eq!(Description::decode(&huge.encode()), None);
        for name in ["", "a\nb", "a\0"] {
            let mut bad = pack();
            bad.files[0].name = name.into();
            assert_eq!(Description::decode(&bad.encode()), None, "{name:?}");
        }
        assert_eq!(Description::decode(b"WSP1\0\0"), None);
        assert_eq!(Description::decode(b"WSP1\xff\xff"), None);
    }
}
