// SPDX-License-Identifier: MIT
//! The two UDP services with their state: a series of datagrams from a few senders. The input is a list of
//! `sender, shape, length, bytes`; the shapes give the fuzzer the magic numbers for free.
#![no_main]

use libfuzzer_sys::fuzz_target;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use warriorspy::core::ini::Ini;
use warriorspy::core::limits::Limits;
use warriorspy::core::metrics::Metrics;
use warriorspy::core::versions::Restart;
use warriorspy::services::directory::Directory;
use warriorspy::services::negotiation::Negotiator;
use warriorspy::services::udp::Gate;
use warriorspy::titles::Titles;
use warriorspy_proto::gamespy::qr2_response;
use warriorspy_proto::{NATNEG_MAGIC, qr2};

struct Fixed {
    titles: Arc<Titles>,
    limits: Arc<Limits>,
    restart: Arc<Restart>,
    /// The senders: the services answer to these sockets and to nothing else.
    senders: Vec<(UdpSocket, SocketAddrV4)>,
}

fn socket() -> UdpSocket {
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.set_nonblocking(true).unwrap();
    socket
}

fn fixed() -> &'static Fixed {
    static FIXED: OnceLock<Fixed> = OnceLock::new();
    FIXED.get_or_init(|| {
        let ini =
            "[games]\ngame=KEY\n[limits]\nudp_packets_per_ip=1000000\nhosts=3\nnat_sessions=3\nrelay_sessions=2\n";
        let ini = Ini::parse(ini).unwrap();
        let senders = (0..5)
            .map(|_| {
                let socket = socket();
                let SocketAddr::V4(address) = socket.local_addr().unwrap() else { unreachable!() };
                (socket, address)
            })
            .collect();
        Fixed {
            titles: Arc::new(Titles::read(&ini).unwrap()),
            limits: Arc::new(Limits::read(&ini).unwrap()),
            restart: Arc::new(Restart::new("")),
            senders,
        }
    })
}

fuzz_target!(|data: &[u8]| {
    let fixed = fixed();
    let metrics = Arc::new(Metrics::default());
    let gate = Arc::new(Gate::new(true, &fixed.limits, metrics.clone()));
    let directory = Directory::new(socket(), fixed.titles.clone(), fixed.limits.clone(), gate.clone(), metrics.clone());
    let negotiator =
        Negotiator::new(socket(), fixed.titles.clone(), fixed.limits.clone(), gate, metrics, fixed.restart.clone());
    let title = fixed.titles.get(b"game").unwrap();
    let mut now = Instant::now();
    // Bytes from and to each address, and the challenges: only a host that has answered may get more than it sent.
    let mut account: HashMap<SocketAddrV4, (usize, usize, bool)> = HashMap::new();
    let mut rest = data;
    while let [sender, shape, length, tail @ ..] = rest {
        let from = fixed.senders[usize::from(*sender) % fixed.senders.len()].1;
        let (body, after) = tail.split_at(tail.len().min(usize::from(*length)));
        rest = after;
        now += Duration::from_millis(u64::from(shape >> 3) * 100);
        for (packet, to) in directory.repeats(now) {
            account.get_mut(&to).expect("only who has sent something gets a repetition").1 += packet.len();
        }
        assert!(account.values().all(|(got, sent, proven)| *proven || sent <= got));
        match shape % 6 {
            0 => {
                if let Some(packet) = qr2::parse(body) {
                    let answer = directory.packet_at(packet, from, now);
                    let one = account.entry(from).or_default();
                    if let Some(answer) = answer {
                        one.1 += answer.len();
                        one.2 |= answer[2] == 10;
                    }
                    // A short report may get a challenge that is a little longer.
                    one.0 += body.len().max(qr2::challenge([0; 4], &[0; 18]).len());
                }
            }
            4 => {
                let to = fixed.senders[usize::from(*length) % fixed.senders.len()].1;
                if let Some(packet) = directory.forward_at(title, to, body, now) {
                    account.get_mut(&to).expect("a host").1 += packet.len();
                }
            }
            // A host that is listed: the fuzzer does not have to find the answer to the challenge.
            5 => {
                let report = b"\x03abcdgamename\0game\0\0";
                let challenge = directory.packet_at(qr2::parse(report).unwrap(), from, now);
                if let Some(text) = challenge.as_deref().and_then(|text| text.get(7..text.len() - 1)) {
                    let answer = [b"\x01abcd", &qr2_response(text, b"KEY")[..], b"\0"].concat();
                    assert!(directory.packet_at(qr2::parse(&answer).unwrap(), from, now).is_some());
                    account.entry(from).or_default().2 = true;
                }
            }
            1 => negotiator.packet(body, from),
            2 => negotiator.packet(&[&NATNEG_MAGIC, &[2][..], body].concat(), from),
            // An init, a relay request or an external address with a good title at the end.
            _ => negotiator.packet(&[&NATNEG_MAGIC, &[2][..], body, b"game\0"].concat(), from),
        }
    }
    let (sessions, relays) = negotiator.counts();
    assert!(sessions as u64 <= fixed.limits.nat_sessions && relays as u64 <= fixed.limits.relay_sessions);
    let mut buffer = [0; 2048];
    for (socket, _) in &fixed.senders {
        while socket.recv(&mut buffer).is_ok() {}
    }
});
