// SPDX-License-Identifier: MIT
//! UDP 27900 and TCP 28910: hosts report their games (QR2), players read the list, and a player who wants to join
//! sends the host a negotiation message through the server.

use crate::core::limits::{Bucket, Limits};
use crate::core::metrics::Metrics;
use crate::core::net::{read_array, read_exact, write_all};
use crate::core::random;
use crate::server::Shared;
use crate::services::udp::{self, Gate};
use crate::titles::about::OpenGame;
use crate::titles::{Title, Titles};
use crate::{Result, lock};
use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::net::TcpStream;
use warriorspy_proto::gamespy::qr2_response;
use warriorspy_proto::qr2::{self, COOKIE_MESSAGE, Info, Instance, Known, LIST_REQUEST, Packet};

/// How long a host has to answer the challenge.
const PENDING: Duration = Duration::from_secs(30);
/// How long a listing lives after the host's last sign of life.
const LISTED: Duration = Duration::from_secs(90);
/// Hosts that have not answered yet. An address flood pushes the oldest ones out instead of locking new ones out.
const MOST_PENDING: usize = 1024;
/// A host is asked again until this many round trips to it are measured: the first one may have met it at work.
const ENOUGH_TRIPS: usize = 3;
/// The newest round trips count, and of them the shortest: whatever makes one longer is not the way.
const KEPT_TRIPS: usize = 5;
/// The pause before the next question.
const ASK_PAUSE: Duration = Duration::from_secs(1);
/// The most questions after one report, answered or not.
const MOST_QUESTIONS: u8 = 6;
/// What takes longer than this is no way but a host that was busy, for example with loading a level.
const LONGEST_TRIP: Duration = Duration::from_secs(2);

/// What a host has not answered is sent again after this pause, and after twice as long each time.
const REPEAT_PAUSE: Duration = Duration::from_millis(700);
/// How often a player's negotiation message is sent again. The last time is ten seconds after the first; hosts wait 15.
const MOST_REPEATS: u8 = 4;
/// Messages of this many players wait for one host's answer; what more of them send goes out once.
const MOST_WAITING: usize = 8;

/// When a packet without an answer goes out again.
struct Repeats {
    next: Instant,
    pause: Duration,
}

impl Repeats {
    fn new(now: Instant) -> Self {
        Self { next: now + REPEAT_PAUSE, pause: REPEAT_PAUSE }
    }

    fn due(&mut self, now: Instant) -> bool {
        let due = self.next <= now;
        if due {
            self.pause *= 2;
            self.next = now + self.pause;
        }
        due
    }
}

/// The measured round trips to a host.
#[derive(Clone, Default)]
struct Trips(Vec<Duration>);

impl Trips {
    fn add(&mut self, trip: Duration) {
        if trip <= LONGEST_TRIP {
            self.0.push(trip);
            if self.0.len() > KEPT_TRIPS {
                self.0.remove(0);
            }
        }
    }

    /// The way in milliseconds, rounded up.
    fn ping(&self) -> Option<u32> {
        self.0.iter().min().map(|trip| trip.as_micros().div_ceil(1000).max(1) as u32)
    }
}

/// A challenge only for the time its answer takes. Every host answers one at any time: it proves its address so.
struct Question {
    asked: Instant,
    answer: Vec<u8>,
}

struct Pending {
    expires: Instant,
    asked: Instant,
    /// Of the listing that this report replaces.
    trips: Trips,
    instance: Instance,
    title: Arc<Title>,
    info: Info,
    answer: Vec<u8>,
    /// The challenge, and how many more bytes this address may be sent: it has not proven that it is the sender's, so
    /// it never gets more than came from it.
    challenge: Vec<u8>,
    allowed: usize,
    repeats: Repeats,
}

struct Listing {
    expires: Instant,
    /// Listings are shown in the order the hosts appeared.
    order: u64,
    instance: Instance,
    title: Arc<Title>,
    info: Info,
    trips: Trips,
    question: Option<Question>,
    /// When the next question is due, and how many may follow.
    ask: Instant,
    questions: u8,
}

impl Listing {
    /// What the host does not want to be known stays out of the list.
    fn hides_ping(&self) -> bool {
        self.info.get(qr2::PING).is_some_and(|value| value == b"off")
    }

    fn known(&self) -> Known<'_> {
        Known { ping: self.trips.ping().filter(|_| !self.hides_ping()), region: &self.title.region }
    }
}

/// A player's negotiation message, until its host says that it has it.
struct Message {
    host: SocketAddrV4,
    number: [u8; 4],
    packet: Vec<u8>,
    left: u8,
    repeats: Repeats,
}

#[derive(Default)]
struct Tables {
    messages: Vec<Message>,
    pending: HashMap<SocketAddrV4, Pending>,
    hosts: HashMap<SocketAddrV4, Listing>,
    order: u64,
}

impl Tables {
    /// The listings of a title that players see, in their order.
    fn shown(&self, title: &Title, hidden: &HashSet<Vec<u8>>) -> Vec<(&SocketAddrV4, &Listing)> {
        let now = Instant::now();
        let shown = |host: &Listing| {
            host.expires >= now
                && host.title.name == title.name
                && title
                    .listed_players
                    .as_ref()
                    .is_none_or(|wanted| host.info.get(b"maxplayers".as_slice()) == Some(wanted))
                && title.module.lists(&host.info)
                && host.info.get(b"hostname".as_slice()).is_none_or(|name| !hidden.contains(name))
        };
        let mut hosts: Vec<_> = self.hosts.iter().filter(|(_, host)| shown(host)).collect();
        hosts.sort_unstable_by_key(|(_, host)| host.order);
        hosts
    }
}

pub struct Directory {
    socket: UdpSocket,
    titles: Arc<Titles>,
    limits: Arc<Limits>,
    gate: Arc<Gate>,
    metrics: Arc<Metrics>,
    tables: Mutex<Tables>,
}

/// A challenge for a host, and the right answer to it.
fn challenge(title: &Title, instance: Instance, host: SocketAddrV4) -> (Vec<u8>, Vec<u8>) {
    let mut text = random::hex(&random::bytes::<3>());
    let mut address = Vec::with_capacity(6);
    warriorspy_proto::natneg::push_endpoint(&mut address, host);
    text.push_str(&random::hex(&address).to_uppercase());
    (qr2::challenge(instance, text.as_bytes()), qr2_response(text.as_bytes(), &title.key))
}

/// Whether a host's answer is `wanted`, with the zero byte that ends it.
fn answers(answer: &[u8], wanted: &[u8]) -> bool {
    answer.split_at_checked(wanted.len()).is_some_and(|(text, end)| end == [0] && bool::from(text.ct_eq(wanted)))
}

impl Directory {
    pub fn new(
        socket: UdpSocket,
        titles: Arc<Titles>,
        limits: Arc<Limits>,
        gate: Arc<Gate>,
        metrics: Arc<Metrics>,
    ) -> Self {
        Self { socket, titles, limits, gate, metrics, tables: Mutex::default() }
    }

    pub fn run(&self, stop: &AtomicBool) {
        udp::run(
            &self.socket,
            stop,
            |packet, from| {
                if (5..=qr2::MAX_PACKET).contains(&packet.len())
                    && self.gate.admit(*from.ip(), 1.0)
                    && let Some(packet) = qr2::parse(packet)
                    && let Some(answer) = self.packet(packet, from)
                {
                    self.send(&answer, from);
                }
            },
            || {
                self.expire();
                let now = Instant::now();
                for (packet, to) in self.questions(now).into_iter().chain(self.repeats(now)) {
                    self.send(&packet, to);
                }
            },
        );
    }

    fn send(&self, packet: &[u8], to: SocketAddrV4) {
        // A player that cannot be reached is no error of the server's.
        let _ = self.socket.send_to(packet, to);
    }

    fn expire(&self) {
        let now = Instant::now();
        let mut tables = lock(&self.tables);
        tables.pending.retain(|_, host| host.expires >= now);
        tables.hosts.retain(|_, host| host.expires >= now);
    }

    /// The questions that are due now, for the time their answers take.
    fn questions(&self, now: Instant) -> Vec<(Vec<u8>, SocketAddrV4)> {
        let mut tables = lock(&self.tables);
        let due = |host: &Listing| host.questions > 0 && host.ask <= now && !host.hides_ping();
        let ask = |(address, host): (&SocketAddrV4, &mut Listing)| {
            let (packet, answer) = challenge(&host.title, host.instance, *address);
            host.question = Some(Question { asked: now, answer });
            host.ask = now + LONGEST_TRIP;
            host.questions -= 1;
            (packet, *address)
        };
        tables.hosts.iter_mut().filter(|(_, host)| due(host)).map(ask).collect()
    }

    /// What is sent again because no answer came. A packet that is lost is lost for good otherwise: the games of 0.1.3
    /// ask again for neither of the two.
    pub fn repeats(&self, now: Instant) -> Vec<(Vec<u8>, SocketAddrV4)> {
        let mut tables = lock(&self.tables);
        let Tables { messages, pending, hosts, .. } = &mut *tables;
        let mut out = Vec::new();
        for (address, host) in pending {
            if host.allowed >= host.challenge.len() && host.repeats.due(now) {
                host.allowed -= host.challenge.len();
                out.push((host.challenge.clone(), *address));
            }
        }
        messages.retain_mut(|message| {
            if message.repeats.due(now) {
                message.left -= 1;
                out.push((message.packet.clone(), message.host));
            }
            message.left > 0 && hosts.contains_key(&message.host)
        });
        out
    }

    /// The games on the list, and how many of them have a measured round trip.
    pub fn listings(&self) -> (usize, usize) {
        let tables = lock(&self.tables);
        (tables.hosts.len(), tables.hosts.values().filter(|host| host.known().ping.is_some()).count())
    }

    fn title(&self, name: &[u8]) -> Option<&Arc<Title>> {
        self.titles.get(name).filter(|title| title.services.list)
    }

    /// One packet; the answer to its sender.
    fn packet(&self, packet: Packet<'_>, from: SocketAddrV4) -> Option<Vec<u8>> {
        self.packet_at(packet, from, Instant::now())
    }

    /// The same at any time. This, [`Self::repeats`] and [`Self::forward_at`] are public for the fuzzer.
    pub fn packet_at(&self, packet: Packet<'_>, from: SocketAddrV4, now: Instant) -> Option<Vec<u8>> {
        let mut guard = lock(&self.tables);
        let tables = &mut *guard;
        match packet {
            Packet::Available { title } => Some(qr2::availability(self.titles.get(title).is_some())),
            Packet::Report { instance, info } => {
                let title = Arc::clone(self.title(info.get(b"gamename".as_slice())?)?);
                // A NAT that rebinds the reporting port (symmetric, or a mapping that timed out during a game) moves
                // the host to a new source port. Its instance key says it is the same host: the listing at the old
                // port goes instead of staying for 90 s.
                let old = |address: &SocketAddrV4, known: Instance| {
                    *address != from && address.ip() == from.ip() && known == instance
                };
                let same = |(address, host): &(&SocketAddrV4, &Listing)| {
                    host.instance == instance && (**address == from || old(address, host.instance))
                };
                let trips = tables.hosts.iter().find(same).map(|(_, host)| host.trips.clone()).unwrap_or_default();
                tables.pending.retain(|address, host| !old(address, host.instance));
                tables.hosts.retain(|address, host| !old(address, host.instance) && host.expires >= now);
                if info.get(b"statechanged".as_slice()).is_some_and(|state| state == b"2") {
                    tables.pending.remove(&from);
                    tables.hosts.remove(&from);
                    return None;
                }
                if !tables.hosts.contains_key(&from) && !tables.pending.contains_key(&from) {
                    let same_ip = tables.hosts.keys().filter(|address| address.ip() == from.ip()).count();
                    if tables.hosts.len() as u64 >= self.limits.hosts || same_ip as u64 >= self.limits.hosts_per_ip {
                        return None;
                    }
                    if tables.pending.len() >= MOST_PENDING
                        && let Some(oldest) = tables.pending.iter().min_by_key(|(_, host)| host.expires)
                    {
                        let oldest = *oldest.0;
                        tables.pending.remove(&oldest);
                    }
                }
                // The bytes of the packet: kind and instance, the values with their zero bytes, the last zero byte.
                let size = 6 + info.iter().map(|(key, value)| key.len() + value.len() + 2).sum::<usize>();
                let (packet, answer) = challenge(&title, instance, from);
                let waiting = Pending {
                    expires: now + PENDING,
                    asked: now,
                    trips,
                    instance,
                    title,
                    info,
                    answer,
                    allowed: size.saturating_sub(packet.len()),
                    challenge: packet.clone(),
                    repeats: Repeats::new(now),
                };
                tables.pending.insert(from, waiting);
                Some(packet)
            }
            Packet::Answer { instance, answer } => {
                if let Some(host) = tables.hosts.get_mut(&from).filter(|host| host.instance == instance)
                    && let Some(question) = host.question.take_if(|question| answers(answer, &question.answer))
                {
                    host.trips.add(now.saturating_duration_since(question.asked));
                    host.ask = now + ASK_PAUSE;
                    if host.trips.0.len() >= ENOUGH_TRIPS {
                        host.questions = 0;
                    }
                    self.metrics.host_pings.one();
                    return None;
                }
                let right =
                    |host: &&Pending| host.expires >= now && host.instance == instance && answers(answer, &host.answer);
                tables.pending.get(&from).filter(right)?;
                let Pending { asked, mut trips, title, info, repeats, .. } = tables.pending.remove(&from)?;
                // After a repeat nobody knows which of the two was answered.
                if repeats.pause == REPEAT_PAUSE {
                    trips.add(now.saturating_duration_since(asked));
                    self.metrics.host_pings.one();
                }
                let order = tables.hosts.get(&from).map_or(tables.order, |listed| listed.order);
                tables.order += 1;
                let (expires, ask) = (now + LISTED, now + ASK_PAUSE);
                let questions = if trips.0.len() < ENOUGH_TRIPS { MOST_QUESTIONS } else { 0 };
                let listing = Listing { expires, order, instance, title, info, trips, question: None, ask, questions };
                tables.hosts.insert(from, listing);
                Some(qr2::registered(instance))
            }
            Packet::KeepAlive { instance } => {
                let host = tables.hosts.get_mut(&from).filter(|host| host.instance == instance)?;
                host.expires = host.expires.max(now + LISTED);
                // One more round trip with each, so that a host that was slow for a while does not look far away for long.
                host.questions = host.questions.max(1);
                None
            }
            Packet::Received { instance, number } => {
                tables.hosts.get(&from).filter(|host| host.instance == instance)?;
                tables.messages.retain(|message| message.host != from || message.number != number);
                None
            }
        }
    }

    /// The plain answer to a list request. `hidden`: hosts whose games are too old by now; who could still join them
    /// has a newer one.
    fn list(&self, title: &Title, viewer: Ipv4Addr, columns: &[&[u8]], hidden: &HashSet<Vec<u8>>) -> Vec<u8> {
        let tables = lock(&self.tables);
        let hosts = tables.shown(title, hidden);
        qr2::list_answer(viewer, columns, hosts.into_iter().map(|(address, host)| (*address, &host.info, host.known())))
    }

    /// The same games for people, in the same order.
    pub fn open_games(&self, title: &Title, hidden: &HashSet<Vec<u8>>) -> Vec<OpenGame> {
        let tables = lock(&self.tables);
        tables.shown(title, hidden).into_iter().map(|(_, host)| title.module.open_game(&host.info)).collect()
    }

    /// Passes a player's negotiation message to the host it wants to join.
    fn forward(&self, title: &Title, to: SocketAddrV4, message: &[u8]) {
        if let Some(packet) = self.forward_at(title, to, message, Instant::now()) {
            self.send(&packet, to);
        }
    }

    pub fn forward_at(&self, title: &Title, to: SocketAddrV4, message: &[u8], now: Instant) -> Option<Vec<u8>> {
        let mut tables = lock(&self.tables);
        let host = tables.hosts.get(&to).filter(|host| host.expires >= now && host.title.name == title.name)?;
        let instance = host.instance;
        let waiting = || tables.messages.iter().filter(|known| known.host == to);
        // The player asks again: the same message with the same number, which the host may have already.
        if let Some(known) = waiting().find(|known| known.packet.ends_with(message)) {
            return Some(known.packet.clone());
        }
        let number = random::bytes();
        let packet = qr2::forward(instance, number, message);
        if waiting().count() < MOST_WAITING {
            let repeats = Repeats::new(now);
            tables.messages.push(Message { host: to, number, packet: packet.clone(), left: MOST_REPEATS, repeats });
        }
        Some(packet)
    }
}

/// One connection to the game list.
pub async fn serve(shared: &Arc<Shared>, stream: &mut TcpStream, ip: Ipv4Addr) -> Result<()> {
    let size = u16::from_be_bytes(read_array(stream, 60).await?);
    if !LIST_REQUEST.contains(&size) {
        return Ok(());
    }
    let mut request = vec![0; usize::from(size) - 2];
    read_exact(stream, &mut request, 60).await?;
    let Some(request) = qr2::parse_list_request(&request) else { return Ok(()) };
    let directory = &shared.directory;
    let Some(title) = directory.title(request.title) else { return Ok(()) };
    let answer = directory.list(title, ip, &request.columns, &shared.hub.refused_hosts(title));
    write_all(stream, &qr2::seal_list(&request.seed, &title.key, &random::bytes(), answer), 60).await?;

    // A joining player sends its cookie on the same connection.
    let mut cookies = Bucket::new(2, 4);
    loop {
        let message: [u8; COOKIE_MESSAGE] = read_array(stream, 300).await?;
        let Some((host, message)) = qr2::parse_cookie_message(&message).filter(|_| cookies.take(1.0)) else {
            return Ok(());
        };
        directory.forward(title, host, message);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::ini::Ini;

    const HOST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 9), 6500);
    const VIEWER: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 77);

    fn directory() -> Directory {
        let ini = Ini::parse("[games]\ngame=KEY\n").unwrap();
        let (limits, metrics) = (Arc::new(Limits::read(&ini).unwrap()), Arc::new(Metrics::default()));
        let gate = Arc::new(Gate::new(true, &limits, Arc::clone(&metrics)));
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        Directory::new(socket, Arc::new(Titles::read(&ini).unwrap()), limits, gate, metrics)
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    /// The host's side: what it says to a challenge.
    fn reply(directory: &Directory, challenge: &[u8], from: SocketAddrV4, now: Instant) -> Option<Vec<u8>> {
        assert_eq!(challenge[..7], *b"\xfe\xfd\x01abcd");
        let mut answer = b"\x01abcd".to_vec();
        answer.extend(qr2_response(&challenge[7..challenge.len() - 1], b"KEY"));
        answer.push(0);
        directory.packet_at(qr2::parse(&answer).unwrap(), from, now)
    }

    /// A report that is answered after `trip`.
    fn report(directory: &Directory, more: &[u8], from: SocketAddrV4, now: Instant, trip: Duration) {
        let report = [b"\x03abcdgamename\0game\0", more, b"\0"].concat();
        let challenge = directory.packet_at(qr2::parse(&report).unwrap(), from, now).unwrap();
        assert_eq!(reply(directory, &challenge, from, now + trip).unwrap(), qr2::registered(*b"abcd"));
    }

    fn pings(directory: &Directory) -> Vec<Option<u32>> {
        let tables = lock(&directory.tables);
        tables.hosts.values().map(|host| host.known().ping).collect()
    }

    /// The column as a player sees it.
    fn column(directory: &Directory) -> Vec<u8> {
        let title = Arc::clone(directory.title(b"game").unwrap());
        let plain = directory.list(&title, VIEWER, &[qr2::PING], &HashSet::new());
        let row = &plain[7 + 9 + 1 + 7..plain.len() - 5];
        row.strip_prefix(b"\xff").unwrap().strip_suffix(b"\0").unwrap().to_vec()
    }

    #[test]
    fn the_shortest_of_the_newest_round_trips() {
        let (directory, start) = (directory(), Instant::now());
        report(&directory, b"ws_ping\x001\0", HOST, start, ms(60));
        assert_eq!(column(&directory), b"60", "measured with the first report; not what the host says");
        assert!(directory.questions(start + ms(500)).is_empty());
        // The server asks twice more, by itself.
        let mut now = start + ms(60) + ASK_PAUSE;
        for trip in [40, 90] {
            let questions = directory.questions(now);
            assert_eq!((questions.len(), questions[0].1), (1, HOST));
            assert_eq!(reply(&directory, &questions[0].0, HOST, now + ms(trip)), None);
            assert_eq!(reply(&directory, &questions[0].0, HOST, now + ms(1)), None, "an answer counts once");
            now += ms(trip) + ASK_PAUSE;
        }
        assert_eq!(column(&directory), b"40");
        assert!(directory.questions(now + ms(60_000)).is_empty(), "three are enough");
        // Each later report and each keep-alive brings another one; five count.
        for trip in [50, 51] {
            now += ms(20_000);
            assert_eq!(directory.packet_at(Packet::KeepAlive { instance: *b"abcd" }, HOST, now), None);
            let questions = directory.questions(now);
            reply(&directory, &questions[0].0, HOST, now + ms(trip));
            assert!(directory.questions(now + ms(10_000)).is_empty());
        }
        now += ms(20_000);
        report(&directory, b"", HOST, now, ms(52));
        assert_eq!(column(&directory), b"40");
        report(&directory, b"", HOST, now + ms(60_000), ms(53));
        assert_eq!(column(&directory), b"50");
        assert_eq!(directory.listings(), (1, 1));
    }

    #[test]
    fn a_busy_host_is_asked_again() {
        let (directory, start) = (directory(), Instant::now());
        // It loads a level when it is listed: eight seconds without an answer to anything.
        report(&directory, b"", HOST, start, ms(8000));
        assert_eq!(pings(&directory), [None], "that was no way");
        assert_eq!(column(&directory), b"");
        let mut now = start + ms(8000) + ASK_PAUSE;
        let lost = directory.questions(now);
        assert_eq!(lost.len(), 1);
        assert!(directory.questions(now + ms(1900)).is_empty(), "one question at a time");
        now += LONGEST_TRIP;
        let question = directory.questions(now);
        assert_eq!(reply(&directory, &lost[0].0, HOST, now + ms(1)), None);
        assert_eq!(pings(&directory), [None], "the answer to an older question");
        reply(&directory, &question[0].0, HOST, now + ms(30));
        assert_eq!(pings(&directory), [Some(30)]);
    }

    #[test]
    fn questions_end() {
        let (directory, start) = (directory(), Instant::now());
        report(&directory, b"", HOST, start, ms(5000));
        let asked = (5..80).filter(|second| !directory.questions(start + ms(second * 1000)).is_empty()).count();
        assert_eq!(asked, usize::from(MOST_QUESTIONS));
        assert_eq!(pings(&directory), [None]);
    }

    #[test]
    fn another_port_is_the_same_way_and_another_host_is_not() {
        let (directory, start) = (directory(), Instant::now());
        report(&directory, b"", HOST, start, ms(30));
        let moved = SocketAddrV4::new(*HOST.ip(), 7000);
        report(&directory, b"", moved, start + ms(1000), ms(70));
        assert_eq!(pings(&directory), [Some(30)]);
        let other = SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, 10), 6500);
        report(&directory, b"", other, start + ms(1000), ms(70));
        let mut both = pings(&directory);
        both.sort_unstable();
        assert_eq!(both, [Some(30), Some(70)]);
    }

    #[test]
    fn a_host_may_keep_it_to_itself() {
        let (directory, start) = (directory(), Instant::now());
        report(&directory, b"ws_ping\0off\0", HOST, start, ms(30));
        assert_eq!((column(&directory), directory.listings()), (vec![], (1, 0)));
        assert!(directory.questions(start + ms(10_000)).is_empty());
    }

    #[test]
    fn a_lost_challenge_comes_again_but_never_more_than_was_sent() {
        let (directory, start) = (directory(), Instant::now());
        for (length, values, times) in [(0, 0, 0), (40, 1, 1), (100, 5, 5)] {
            let more: String = (0..values).map(|n| format!("x{n}\0{}\0", "1".repeat(length))).collect();
            let report = [b"\x03abcdgamename\0game\0".as_slice(), more.as_bytes(), b"\0"].concat();
            let challenge = directory.packet_at(qr2::parse(&report).unwrap(), HOST, start).unwrap();
            let sent: Vec<_> = (1..300)
                .flat_map(|tenth| directory.repeats(start + ms(100) * tenth))
                .inspect(|(packet, to)| {
                    assert_eq!((packet, *to), (&challenge, HOST));
                })
                .collect();
            assert_eq!(sent.len(), times);
            assert!((sent.len() + 1) * challenge.len() <= report.len().max(challenge.len()));
            let registered = reply(&directory, &challenge, HOST, start + ms(29_000));
            assert_eq!(registered.unwrap(), qr2::registered(*b"abcd"));
            assert!(directory.repeats(start + ms(60_000)).is_empty());
        }
        assert_eq!(pings(&directory), [None], "which of them was answered is not known, so neither is the way");
    }

    #[test]
    fn a_message_for_a_host_comes_again_until_it_is_there() {
        let (directory, start) = (directory(), Instant::now());
        let title = Arc::clone(directory.title(b"game").unwrap());
        assert_eq!(directory.forward_at(&title, HOST, b"messageAAA", start), None, "an unknown host");
        report(&directory, b"", HOST, start, ms(60));
        let packet = directory.forward_at(&title, HOST, b"messageAAA", start).unwrap();
        // The player asks again: nothing new for the host.
        assert_eq!(directory.forward_at(&title, HOST, b"messageAAA", start + ms(50)).unwrap(), packet);
        let sent = |from: u64, to: u64| -> Vec<u64> {
            (from..to).filter(|&at| !directory.repeats(start + ms(at)).is_empty()).collect()
        };
        assert_eq!(sent(1, 3000), [700, 2100]);
        // Another host's answer, or one to another message, ends nothing.
        let received = |instance, number, from| {
            directory.packet_at(Packet::Received { instance, number }, from, start);
        };
        let number: [u8; 4] = packet[7..11].try_into().unwrap();
        received(*b"abcd", number, SocketAddrV4::new(*HOST.ip(), 9));
        received(*b"abcx", number, HOST);
        received(*b"abcd", [0; 4], HOST);
        assert_eq!(sent(3000, 6000), [4900]);
        received(*b"abcd", number, HOST);
        assert_eq!(sent(6000, 30_000), [0; 0]);
        // Without an answer it ends, too, and a crowd of players does not become a flood for the host.
        for player in 0..20 {
            assert!(directory.forward_at(&title, HOST, &[b'm', player], start).is_some());
        }
        let repeats: usize = (1..60_000).map(|at| directory.repeats(start + ms(at)).len()).sum();
        assert_eq!(repeats, MOST_WAITING * usize::from(MOST_REPEATS));
    }
}
