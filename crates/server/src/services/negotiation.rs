// SPDX-License-Identifier: MIT
//! UDP 27901: NAT negotiation, and the relay for players whose NATs cannot be punched.
//!
//! Both players send three INIT packets from their sockets; the server then tells each where to punch to. A player
//! that hears nothing asks for the relay with an X25519 key; the server offers it to the partner, and once both have
//! asked, passes on their frames. The players encrypt end to end with the keys exchanged here; the server sees only
//! sizes. Every frame carries a check with the side's own key, so nobody else can send into a session.

use crate::core::limits::{Bucket, Limits};
use crate::core::metrics::Metrics;
use crate::core::net::is_local;
use crate::core::versions::Restart;
use crate::core::{clock, logging, random};
use crate::lock;
use crate::services::udp::{self, Gate};
use crate::titles::Titles;
use std::collections::HashMap;
use std::net::{SocketAddrV4, UdpSocket};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use warriorspy_proto::natneg::{self, Cookie, Packet, RELAY_DATA, ReplayWindow, Token};

/// How long a negotiation may take, and how long a relay session can be asked for again.
const SESSION: Duration = Duration::from_secs(120);
/// The shortest time between two offers to one player.
const OFFER_PAUSE: Duration = Duration::from_millis(500);
/// For so long the INIT of the socket that waits for CONNECT gets no acknowledgement. A player repeats it until then, so
/// that a CONNECT which is lost comes again; games of 0.1.3 would wait for it in vain after the acknowledgement. They ask
/// 30 times, twice a second: whose partner is late must have the acknowledgement before.
const NO_ACK: Duration = Duration::from_secs(12);

/// The most that a relay frame costs of its address's budget.
const MOST_FRAME_COST: f64 = 0.05;

/// One negotiation. Arrays are per side: 0 the guest, 1 the host.
struct Session {
    started: Instant,
    expires: Instant,
    /// Where each kind of INIT came from.
    clients: [[Option<SocketAddrV4>; 3]; 2],
    lan: [Option<SocketAddrV4>; 2],
    /// The public port a player's router opened (UPnP), on the address it reported from.
    mapped: [Option<SocketAddrV4>; 2],
    requests: [Option<([u8; 32], SocketAddrV4)>; 2],
    relay: Option<Token>,
    offered: [Option<Instant>; 2],
    connected: bool,
}

impl Session {
    fn new(now: Instant) -> Self {
        Self {
            started: now,
            expires: now + SESSION,
            clients: [[None; 3]; 2],
            lan: [None; 2],
            mapped: [None; 2],
            requests: [None; 2],
            relay: None,
            offered: [None; 2],
            connected: false,
        }
    }

    /// Where the other side should punch to reach `side`.
    fn reach(&self, side: usize) -> Option<SocketAddrV4> {
        let (seen, viewer) = (self.clients[side][0]?, self.clients[1 - side][0]?);
        // Behind one router the LAN address avoids hairpin NAT. Loopback stays on its machine.
        if seen.ip() == viewer.ip()
            && let Some(lan) = self.lan[side]
            && lan.port() != 0
            && is_local((*lan.ip()).into())
            && !lan.ip().is_loopback()
        {
            return Some(lan);
        }
        Some(self.mapped[side].filter(|mapped| mapped.ip() == seen.ip()).unwrap_or(seen))
    }
}

/// One relayed game.
struct Relay {
    /// Titles with no override continue to share the original per-IP allowance.
    pool: Option<Vec<u8>>,
    /// What the server checks each side's frames with.
    keys: [[u8; 32]; 2],
    /// The players' X25519 keys.
    publics: [[u8; 32]; 2],
    addresses: [SocketAddrV4; 2],
    windows: [ReplayWindow; 2],
    rate: [Bucket; 2],
    packets: [Bucket; 2],
    bytes: [u64; 2],
    frames: [u64; 2],
    created: Instant,
    last: Instant,
    /// The busiest second, in bytes.
    peak: u64,
    second: u64,
    second_bytes: u64,
}

struct Tables {
    sessions: HashMap<(Vec<u8>, Cookie), Session>,
    relays: HashMap<Token, Relay>,
    total: Bucket,
}

pub struct Negotiator {
    socket: UdpSocket,
    titles: Arc<Titles>,
    limits: Arc<Limits>,
    gate: Arc<Gate>,
    metrics: Arc<Metrics>,
    restart: Arc<Restart>,
    /// What a relay frame costs of its address's budget.
    frame_cost: f64,
    tables: Mutex<Tables>,
}

/// So little that one address may send everything the sessions it can have may send: whoever hosts 63 players over the
/// relay sends more frames than any other player packets. Each session has a budget of its own.
fn frame_cost(titles: &Titles, limits: &Limits) -> f64 {
    let usual = (limits.relay_sessions_per_ip, limits.relay_packets);
    let own = titles
        .iter()
        .map(|title| (title.relay_sessions_per_ip.unwrap_or(usual.0), title.relay_packets.unwrap_or(usual.1)));
    let frames = own.chain([usual]).map(|(sessions, packets)| sessions.saturating_mul(packets)).max();
    let frames = frames.unwrap_or_default().max(1);
    (limits.udp_packets_per_ip as f64 / frames as f64).min(MOST_FRAME_COST)
}

impl Negotiator {
    pub fn new(
        socket: UdpSocket,
        titles: Arc<Titles>,
        limits: Arc<Limits>,
        gate: Arc<Gate>,
        metrics: Arc<Metrics>,
        restart: Arc<Restart>,
    ) -> Self {
        let total = Bucket::new(limits.relay_total, limits.relay_total);
        let frame_cost = frame_cost(&titles, &limits);
        let tables = Mutex::new(Tables { sessions: HashMap::new(), relays: HashMap::new(), total });
        Self { socket, titles, limits, gate, metrics, restart, frame_cost, tables }
    }

    pub fn run(&self, stop: &AtomicBool) {
        udp::run(&self.socket, stop, |packet, from| self.packet(packet, from), || self.expire());
        let mut tables = lock(&self.tables);
        let open: Vec<Token> = tables.relays.keys().copied().collect();
        for token in open {
            close(&mut tables, token, "shutdown");
        }
    }

    /// Negotiations and relays in progress.
    pub fn counts(&self) -> (usize, usize) {
        let tables = lock(&self.tables);
        (tables.sessions.len(), tables.relays.len())
    }

    fn send(&self, packet: &[u8], to: SocketAddrV4) {
        // A player that cannot be reached is no error of the server's.
        let _ = self.socket.send_to(packet, to);
    }

    fn expire(&self) {
        let now = Instant::now();
        let idle = Duration::from_secs(self.limits.relay_idle);
        let lifetime = Duration::from_secs(self.limits.relay_lifetime);
        let mut tables = lock(&self.tables);
        tables.sessions.retain(|_, session| session.expires >= now);
        let over = tables.relays.iter().filter_map(|(token, relay)| {
            if now.duration_since(relay.last) > idle {
                Some((*token, "idle"))
            } else {
                (now.duration_since(relay.created) > lifetime).then_some((*token, "lifetime"))
            }
        });
        for (token, why) in over.collect::<Vec<_>>() {
            close(&mut tables, token, why);
        }
    }

    /// One datagram. Public for the fuzzer.
    pub fn packet(&self, packet: &[u8], from: SocketAddrV4) {
        let Some(kind) = natneg::kind(packet) else { return };
        if !self.gate.admit(*from.ip(), if kind == RELAY_DATA { self.frame_cost } else { 1.0 }) {
            return;
        }
        let Some(parsed) = natneg::parse(packet) else { return };
        let now = Instant::now();
        let mut guard = lock(&self.tables);
        let tables = &mut *guard;
        match parsed {
            Packet::RelayData { token, side, counter } => {
                self.forward(tables, packet, from, token, usize::from(side), counter, now);
            }
            Packet::Init { cookie, echo, kind, side, lan, title } => {
                let Some(session) = self.session(tables, title, cookie, now) else { return };
                let side = usize::from(side);
                session.clients[side][usize::from(kind)] = Some(from);
                if lan.is_some() {
                    session.lan[side] = lan;
                }
                let all = session.clients.iter().flatten().all(Option::is_some);
                if kind != 1 || !all && now.duration_since(session.started) >= NO_ACK {
                    self.send(&natneg::init_ack(&echo), from);
                }
                if all {
                    // Both are told when the last INIT arrives, and then whoever asks again: one answer to each INIT, and
                    // a smaller one, for nobody has proven an address here.
                    let news = !std::mem::replace(&mut session.connected, true);
                    for viewer in (0..2).filter(|&viewer| news || (viewer == side && kind == 1)) {
                        if let (Some(partner), Some(to)) = (session.reach(1 - viewer), session.clients[viewer][1]) {
                            self.send(&natneg::connect(cookie, partner), to);
                        }
                    }
                }
            }
            Packet::MappedPort { cookie, side, port, title } => {
                if let Some(session) = self.session(tables, title, cookie, now) {
                    session.mapped[usize::from(side)] = Some(SocketAddrV4::new(*from.ip(), port));
                }
            }
            Packet::RelayRequest { cookie, side, key, title } => {
                self.request(tables, title, cookie, usize::from(side), key, from, now);
            }
        }
    }

    fn session<'a>(
        &self,
        tables: &'a mut Tables,
        title: &[u8],
        cookie: Cookie,
        now: Instant,
    ) -> Option<&'a mut Session> {
        self.titles.get(title).filter(|title| title.services.nat)?;
        let key = (title.to_vec(), cookie);
        if tables.sessions.get(&key).is_some_and(|session| session.expires < now) {
            tables.sessions.remove(&key);
        }
        if !tables.sessions.contains_key(&key) && tables.sessions.len() as u64 >= self.limits.nat_sessions {
            // A flood of made-up negotiations pushes the oldest unfinished one out, or when all are finished the
            // oldest of those; real ones take seconds. Relays go on without their negotiation.
            let oldest = tables.sessions.iter().min_by_key(|(_, session)| (session.connected, session.expires));
            let oldest = oldest.map(|(key, _)| key.clone())?;
            tables.sessions.remove(&oldest);
        }
        Some(tables.sessions.entry(key).or_insert_with(|| Session::new(now)))
    }

    #[allow(clippy::too_many_arguments)] // one packet's fields
    fn request(
        &self,
        tables: &mut Tables,
        title: &[u8],
        cookie: Cookie,
        side: usize,
        key: [u8; 32],
        from: SocketAddrV4,
        now: Instant,
    ) {
        let Some(game) = self.titles.get(title).filter(|game| game.services.relay) else { return };
        let pool = game.relay_sessions_per_ip.map(|_| title.to_vec());
        let limit = game.relay_sessions_per_ip.unwrap_or(self.limits.relay_sessions_per_ip);
        let session = tables.sessions.get_mut(&(title.to_vec(), cookie));
        let Some(session) = session.filter(|session| session.connected && session.expires >= now) else { return };
        // Only the address that negotiated this side may join.
        if session.clients[side][0].is_none_or(|client| client.ip() != from.ip()) {
            return;
        }
        if let Some(token) = session.relay {
            if let Some(relay) = tables.relays.get_mut(&token)
                && relay.publics[side] == key
            {
                relay.addresses[side] = from;
                self.ready(relay, token, cookie, side);
            }
            return;
        }
        session.requests[side] = Some((key, from));
        let [Some((guest_key, guest)), Some((host_key, host))] = session.requests else {
            let other = 1 - side;
            if let Some(to) = session.clients[other][0]
                && session.offered[other].is_none_or(|last| now.duration_since(last) >= OFFER_PAUSE)
            {
                session.offered[other] = Some(now);
                self.send(&natneg::relay_offer(cookie, other as u8), to);
            }
            return;
        };
        let of = |address: SocketAddrV4| {
            let same =
                |relay: &&Relay| relay.pool == pool && relay.addresses.iter().any(|known| known.ip() == address.ip());
            tables.relays.values().filter(same).count() as u64
        };
        if tables.relays.len() as u64 >= self.limits.relay_sessions
            || [guest, host].into_iter().any(|address| of(address) >= limit)
        {
            logging::refused((*from.ip()).into(), "relay", "session limit");
            return;
        }
        if !self.restart.relays_open(clock::unix_millis() as f64 / 1000.0) {
            logging::refused((*from.ip()).into(), "relay", "a restart waits for the running games");
            return;
        }
        let token = loop {
            let token = random::bytes();
            if !tables.relays.contains_key(&token) {
                break token;
            }
        };
        let rate = game.relay_rate.unwrap_or(self.limits.relay_rate);
        let packets = game.relay_packets.unwrap_or(self.limits.relay_packets);
        let relay = Relay {
            pool,
            keys: [random::bytes(), random::bytes()],
            publics: [guest_key, host_key],
            addresses: [guest, host],
            windows: Default::default(),
            rate: [(); 2].map(|()| Bucket::new(rate, rate.saturating_mul(2))),
            packets: [(); 2].map(|()| Bucket::new(packets, packets.saturating_mul(2))),
            bytes: [0; 2],
            frames: [0; 2],
            created: now,
            last: now,
            peak: 0,
            second: 0,
            second_bytes: 0,
        };
        session.relay = Some(token);
        session.expires = now + SESSION;
        self.metrics.relay_sessions.one();
        log::info!("relay {} opened for {host} and {guest}", random::hex(&token));
        for side in 0..2 {
            self.ready(&relay, token, cookie, side);
        }
        tables.relays.insert(token, relay);
    }

    fn ready(&self, relay: &Relay, token: Token, cookie: Cookie, side: usize) {
        let packet = natneg::relay_ready(cookie, side as u8, token, &relay.keys[side], &relay.publics[1 - side]);
        self.send(&packet, relay.addresses[side]);
    }

    #[allow(clippy::too_many_arguments)] // one packet's fields
    fn forward(
        &self,
        tables: &mut Tables,
        packet: &[u8],
        from: SocketAddrV4,
        token: Token,
        side: usize,
        counter: u64,
        now: Instant,
    ) {
        let Some(relay) = tables.relays.get_mut(&token) else { return };
        let size = packet.len() as u64;
        if !natneg::relay_frame_valid(&relay.keys[side], packet)
            || !relay.windows[side].accept(counter)
            || !relay.packets[side].take_at(1.0, now)
            || !relay.rate[side].take_at(size as f64, now)
            || !tables.total.take_at(size as f64, now)
        {
            self.metrics.relay_dropped.one();
            return;
        }
        // A valid frame proves the sender: follow its NAT when the port moved.
        relay.addresses[side] = from;
        relay.last = now;
        relay.bytes[side] += size;
        relay.frames[side] += 1;
        let second = now.duration_since(relay.created).as_secs();
        if second != relay.second {
            (relay.second, relay.second_bytes) = (second, 0);
        }
        relay.second_bytes += size;
        relay.peak = relay.peak.max(relay.second_bytes);
        self.metrics.relay_frames.one();
        self.metrics.relay_bytes.add(size);
        self.send(packet, relay.addresses[1 - side]);
    }
}

fn close(tables: &mut Tables, token: Token, why: &str) {
    let Some(relay) = tables.relays.remove(&token) else { return };
    let seconds = relay.created.elapsed().as_secs_f64().max(1e-3);
    let ([guest, host], [guest_frames, host_frames]) = (relay.bytes, relay.frames);
    log::info!(
        "relay {} closed ({why}): {seconds:.0} s, host {host} B / {host_frames} frames, guest {guest} B / \
         {guest_frames} frames, average {:.1} kbit/s, peak {:.1} kbit/s",
        random::hex(&token),
        (host + guest) as f64 * 8.0 / seconds / 1000.0,
        relay.peak as f64 * 8.0 / 1000.0
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::ini::Ini;

    #[test]
    fn an_address_may_send_what_its_sessions_may() {
        let limits = Limits::default();
        let cost = |text: &str, limits: &Limits| frame_cost(&Titles::read(&Ini::parse(text).unwrap()).unwrap(), limits);
        for (text, frames) in [
            ("[games]\na=1\n", limits.relay_sessions_per_ip * limits.relay_packets),
            ("[title:a]\nkey=1\nrelay_sessions_per_ip=64\n", 64 * limits.relay_packets),
            ("[title:a]\nkey=1\nrelay_packets=1500\n", limits.relay_sessions_per_ip * 1500),
        ] {
            let second = cost(text, &limits) * frames as f64;
            assert!(second <= limits.udp_packets_per_ip as f64 + 1e-6, "{text}: {second}");
        }
        // Few sessions or none do not make a frame dear, nor free.
        for sessions in [0, 1] {
            let limits = Limits { relay_sessions_per_ip: sessions, ..Limits::default() };
            assert!((cost("[games]\na=1\n", &limits) - MOST_FRAME_COST).abs() < 1e-9);
        }
    }
}
