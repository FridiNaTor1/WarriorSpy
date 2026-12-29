// SPDX-License-Identifier: MIT
//! Host reports (QR2 on UDP 27900) and the list requests and answers of TCP 28910.

use crate::gamespy::ListCipher;
use crate::natneg::push_endpoint;
use crate::{NATNEG_MAGIC, is_field};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};

/// A host's instance key: the same host after its NAT moved it to another port.
pub type Instance = [u8; 4];
/// The keys and values a host reports.
pub type Info = HashMap<Vec<u8>, Vec<u8>>;

/// The largest report the server reads.
pub const MAX_PACKET: usize = 2048;
const MAX_PARTS: usize = 80;
const MAX_COLUMNS: usize = 32;

/// A packet to UDP 27900.
#[derive(Debug, PartialEq, Eq)]
pub enum Packet<'a> {
    /// Is the service up for this title?
    Available {
        title: &'a [u8],
    },
    /// The host's keys and values.
    Report {
        instance: Instance,
        info: Info,
    },
    /// The answer to the server's challenge.
    Answer {
        instance: Instance,
        answer: &'a [u8],
    },
    KeepAlive {
        instance: Instance,
    },
    /// The host has the message with this number ([`forward`]).
    Received {
        instance: Instance,
        number: [u8; 4],
    },
}

/// Reads a packet; `None` for anything malformed or unknown.
pub fn parse(packet: &[u8]) -> Option<Packet<'_>> {
    if !(5..=MAX_PACKET).contains(&packet.len()) {
        return None;
    }
    let instance: Instance = packet[1..5].try_into().ok()?;
    let payload = &packet[5..];
    match packet[0] {
        1 => Some(Packet::Answer { instance, answer: payload }),
        3 => {
            let parts: Vec<&[u8]> = payload.split(|&c| c == 0).take(MAX_PARTS + 1).collect();
            if parts.len() > MAX_PARTS || !parts.iter().all(|part| is_field(part)) {
                return None;
            }
            let info = parts.as_chunks().0.iter().map(|[key, value]| (key.to_vec(), value.to_vec())).collect();
            Some(Packet::Report { instance, info })
        }
        7 => Some(Packet::Received { instance, number: *payload.first_chunk()? }),
        8 => Some(Packet::KeepAlive { instance }),
        9 => Some(Packet::Available { title: &payload[..payload.len().saturating_sub(1)] }),
        _ => None,
    }
}

/// The answer to [`Packet::Available`].
pub fn availability(known: bool) -> Vec<u8> {
    vec![0xfe, 0xfd, 0x09, 0, 0, 0, u8::from(!known)]
}

/// The server's challenge to a new or changed host.
pub fn challenge(instance: Instance, text: &[u8]) -> Vec<u8> {
    let mut out = vec![0xfe, 0xfd, 0x01];
    out.extend_from_slice(&instance);
    out.extend_from_slice(text);
    out.push(0);
    out
}

/// Tells a host that it is listed.
pub fn registered(instance: Instance) -> Vec<u8> {
    let mut out = vec![0xfe, 0xfd, 0x0a];
    out.extend_from_slice(&instance);
    out
}

/// Passes a guest's negotiation message to the host.
pub fn forward(instance: Instance, number: [u8; 4], message: &[u8]) -> Vec<u8> {
    let mut out = vec![0xfe, 0xfd, 0x06];
    out.extend_from_slice(&instance);
    out.extend_from_slice(&number);
    out.extend_from_slice(message);
    out
}

/// A list request, without its two length bytes.
#[derive(Debug, PartialEq, Eq)]
pub struct ListRequest<'a> {
    pub title: &'a [u8],
    pub seed: [u8; 8],
    pub columns: Vec<&'a [u8]>,
}

/// The sizes a list request may announce (they count the two length bytes).
pub const LIST_REQUEST: std::ops::RangeInclusive<u16> = 19..=1024;

/// Reads a list request; `None` for anything malformed.
pub fn parse_list_request(data: &[u8]) -> Option<ListRequest<'_>> {
    if data.get(..3)? != [0, 1, 3] {
        return None;
    }
    let mut parts = data.get(7..)?.splitn(3, |&c| c == 0);
    let (title, source, rest) = (parts.next()?, parts.next()?, parts.next()?);
    if title != source {
        return None;
    }
    let (seed, rest) = rest.split_first_chunk::<8>()?;
    let mut parts = rest.splitn(3, |&c| c == 0);
    let (_filter, columns, options) = (parts.next()?, parts.next()?, parts.next()?);
    if options.len() != 4 {
        return None;
    }
    let mut columns = columns;
    while let Some(rest) = columns.strip_prefix(b"\\") {
        columns = rest;
    }
    while let Some(rest) = columns.strip_suffix(b"\\") {
        columns = rest;
    }
    let columns: Vec<&[u8]> = columns.split(|&c| c == b'\\').take(MAX_COLUMNS + 1).collect();
    let valid = columns.len() <= MAX_COLUMNS && columns.iter().all(|name| !name.is_empty() && is_field(name));
    valid.then_some(ListRequest { title, seed: *seed, columns })
}

/// One listing's flags and addresses: a non-standard public port and, behind a NAT, the reported LAN address.
fn push_listing(out: &mut Vec<u8>, address: SocketAddrV4, info: &Info) {
    let text = |name: &[u8]| info.get(name).and_then(|value| std::str::from_utf8(value).ok());
    let ip = text(b"localip0").and_then(|value| value.parse::<Ipv4Addr>().ok());
    let port = text(b"localport").and_then(|value| value.parse::<u16>().ok()).filter(|&port| port != 0);
    let lan = ip.zip(port).map(|(ip, port)| SocketAddrV4::new(ip, port)).filter(|lan| *lan != address);
    out.push(if lan.is_some() { 0x72 } else { 0x50 });
    push_endpoint(out, address);
    if let Some(lan) = lan {
        push_endpoint(out, lan);
    }
}

/// Keys that begin like this are the server's own: it fills their columns and never shows what a host reports there.
pub const SERVER_KEYS: &[u8] = b"ws_";
/// The column of the round trip between the host and the server.
pub const PING: &[u8] = b"ws_ping";
/// The column of the region that the title's directory and relay are in.
pub const REGION: &[u8] = b"ws_region";

/// What the server says of a host by itself.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Known<'a> {
    /// The round trip between the host and the server in milliseconds, rounded up, when it is measured.
    pub ping: Option<u32>,
    /// The region of the server, as its configuration names it; may be empty.
    pub region: &'a str,
}

impl Known<'_> {
    /// The text of one of the [`SERVER_KEYS`]; empty for what is not known.
    fn column(self, name: &[u8]) -> Vec<u8> {
        match name {
            PING => self.ping.map(|ms| ms.to_string().into_bytes()).unwrap_or_default(),
            REGION => self.region.as_bytes().to_vec(),
            _ => Vec::new(),
        }
    }
}

/// Reads a [`PING`] column. `None`: not measured, or a server that does not know the column.
pub fn parse_ping(text: &[u8]) -> Option<u32> {
    // Words after the first one are for later versions.
    let word = text.split(|&c| c == b' ').next().filter(|word| (1..=5).contains(&word.len()))?;
    let digits = word.iter().all(u8::is_ascii_digit);
    std::str::from_utf8(word).ok().filter(|_| digits)?.parse().ok()
}

/// The plain answer to a list request.
pub fn list_answer<'a>(
    viewer: Ipv4Addr,
    columns: &[&[u8]],
    listings: impl Iterator<Item = (SocketAddrV4, &'a Info, Known<'a>)>,
) -> Vec<u8> {
    let mut out = Vec::new();
    push_endpoint(&mut out, SocketAddrV4::new(viewer, 15151));
    out.push(columns.len() as u8);
    for name in columns {
        out.push(0);
        out.extend_from_slice(name);
        out.push(0);
    }
    out.push(0);
    for (address, info, known) in listings {
        push_listing(&mut out, address, info);
        for name in columns {
            out.push(0xff);
            if name.starts_with(SERVER_KEYS) {
                out.extend_from_slice(&known.column(name));
            } else {
                out.extend_from_slice(info.get(*name).map_or(b"", Vec::as_slice));
            }
            out.push(0);
        }
    }
    out.extend_from_slice(&[0, 0xff, 0xff, 0xff, 0xff]);
    out
}

/// The answer as it goes on the wire: the salt and the encrypted list.
pub fn seal_list(seed: &[u8; 8], key: &[u8], salt: &[u8; 20], mut plain: Vec<u8>) -> Vec<u8> {
    let mut out = vec![0xec, 0xea ^ salt.len() as u8];
    out.extend_from_slice(salt);
    ListCipher::new(seed, key, salt).encrypt(&mut plain);
    out.extend_from_slice(&plain);
    out
}

/// The size of a guest's negotiation message on its list connection.
pub const COOKIE_MESSAGE: usize = 19;

/// The host a guest wants to reach and the message for it (the magic and the cookie).
pub fn parse_cookie_message(data: &[u8; COOKIE_MESSAGE]) -> Option<(SocketAddrV4, &[u8])> {
    if data[..3] != [0, 0x13, 0x02] || data[9..15] != NATNEG_MAGIC {
        return None;
    }
    let ip = Ipv4Addr::new(data[3], data[4], data[5], data[6]);
    Some((SocketAddrV4::new(ip, u16::from_be_bytes([data[7], data[8]])), &data[9..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports() {
        let packet = b"\x03abcdgamename\0fswps2pal\0hostname\0KILO\0\0";
        let Some(Packet::Report { instance, info }) = parse(packet) else { panic!() };
        assert_eq!(&instance, b"abcd");
        assert_eq!(info[b"hostname".as_slice()], b"KILO");
        assert_eq!(parse(b"\x03abcd\x01\0x\0"), None);
        assert_eq!(parse(&[b"\x03abcd".as_slice(), &[0; 80]].concat()), None);
        assert_eq!(parse(b"\x09\0\0\0\0fswps2pal\0"), Some(Packet::Available { title: b"fswps2pal" }));
        assert_eq!(parse(b"\x08abcd"), Some(Packet::KeepAlive { instance: *b"abcd" }));
        assert_eq!(parse(b"\x08abc"), None);
        assert_eq!(parse(b"\x07abcd1234"), Some(Packet::Received { instance: *b"abcd", number: *b"1234" }));
        assert_eq!(parse(b"\x07abcd123"), None);
        assert_eq!(availability(true), b"\xfe\xfd\x09\0\0\0\0");
    }

    fn request(columns: &[u8]) -> Vec<u8> {
        [b"\0\x01\x03\0\0\0\0fsw\0fsw\0seedseed(maxplayers=2)\0".as_slice(), columns, b"\0\0\0\0\x04"].concat()
    }

    #[test]
    fn list_requests() {
        let data = request(b"\\hostname\\mapname");
        let parsed = parse_list_request(&data).unwrap();
        assert_eq!((parsed.title, &parsed.seed), (b"fsw".as_slice(), b"seedseed"));
        assert_eq!(parsed.columns, [b"hostname".as_slice(), b"mapname"]);
        assert_eq!(parse_list_request(&request(b"\\a\\\\b")), None);
        assert_eq!(parse_list_request(&request(b"")), None);
        assert_eq!(parse_list_request(&data[..data.len() - 1]), None);
        assert_eq!(parse_list_request(b"\0\x01"), None);
        assert_eq!(parse_list_request(&request(&b"\\a".repeat(33))), None);
    }

    #[test]
    fn listings() {
        let address = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 9), 6500);
        let mut info: Info = [(b"hostname".to_vec(), b"KILO".to_vec())].into();
        let viewer = Ipv4Addr::new(1, 2, 3, 4);
        let plain = list_answer(viewer, &[b"hostname"], [(address, &info, Known::default())].into_iter());
        assert_eq!(
            plain,
            b"\x01\x02\x03\x04\x3b\x2f\x01\0hostname\0\0\x50\xcb\0\x71\x09\x19\x64\xffKILO\0\0\xff\xff\xff\xff"
        );
        info.insert(b"localip0".to_vec(), b"192.168.1.2".to_vec());
        info.insert(b"localport".to_vec(), b"6500".to_vec());
        let plain = list_answer(viewer, &[], [(address, &info, Known::default())].into_iter());
        assert_eq!(plain[8..21], *b"\x72\xcb\0\x71\x09\x19\x64\xc0\xa8\x01\x02\x19\x64");
    }

    #[test]
    fn the_servers_own_columns() {
        let address = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 9), 6500);
        let info: Info = [(PING.to_vec(), b"1".to_vec()), (b"ws_later".to_vec(), b"2".to_vec())].into();
        let row = |known| {
            let columns = [PING, b"ws_later"];
            let plain = list_answer(Ipv4Addr::LOCALHOST, &columns, [(address, &info, known)].into_iter());
            // Before it: the address of the player, the two keys, the address of the host.
            plain[7 + 9 + 10 + 1 + 7..].strip_suffix(b"\0\xff\xff\xff\xff").unwrap().to_vec()
        };
        assert_eq!(row(Known::default()), b"\xff\0\xff\0", "what the host says of itself does not count");
        assert_eq!(row(Known { ping: Some(42), region: "EU" }), b"\xff42\0\xff\0");
        for (text, ms) in
            [(b"42".as_slice(), Some(42)), (b"42 later", Some(42)), (b"0", Some(0)), (b"99999", Some(99999))]
        {
            assert_eq!(parse_ping(text), ms);
        }
        for text in [b"".as_slice(), b" 42", b"off", b"-1", b"+1", b"4.2", b"100000", b"42\xff"] {
            assert_eq!(parse_ping(text), None, "{text:?}");
        }
    }

    #[test]
    fn cookie_messages() {
        let message = *b"\0\x13\x02\x0a\0\0\x01\x19\x64\xfd\xfc\x1e\x66\x6a\xb2abcd";
        let (address, rest) = parse_cookie_message(&message).unwrap();
        assert_eq!(address, SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 6500));
        assert_eq!(rest, b"\xfd\xfc\x1e\x66\x6a\xb2abcd");
        let mut other = message;
        other[9] = 0;
        assert_eq!(parse_cookie_message(&other), None);
    }
}
