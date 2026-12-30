// SPDX-License-Identifier: MIT
//! The encrypted account channel (TCP 29901): handshake, sealed records, operations and field lists.
//!
//! ```text
//! client: "WSA1", ephemeral X25519 key e (32)
//! server: static key S (32), ephemeral key E (32), confirmation tag (16)
//! th = SHA-256("WSA1" e S E)
//! keys = HKDF-SHA256(X25519(E, e) X25519(S, e), salt th, "WarriorSpy account v1", 64):
//!        client-to-server key, server-to-client key
//! ```
//!
//! The tag seals an empty message with the server's key (nonce 0, data th): only the holder of S can make it, and a
//! client checks S against the key it pinned before it sends a password. Then come records: a length (2 bytes, big
//! endian) and a ChaCha20-Poly1305 ciphertext. The client's records count from 0, the server's from 1.

use crate::seal::{self, TAG};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub const MAGIC: [u8; 4] = *b"WSA1";
const INFO: &[u8] = b"WarriorSpy account v1";
/// The server's part of the handshake: static key, ephemeral key, confirmation tag.
pub const HELLO: usize = 32 + 32 + TAG;
/// The largest request record (the first one of a connection).
pub const MAX_REQUEST: usize = 512;
/// The most plaintext one cross-save record carries.
pub const CLOUD_CHUNK: usize = 60_000;

/// The first byte of a request.
///
/// Numbers 1 to 127 belong to the services of the core; a title's own module gets 128 to 255.
pub mod op {
    pub const CREATE: u8 = 1;
    pub const LOGIN: u8 = 2;
    pub const CLOUD_INFO: u8 = 3;
    pub const CLOUD_UPLOAD: u8 = 4;
    pub const CLOUD_DOWNLOAD: u8 = 5;
    pub const CLOUD_DELETE: u8 = 6;
    pub const NEWS: u8 = 7;
    /// Sign in with the password and get a key for this device.
    pub const KEY: u8 = 8;
    /// Give a device's key back: it ends.
    pub const END_KEY: u8 = 9;
    /// Where the services are, if not where the game knows them to be.
    pub const WHERE: u8 = 10;
    /// Leaderboards: hand in the result of one game.
    pub const BOARD_RESULT: u8 = 11;
    /// Leaderboards: read lines of a board.
    pub const BOARD_READ: u8 = 12;
    /// A game says what its player does in it.
    pub const PLAYING: u8 = 13;
    /// Read achievements, or add a machine's.
    pub const ACHIEVEMENTS: u8 = 14;
    /// What one player plays.
    pub const PLAYER: u8 = 15;
    /// What the friends play.
    pub const FRIENDS: u8 = 16;
    /// Who may see what the player plays.
    pub const PRIVACY: u8 = 17;
    /// The picture a player chose in this game, a number, and those of the friends.
    pub const AVATAR: u8 = 18;
    /// A ticket for the content server, for a room the player is in.
    pub const CONTENT: u8 = 19;
    /// Cross-save: what is there for several titles, with the games' descriptions.
    pub const CLOUD_LIST: u8 = 20;
    /// Score boards: hand in a score.
    pub const SCORE: u8 = 21;
    /// Score boards: read lines of a board.
    pub const SCORES: u8 = 22;
    /// Another password or name for the account, or its end.
    pub const MANAGE: u8 = 23;
    /// The first operation a title's module may define.
    pub const MODULE: u8 = 128;
}

/// The first byte of a reply.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Status {
    Ok = 0,
    BadRequest = 1,
    /// Unknown name or wrong password.
    Denied = 2,
    Taken = 3,
    /// Too many attempts.
    Limited = 4,
    Full = 5,
    /// The title is unknown here, or its service is switched off.
    Disabled = 6,
    TooLarge = 7,
    Empty = 8,
    /// An administrator disabled the account.
    Suspended = 9,
    /// The client is older than the server's minimum; fields: newest, minimum.
    UpdateRequired = 10,
    /// A result that no game can have: handing it in again changes nothing.
    Implausible = 11,
    /// A result of a board or content that the server's configuration does not list, or not yet: keep it for later.
    NotCounted = 12,
    /// Another cross-save is there than the one that was to be replaced; its fields follow.
    Changed = 13,
}

/// Adds one field (a length byte and at most 255 bytes) to a request or reply.
pub fn push_field(out: &mut Vec<u8>, value: &[u8]) {
    let value = &value[..value.len().min(255)];
    out.push(value.len() as u8);
    out.extend_from_slice(value);
}

/// A request or reply: its first byte and fields.
pub fn message(first: u8, fields: &[&[u8]]) -> Vec<u8> {
    let mut out = vec![first];
    for field in fields {
        push_field(&mut out, field);
    }
    out
}

/// The first byte and the fields after it, or `None` when it is empty or the lengths do not add up.
pub fn parse_message(plain: &[u8]) -> Option<(u8, Vec<&[u8]>)> {
    let (&first, mut rest) = plain.split_first()?;
    let mut fields = Vec::new();
    while let Some((&size, tail)) = rest.split_first() {
        let (field, tail) = tail.split_at_checked(usize::from(size))?;
        fields.push(field);
        rest = tail;
    }
    Some((first, fields))
}

/// One direction of a channel: the key and the number of the next record.
pub struct Direction {
    key: Zeroizing<[u8; 32]>,
    counter: u64,
}

impl Direction {
    /// The next record as it goes on the wire, with its length.
    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let sealed = seal::seal(&self.key, &seal::record_nonce(self.counter), plain, b"");
        self.counter += 1;
        let size = u16::try_from(sealed.len()).expect("records stay below 64 KiB");
        let mut out = Vec::with_capacity(2 + sealed.len());
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(&sealed);
        out
    }

    /// The plaintext of the next record (without its length), or `None` when it is damaged.
    pub fn open(&mut self, sealed: &[u8]) -> Option<Vec<u8>> {
        let plain = seal::open(&self.key, &seal::record_nonce(self.counter), sealed, b"");
        self.counter += 1;
        plain
    }
}

/// Both directions as one side sees them.
pub struct Keys {
    pub inbound: Direction,
    pub outbound: Direction,
}

struct Derived {
    to_server: Zeroizing<[u8; 32]>,
    to_client: Zeroizing<[u8; 32]>,
    transcript: [u8; 32],
}

fn derive(client: &[u8; 32], fixed: &[u8; 32], ephemeral: &[u8; 32], first: &[u8; 32], second: &[u8; 32]) -> Derived {
    let transcript: [u8; 32] = Sha256::new()
        .chain_update(MAGIC)
        .chain_update(client)
        .chain_update(fixed)
        .chain_update(ephemeral)
        .finalize()
        .into();
    let mut shared = Zeroizing::new([0; 64]);
    shared[..32].copy_from_slice(first);
    shared[32..].copy_from_slice(second);
    let keys = Zeroizing::new(seal::hkdf64(&*shared, &transcript, INFO));
    let half = |at: usize| Zeroizing::new(<[u8; 32]>::try_from(&keys[at..at + 32]).expect("32 bytes"));
    Derived { to_server: half(0), to_client: half(32), transcript }
}

/// The server's side: its hello and keys, or `None` for a client key that gives no shared secret.
pub fn accept(secret: &[u8; 32], ephemeral: &[u8; 32], client: &[u8; 32]) -> Option<([u8; HELLO], Keys)> {
    let (fixed, public) = (seal::public_key(secret), seal::public_key(ephemeral));
    let first = Zeroizing::new(seal::x25519(ephemeral, client)?);
    let second = Zeroizing::new(seal::x25519(secret, client)?);
    let derived = derive(client, &fixed, &public, &first, &second);
    let tag = seal::seal(&derived.to_client, &seal::record_nonce(0), b"", &derived.transcript);
    let mut hello = [0; HELLO];
    hello[..32].copy_from_slice(&fixed);
    hello[32..64].copy_from_slice(&public);
    hello[64..].copy_from_slice(&tag);
    let keys = Keys {
        inbound: Direction { key: derived.to_server, counter: 0 },
        outbound: Direction { key: derived.to_client, counter: 1 },
    };
    Some((hello, keys))
}

/// Why a client refuses a server's hello.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelloError {
    /// The server showed another key than the pinned one.
    OtherKey,
    /// The server did not prove that it holds the key it showed.
    NoProof,
}

/// The client's side: the first bytes to send for an ephemeral `secret`.
pub fn client_hello(secret: &[u8; 32]) -> [u8; 36] {
    let mut out = [0; 36];
    out[..4].copy_from_slice(&MAGIC);
    out[4..].copy_from_slice(&seal::public_key(secret));
    out
}

/// The client's side: checks the server's hello (against `pinned`, if given); its static key and the keys.
pub fn connect(
    secret: &[u8; 32],
    hello: &[u8; HELLO],
    pinned: Option<&[u8; 32]>,
) -> Result<([u8; 32], Keys), HelloError> {
    let fixed: [u8; 32] = hello[..32].try_into().expect("32 bytes");
    let public: [u8; 32] = hello[32..64].try_into().expect("32 bytes");
    if pinned.is_some_and(|key| *key != fixed) {
        return Err(HelloError::OtherKey);
    }
    let first = Zeroizing::new(seal::x25519(secret, &public).ok_or(HelloError::NoProof)?);
    let second = Zeroizing::new(seal::x25519(secret, &fixed).ok_or(HelloError::NoProof)?);
    let derived = derive(&seal::public_key(secret), &fixed, &public, &first, &second);
    seal::open(&derived.to_client, &seal::record_nonce(0), &hello[64..], &derived.transcript)
        .ok_or(HelloError::NoProof)?;
    let keys = Keys {
        inbound: Direction { key: derived.to_client, counter: 1 },
        outbound: Direction { key: derived.to_server, counter: 0 },
    };
    Ok((fixed, keys))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_agree() {
        let (secret, ephemeral, client) = ([7; 32], [8; 32], [9; 32]);
        let sent = client_hello(&client);
        let (hello, mut server) = accept(&secret, &ephemeral, sent[4..].try_into().unwrap()).unwrap();
        let (key, mut keys) = connect(&client, &hello, None).ok().unwrap();
        assert_eq!(key, seal::public_key(&secret));
        for text in [b"one".as_slice(), b"two"] {
            let record = keys.outbound.seal(text);
            assert_eq!(usize::from(u16::from_be_bytes([record[0], record[1]])), record.len() - 2);
            assert_eq!(server.inbound.open(&record[2..]).unwrap(), text);
            let record = server.outbound.seal(text);
            assert_eq!(keys.inbound.open(&record[2..]).unwrap(), text);
        }
        let mut record = keys.outbound.seal(b"three");
        record[4] ^= 1;
        assert_eq!(server.inbound.open(&record[2..]), None);
        assert_eq!(connect(&client, &hello, Some(&[1; 32])).err(), Some(HelloError::OtherKey));
        let mut forged = hello;
        forged[70] ^= 1;
        assert_eq!(connect(&client, &forged, None).err(), Some(HelloError::NoProof));
        assert!(accept(&secret, &ephemeral, &[0; 32]).is_none());
    }

    #[test]
    fn messages() {
        let made = message(op::LOGIN, &[b"game", b"", b"pw"]);
        assert_eq!(made, b"\x02\x04game\x00\x02pw");
        assert_eq!(parse_message(&made), Some((2, vec![b"game".as_slice(), b"", b"pw"])));
        assert_eq!(parse_message(&made[..made.len() - 1]), None);
        assert_eq!(parse_message(b""), None);
        assert_eq!(parse_message(b"\x07"), Some((7, vec![])));
    }
}
