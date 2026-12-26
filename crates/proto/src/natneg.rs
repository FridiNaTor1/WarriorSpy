// SPDX-License-Identifier: MIT
//! NAT negotiation on UDP 27901 (the original INIT / CONNECT exchange), the reported UPnP port and the encrypted
//! relay's requests and frames on the same port.
//!
//! Every packet starts with [`crate::NATNEG_MAGIC`], the version byte 2 and the kind.

use crate::NATNEG_MAGIC;
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use std::net::{Ipv4Addr, SocketAddrV4};
use subtle::ConstantTimeEq;

const VERSION: u8 = 2;
pub const INIT: u8 = 0x00;
pub const INIT_ACK: u8 = 0x01;
pub const CONNECT: u8 = 0x05;
pub const RELAY_REQUEST: u8 = 0x40;
pub const RELAY_READY: u8 = 0x41;
pub const RELAY_OFFER: u8 = 0x42;
pub const MAPPED_PORT: u8 = 0x43;
pub const RELAY_DATA: u8 = 0x44;

/// Magic, version, kind, token (8), side (1), counter (8).
pub const RELAY_HEADER: usize = 25;
/// The players' own ChaCha20-Poly1305 tag at the end of a frame's payload.
pub const RELAY_TAG: usize = 16;
/// The server's check of a frame: HMAC-SHA256 with the side's key, cut to 16 bytes.
pub const RELAY_MAC: usize = 16;
/// The largest game datagram a frame carries.
pub const RELAY_LIMIT: usize = 1400;

/// The longest packet of a negotiation: room for what later versions may add.
const LONGEST: usize = 256;

pub type Cookie = [u8; 4];
pub type Token = [u8; 8];

/// A packet a client may send. `side` is 0 for the guest and 1 for the host.
#[derive(Debug, PartialEq, Eq)]
pub enum Packet<'a> {
    Init {
        cookie: Cookie,
        /// The bytes the acknowledgement repeats.
        echo: [u8; 13],
        /// 0 the gameplay socket, 1 the negotiation socket, 2 the one that carries the LAN endpoint.
        kind: u8,
        side: u8,
        lan: Option<SocketAddrV4>,
        title: &'a [u8],
    },
    MappedPort {
        cookie: Cookie,
        side: u8,
        port: u16,
        title: &'a [u8],
    },
    RelayRequest {
        cookie: Cookie,
        side: u8,
        key: [u8; 32],
        title: &'a [u8],
    },
    RelayData {
        token: Token,
        side: u8,
        counter: u64,
    },
}

/// The kind of a negotiation packet, or `None` when it is none.
pub fn kind(packet: &[u8]) -> Option<u8> {
    (packet.len() >= 8 && packet[..6] == NATNEG_MAGIC && packet[6] == VERSION).then(|| packet[7])
}

fn array<const N: usize>(packet: &[u8], at: usize) -> Option<[u8; N]> {
    packet.get(at..at + N)?.try_into().ok()
}

fn endpoint(packet: &[u8], at: usize) -> Option<SocketAddrV4> {
    let ip: [u8; 4] = array(packet, at)?;
    Some(SocketAddrV4::new(Ipv4Addr::from(ip), u16::from_be_bytes(array(packet, at + 4)?)))
}

/// The title at `at`, up to the zero byte that ends it. What a later version of the games adds after it is ignored.
fn title(packet: &[u8], at: usize) -> Option<&[u8]> {
    let rest = packet.get(at..)?;
    let size = rest.iter().position(|&byte| byte == 0)?;
    (packet.len() <= LONGEST).then(|| &rest[..size])
}

/// Reads a client's packet; `None` for anything malformed.
pub fn parse(packet: &[u8]) -> Option<Packet<'_>> {
    let size = packet.len();
    match kind(packet)? {
        INIT => {
            if size < 22 {
                return None;
            }
            let (kind, side) = (packet[12], packet[13]);
            if kind > 2 || side > 1 {
                return None;
            }
            let lan = if kind == 2 && packet[15..19] != [0; 4] { endpoint(packet, 15) } else { None };
            Some(Packet::Init {
                cookie: array(packet, 8)?,
                echo: array(packet, 8)?,
                kind,
                side,
                lan,
                title: title(packet, 21)?,
            })
        }
        MAPPED_PORT => {
            if size < 18 || packet[12] > 1 {
                return None;
            }
            let port = u16::from_be_bytes(array(packet, 14)?);
            (port != 0).then_some(Packet::MappedPort {
                cookie: array(packet, 8)?,
                side: packet[12],
                port,
                title: title(packet, 16)?,
            })
        }
        RELAY_REQUEST => {
            // packet[13] is for flags; those this server does not know mean nothing.
            if size < 47 || packet[12] > 1 {
                return None;
            }
            Some(Packet::RelayRequest {
                cookie: array(packet, 8)?,
                side: packet[12],
                key: array(packet, 14)?,
                title: title(packet, 46)?,
            })
        }
        RELAY_DATA => {
            const SMALLEST: usize = RELAY_HEADER + RELAY_TAG + RELAY_MAC;
            if !(SMALLEST..=SMALLEST + RELAY_LIMIT).contains(&size) || packet[16] > 1 {
                return None;
            }
            Some(Packet::RelayData {
                token: array(packet, 8)?,
                side: packet[16],
                counter: u64::from_be_bytes(array(packet, 17)?),
            })
        }
        _ => None,
    }
}

fn head(kind: u8) -> Vec<u8> {
    let mut out = NATNEG_MAGIC.to_vec();
    out.extend_from_slice(&[VERSION, kind]);
    out
}

/// A client's INIT.
pub fn init(cookie: Cookie, kind: u8, side: u8, lan: Option<SocketAddrV4>, title: &[u8]) -> Vec<u8> {
    let mut out = head(INIT);
    out.extend_from_slice(&cookie);
    out.extend_from_slice(&[kind, side, 1]);
    push_endpoint(&mut out, lan.unwrap_or(SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0)));
    out.extend_from_slice(title);
    out.push(0);
    out
}

/// A client's relay request with its X25519 key for this session.
pub fn relay_request(cookie: Cookie, side: u8, key: &[u8; 32], title: &[u8]) -> Vec<u8> {
    let mut out = head(RELAY_REQUEST);
    out.extend_from_slice(&cookie);
    out.extend_from_slice(&[side, 0]);
    out.extend_from_slice(key);
    out.extend_from_slice(title);
    out.push(0);
    out
}

/// The server's answer to an INIT.
pub fn init_ack(echo: &[u8; 13]) -> Vec<u8> {
    let mut out = head(INIT_ACK);
    out.extend_from_slice(echo);
    out
}

/// Where a player should punch to.
pub fn connect(cookie: Cookie, partner: SocketAddrV4) -> Vec<u8> {
    let mut out = head(CONNECT);
    out.extend_from_slice(&cookie);
    push_endpoint(&mut out, partner);
    out.extend_from_slice(&[0, 0]);
    out
}

/// Tells a player that the partner asked for the relay.
pub fn relay_offer(cookie: Cookie, side: u8) -> Vec<u8> {
    let mut out = head(RELAY_OFFER);
    out.extend_from_slice(&cookie);
    out.push(side);
    out
}

/// The relay session for one side: token, the side's frame key and the partner's X25519 key.
pub fn relay_ready(cookie: Cookie, side: u8, token: Token, key: &[u8; 32], partner: &[u8; 32]) -> Vec<u8> {
    let mut out = head(RELAY_READY);
    out.extend_from_slice(&cookie);
    out.push(side);
    out.extend_from_slice(&token);
    out.extend_from_slice(key);
    out.extend_from_slice(partner);
    out
}

fn mac(key: &[u8; 32], body: &[u8]) -> [u8; RELAY_MAC] {
    let mut hmac = Hmac::<Sha256>::new_from_slice(key).expect("HMAC takes keys of any length");
    hmac.update(body);
    let full = hmac.finalize().into_bytes();
    std::array::from_fn(|i| full[i])
}

/// A relay frame: `sealed` is the payload already sealed for the partner.
pub fn relay_frame(token: Token, side: u8, counter: u64, key: &[u8; 32], sealed: &[u8]) -> Vec<u8> {
    let mut out = head(RELAY_DATA);
    out.extend_from_slice(&token);
    out.push(side);
    out.extend_from_slice(&counter.to_be_bytes());
    out.extend_from_slice(sealed);
    let check = mac(key, &out);
    out.extend_from_slice(&check);
    out
}

/// Whether a relay frame carries the right check for `key`.
pub fn relay_frame_valid(key: &[u8; 32], frame: &[u8]) -> bool {
    frame.split_last_chunk::<RELAY_MAC>().is_some_and(|(body, check)| mac(key, body).ct_eq(check).into())
}

/// Appends an address and port in network byte order.
pub fn push_endpoint(out: &mut Vec<u8>, address: SocketAddrV4) {
    out.extend_from_slice(&address.ip().octets());
    out.extend_from_slice(&address.port().to_be_bytes());
}

/// A window of 64 counters, so a captured frame cannot be sent again.
#[derive(Default, Debug)]
pub struct ReplayWindow {
    highest: u64,
    seen: u64,
}

impl ReplayWindow {
    /// Whether `counter` is new; it counts as seen afterwards.
    pub fn accept(&mut self, counter: u64) -> bool {
        if counter == 0 {
            return false;
        }
        if counter > self.highest {
            let shift = counter - self.highest;
            self.seen = if shift >= 64 { 1 } else { self.seen << shift | 1 };
            self.highest = counter;
            return true;
        }
        let age = self.highest - counter;
        if age >= 64 || self.seen >> age & 1 == 1 {
            return false;
        }
        self.seen |= 1 << age;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAN: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(192, 168, 1, 5), 6500);

    #[test]
    fn init_round_trip() {
        let packet = init([1, 2, 3, 4], 2, 1, Some(LAN), b"fswps2pal");
        let Some(Packet::Init { cookie, echo, kind: 2, side: 1, lan, title }) = parse(&packet) else { panic!() };
        assert_eq!((cookie, lan, title), ([1, 2, 3, 4], Some(LAN), b"fswps2pal".as_slice()));
        assert_eq!(init_ack(&echo)[8..], packet[8..21]);
        // the LAN endpoint counts only in the kind that carries it
        assert!(matches!(parse(&init([0; 4], 0, 1, Some(LAN), b"x")), Some(Packet::Init { lan: None, .. })));
        for damaged in [&packet[..21], &packet[..packet.len() - 1], &[0; 30], b""] {
            assert_eq!(parse(damaged), None);
        }
    }

    #[test]
    fn mapped_port() {
        let mut packet = head(MAPPED_PORT);
        packet.extend_from_slice(b"\x01\x02\x03\x04\x01\x00\x19\x64fswps2pal\0");
        assert_eq!(
            parse(&packet),
            Some(Packet::MappedPort { cookie: [1, 2, 3, 4], side: 1, port: 6500, title: b"fswps2pal" })
        );
        packet[14] = 0;
        packet[15] = 0;
        assert_eq!(parse(&packet), None);
    }

    #[test]
    fn relay_frames() {
        let request = relay_request([9; 4], 1, &[5; 32], b"t");
        assert_eq!(parse(&request), Some(Packet::RelayRequest { cookie: [9; 4], side: 1, key: [5; 32], title: b"t" }));
        let frame = relay_frame([7; 8], 1, 77, &[3; 32], &[0; 16]);
        assert_eq!(frame.len(), RELAY_HEADER + RELAY_TAG + RELAY_MAC);
        assert_eq!(parse(&frame), Some(Packet::RelayData { token: [7; 8], side: 1, counter: 77 }));
        assert!(relay_frame_valid(&[3; 32], &frame) && !relay_frame_valid(&[4; 32], &frame));
        assert_eq!(parse(&frame[..frame.len() - 1]), None);
        let large = relay_frame([7; 8], 0, 1, &[3; 32], &[0; RELAY_LIMIT + RELAY_TAG]);
        assert!(parse(&large).is_some());
        let larger = relay_frame([7; 8], 0, 1, &[3; 32], &[0; RELAY_LIMIT + RELAY_TAG + 1]);
        assert_eq!(parse(&larger), None);
    }

    #[test]
    fn packets_may_grow() {
        let request = relay_request([9; 4], 1, &[5; 32], b"t");
        for flags in [1, 0x80, 0xff] {
            let mut later = request.clone();
            later[13] = flags;
            later.extend_from_slice(b"more\x01\x02");
            assert_eq!(parse(&later), parse(&request), "{flags}");
        }
        let packet = init([1, 2, 3, 4], 2, 1, Some(LAN), b"mygame");
        assert_eq!(parse(&[&packet[..], b"more"].concat()), parse(&packet));
        assert_eq!(parse(&[&packet[..], &[0; 300]].concat()), None);
    }

    #[test]
    fn replay_window() {
        let mut window = ReplayWindow::default();
        assert!(!window.accept(0));
        assert!(window.accept(1) && !window.accept(1));
        assert!(window.accept(70) && !window.accept(6) && window.accept(7) && !window.accept(7));
        assert!(window.accept(69) && window.accept(u64::MAX) && !window.accept(70));
        assert!(window.accept(u64::MAX - 63) && !window.accept(u64::MAX - 64));
    }
}
