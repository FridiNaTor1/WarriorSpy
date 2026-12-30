// SPDX-License-Identifier: MIT
//! The WarriorSpy wire formats, without any input or output of their own: every function takes bytes and returns
//! bytes, so the server, a client and the fuzz targets share one implementation. `docs/PROTOCOL.md` describes them.
//!
//! - [`seal`]: X25519, ChaCha20-Poly1305 and HKDF as the encrypted account channel uses them
//! - [`channel`]: the account channel's handshake, records, operations and field lists
//! - [`content`]: the content server's tickets, packs and messages
//! - [`gamespy`]: the stream ciphers and challenge transforms of the original Peer, QR2 and master list protocols
//! - [`qr2`]: host reports on UDP 27900 and the list answers on TCP 28910
//! - [`natneg`]: NAT negotiation and the relay on UDP 27901
//! - [`way`]: how good a connection will be, from the round trips to the server

pub mod channel;
pub mod content;
pub mod gamespy;
pub mod natneg;
pub mod qr2;
pub mod seal;
pub mod way;

/// The number every NAT negotiation packet starts with.
pub const NATNEG_MAGIC: [u8; 6] = [0xfd, 0xfc, 0x1e, 0x66, 0x6a, 0xb2];

/// Printable ASCII, at most 255 bytes: the fields of the original protocols.
pub fn is_field(bytes: &[u8]) -> bool {
    bytes.len() <= 255 && bytes.iter().all(|c| (0x20..=0x7e).contains(c))
}

/// A title's protocol name: 1 to 31 lower-case letters, digits and underscores.
pub fn is_title_name(bytes: &[u8]) -> bool {
    (1..=31).contains(&bytes.len()) && bytes.iter().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}
