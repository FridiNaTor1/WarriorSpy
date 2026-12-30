// SPDX-License-Identifier: MIT
//! One connection: a player of a room who offers packs, needs some, or both.
//!
//! Two loops share it. The reader takes the client's messages and stores the pieces that come in; the writer sends
//! answers, asks for missing pieces and passes on what others need. A bell wakes the writer, whoever rings it.

use crate::depot::{Bell, ConnectionId, Key, Pack, Ready, SMALLEST};
use crate::server::{Held, Shared};
use crate::speed::{Gate, MESSAGE};
use std::collections::{BTreeMap, HashSet, VecDeque};
use std::io;
use std::net::IpAddr;
use std::sync::atomic::{AtomicI64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::Notify;
use tokio::time::timeout;
use warriorspy::core::random::hex;
use warriorspy::core::{clock, logging, net, random};
use warriorspy_proto::channel::{self, Direction};
use warriorspy_proto::content::{
    self, Hash, MAX_ASKED, MAX_DESCRIPTION, MAX_MESSAGE, PART, PIECE, Reader, Refusal, Ticket, kind,
};
use warriorspy_proto::seal::TAG;

/// Pieces a client is asked for ahead of time: enough for 160 Mbit/s over a way of 100 ms.
const WINDOW: usize = 8;
/// Packs that one connection offers and needs at the same time.
const MAX_PACKS: usize = 64;
/// Seconds of silence after which a client is gone. It sends a ping now and then.
const SILENCE: u64 = 60;
/// Between two looks at what others were asked for and have not sent.
const LOOK_AGAIN: Duration = Duration::from_secs(5);
/// The least that a message with a piece or a description counts for.
const LEAST: usize = 512;
/// Between two messages about how much of an offer is here.
const TELL: Duration = Duration::from_millis(250);
/// Answers that wait for a client that does not read them.
const MAX_ANSWERS: usize = 256;
/// Seconds that this machine's clock may be behind the main server's. (Ahead: as long as a ticket counts.)
const BEHIND: u64 = 3600;
/// From this difference on, the log says that the clocks should be set.
const NOTICED: u64 = 60;

struct Offer {
    pack: Arc<Pack>,
    /// Pieces it was asked for and has not sent.
    owed: HashSet<u32>,
    told: Option<usize>,
}

struct Need {
    id: Hash,
    pack: Option<Arc<Pack>>,
}

/// A description on its way in.
struct Announced {
    number: u32,
    id: Hash,
    size: usize,
    /// Bytes that came.
    came: usize,
    /// They; `None` when the offer was refused already and the rest is only taken in.
    text: Option<Vec<u8>>,
    held: Held,
}

struct Partial {
    number: u32,
    at: u32,
    bytes: Vec<u8>,
}

#[derive(Default)]
struct Work {
    answers: VecDeque<Vec<u8>>,
    offers: BTreeMap<u32, Offer>,
    needs: BTreeMap<u32, Need>,
    asked: VecDeque<(u32, u32)>,
    looked: Option<Instant>,
    /// The connection ends after the answers.
    over: bool,
}

pub struct Link {
    shared: Arc<Shared>,
    bell: Bell,
    ticket: Mutex<Ticket>,
    account: u64,
    room: [u8; 16],
    work: Mutex<Work>,
    /// The speed the client wants at most.
    own: Gate,
    gates: Arc<Gates>,
}

/// The speeds of one account.
pub struct Gates {
    pub up: Gate,
    pub down: Gate,
    /// Messages, however short: each makes the server do something.
    pub messages: Gate,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The next message, or `None` when it is damaged or too long.
/// `seconds`: how long to wait for its beginning, and then for its end.
async fn receive(stream: &mut OwnedReadHalf, keys: &mut Direction, seconds: u64) -> io::Result<Option<Vec<u8>>> {
    let mut size = [0; 2];
    timeout(Duration::from_secs(seconds), stream.read_exact(&mut size)).await??;
    let size = usize::from(u16::from_be_bytes(size));
    if !(TAG + 1..=MAX_MESSAGE + TAG).contains(&size) {
        return Ok(None);
    }
    let mut sealed = vec![0; size];
    timeout(Duration::from_secs(seconds), stream.read_exact(&mut sealed)).await??;
    Ok(keys.open(&sealed))
}

async fn send(stream: &mut OwnedWriteHalf, keys: &mut Direction, message: &[u8]) -> io::Result<()> {
    timeout(Duration::from_secs(SILENCE), stream.write_all(&keys.seal(message))).await?
}

fn refusal(number: u32, why: Refusal, again: u64) -> Vec<u8> {
    let again = u32::try_from(again).unwrap_or(u32::MAX);
    content::message(kind::REFUSED, &[&number.to_be_bytes(), &[why as u8], &again.to_be_bytes()])
}

fn numbers(kind: u8, numbers: &[u32]) -> Vec<u8> {
    let mut out = vec![kind];
    numbers.iter().for_each(|number| out.extend_from_slice(&number.to_be_bytes()));
    out
}

/// The ticket, when it counts here and now, or why it does not.
fn admit(shared: &Shared, sealed: &[u8]) -> Result<Ticket, &'static str> {
    let ticket = Ticket::open(sealed, &shared.settings.tickets).ok_or("a ticket that the main server did not sign")?;
    if ticket.server != shared.name {
        return Err("a ticket for another content server");
    }
    let ticket = timely(ticket, clock::unix().unsigned_abs())?;
    if ticket.account == 0 { Err("a ticket without an account") } else { Ok(ticket) }
}

/// Only the main server can sign a time that has not come yet, so such a ticket is new and this clock is behind.
/// It counts from now on for as long as it was meant to.
fn timely(mut ticket: Ticket, now: u64) -> Result<Ticket, &'static str> {
    let behind = ticket.issued.saturating_sub(now);
    let lasts = ticket.expires.saturating_sub(ticket.issued);
    if behind > BEHIND || lasts > 86_400 {
        return Err("a ticket from the future: set the clocks of both servers");
    }
    if behind > NOTICED {
        static SAID: AtomicI64 = AtomicI64::new(0);
        let hour = clock::unix() / 3600;
        if SAID.swap(hour, Relaxed) != hour {
            log::warn!("this machine's clock is {behind} seconds behind the main server's: set the clocks of both");
        }
    }
    ticket.issued -= behind;
    ticket.expires = ticket.issued + lasts;
    if ticket.expires <= now { Err("a ticket that has ended, or this clock is ahead") } else { Ok(ticket) }
}

pub async fn serve(shared: &Arc<Shared>, mut stream: TcpStream, ip: IpAddr) -> io::Result<()> {
    let head: [u8; 4] = net::read_array(&mut stream, 10).await?;
    if head != channel::MAGIC {
        return Ok(());
    }
    if !shared.handshake(ip) {
        logging::refused(ip, "handshake", "rate limit");
        return Ok(());
    }
    let client = net::read_array(&mut stream, 10).await?;
    let Some((hello, keys)) = channel::accept(&shared.secret, &random::bytes(), &client) else { return Ok(()) };
    net::write_all(&mut stream, &hello, 10).await?;
    // The system keeps little that was not sent yet, so a new speed counts at once and a PONG is never late.
    let socket = socket2::SockRef::from(&stream);
    let _ = socket.set_tcp_notsent_lowat(128 * 1024);
    // It does not take every lost packet for a full line, as the usual one does. Not every machine has it.
    if socket.set_tcp_congestion(b"bbr").is_err() {
        static SAID: Once = Once::new();
        SAID.call_once(|| log::info!("no BBR on this machine: slower for players whose line loses packets"));
    }

    let (mut reader, mut writer) = stream.into_split();
    let (mut inbound, mut outbound) = (keys.inbound, keys.outbound);
    let first = receive(&mut reader, &mut inbound, 10).await?;
    let sealed = first.as_deref().and_then(|first| first.strip_prefix(&[kind::HELLO, content::VERSION]));
    let entered =
        sealed.ok_or("no ticket").and_then(|sealed| admit(shared, sealed)).map_err(|why| (Refusal::Ticket, why));
    let entered = entered.and_then(|ticket| match shared.enter_account(ticket.account) {
        Some(gates) => Ok((ticket, gates)),
        None => Err((Refusal::Full, "account limit")),
    });
    match entered {
        Ok((ticket, gates)) => {
            let link = Link::new(shared, ticket, gates);
            let done = link.run((&mut reader, &mut inbound), (&mut writer, &mut outbound)).await;
            drop(link);
            if let Err(error) = done {
                log::debug!("connection from {ip}: {error}");
            }
        }
        Err((why, words)) => {
            shared.metrics.refused.one();
            logging::refused(ip, "connection", words);
            send(&mut writer, &mut outbound, &refusal(0, why, 0)).await?;
        }
    }
    if let Ok(stream) = reader.reunite(writer) {
        net::finish(stream).await;
    }
    Ok(())
}

impl Link {
    fn new(shared: &Arc<Shared>, ticket: Ticket, gates: Arc<Gates>) -> Self {
        let bell = Bell { connection: shared.next_connection(), ring: Arc::new(Notify::new()) };
        shared.depot.enter(&ticket.room, bell.connection, clock::unix());
        log::debug!("account {} in room {} of {}", ticket.account, hex(&ticket.room[..4]), ticket.title);
        Self {
            shared: Arc::clone(shared),
            bell,
            account: ticket.account,
            room: ticket.room,
            ticket: Mutex::new(ticket),
            work: Mutex::default(),
            own: Gate::new(0),
            gates,
        }
    }

    fn connection(&self) -> ConnectionId {
        self.bell.connection
    }

    async fn run(
        &self,
        (reader, inbound): (&mut OwnedReadHalf, &mut Direction),
        (writer, outbound): (&mut OwnedWriteHalf, &mut Direction),
    ) -> io::Result<()> {
        self.answer(self.welcome());
        let mut writing = std::pin::pin!(self.write(writer, outbound));
        let last = tokio::select! {
            read = self.read(reader, inbound) => read?,
            written = &mut writing => return written,
        };
        let Some(last) = last else { return Ok(()) };
        // The message that is on its way ends first; then the client reads why this is the end.
        self.answer(last);
        lock(&self.work).over = true;
        timeout(Duration::from_secs(5), writing).await?
    }

    fn answer(&self, message: Vec<u8>) {
        let mut work = lock(&self.work);
        work.over |= work.answers.len() >= MAX_ANSWERS;
        if !work.over {
            work.answers.push_back(message);
        }
        drop(work);
        self.bell.ring.notify_one();
    }

    fn refuse(&self, number: u32, why: Refusal) {
        self.shared.metrics.refused.one();
        let again = match why {
            Refusal::Limited => 86_400 - clock::unix().rem_euclid(86_400).unsigned_abs(),
            Refusal::Full => 600,
            _ => 0,
        };
        self.answer(refusal(number, why, again));
    }

    /// Bytes the account may still send and get today.
    fn left(&self) -> (u64, u64) {
        let (limits, ticket) = (&self.shared.settings.limits, lock(&self.ticket));
        let (up, down) = self.shared.used_today(self.account);
        let (day_up, day_down) = (limits.day_up.min(ticket.day_up), limits.day_down.min(ticket.day_down));
        (day_up.saturating_sub(up), day_down.saturating_sub(down))
    }

    fn welcome(&self) -> Vec<u8> {
        let seconds = lock(&self.ticket).expires.saturating_sub(clock::unix().unsigned_abs());
        let seconds = u32::try_from(seconds).unwrap_or(u32::MAX);
        let (up, down) = self.left();
        content::message(kind::WELCOME, &[&seconds.to_be_bytes(), &up.to_be_bytes(), &down.to_be_bytes()])
    }

    /// Takes messages until the client closes; the last answer when it did something that ends the connection.
    async fn read(&self, stream: &mut OwnedReadHalf, keys: &mut Direction) -> io::Result<Option<Vec<u8>>> {
        let (mut announced, mut partial) = (None, None);
        loop {
            let Some(message) = receive(stream, keys, SILENCE).await? else { return Ok(None) };
            if lock(&self.work).over {
                return Ok(None); // it does not read the answers
            }
            let (kind, body) = (message[0], &message[1..]);
            // Not reading on is what slows the client down.
            if matches!(kind, kind::PIECE | kind::TEXT) {
                self.shared.use_today(self.account, body.len() as u64, 0);
                self.take_in(body.len().max(LEAST)).await;
            } else {
                self.gates.messages.pass(MESSAGE).await;
            }
            let done = if kind == kind::PIECE {
                self.piece(body, &mut partial).await
            } else {
                self.message(kind, body, &mut announced).await
            };
            if let Err(why) = done {
                return Ok(Some(refusal(0, why, 0)));
            }
        }
    }

    async fn take_in(&self, bytes: usize) {
        self.gates.up.pass(bytes).await;
        self.shared.up.pass(bytes).await;
    }

    /// The need is over: nobody rings this connection's bell for it any more.
    fn forget_need(&self, work: &mut Work, number: u32) {
        let Some(need) = work.needs.remove(&number) else { return };
        let key = |at: u32| need.pack.as_ref()?.pieces.get(at as usize).copied();
        let pieces = work.asked.iter().filter(|(of, _)| *of == number).filter_map(|(_, at)| key(*at)).collect();
        work.asked.retain(|(of, _)| *of != number);
        self.shared.depot.stop(&self.room, &need.id, self.connection(), pieces);
    }

    /// The offer is over: others may send what this client was asked for.
    fn forget_offer(&self, work: &mut Work, number: u32) {
        if let Some(offer) = work.offers.remove(&number) {
            self.shared.depot.give_up(self.connection(), &offer.pack, offer.owed);
        }
    }

    /// Why this client may not offer a pack with a description of `size` bytes, if so.
    fn may_not_offer(&self, size: usize) -> Option<Refusal> {
        let ticket = lock(&self.ticket);
        if !ticket.offers {
            return Some(Refusal::NotAllowed);
        }
        // The longest that a pack within the limits can have.
        let limits = &self.shared.settings.limits;
        let pieces = (limits.pack_bytes.min(ticket.pack_bytes) / PIECE as u64).saturating_add(limits.pack_files);
        let longest = limits.pack_files.saturating_mul(296).saturating_add(pieces.saturating_mul(32)).saturating_add(6);
        (size as u64 > longest || lock(&self.work).offers.len() >= MAX_PACKS).then_some(Refusal::TooLarge)
    }

    /// Everything but pieces. An error ends the connection.
    async fn message(&self, kind: u8, body: &[u8], announced: &mut Option<Announced>) -> Result<(), Refusal> {
        const BAD: Refusal = Refusal::BadRequest;
        let depot = &self.shared.depot;
        let mut body = Reader(body);
        match kind {
            kind::TICKET => {
                let ticket = admit(&self.shared, body.0).map_err(|_| Refusal::Ticket)?;
                if (ticket.account, ticket.room) != (self.account, self.room) {
                    return Err(Refusal::Ticket);
                }
                *lock(&self.ticket) = ticket;
                self.answer(self.welcome());
            }
            kind::OFFER => {
                let (number, id) = (body.u32().ok_or(BAD)?, body.array().ok_or(BAD)?);
                let size = body.u32().ok_or(BAD)? as usize;
                let is_known = lock(&self.work).offers.contains_key(&number);
                if announced.is_some() || number == 0 || is_known || !(1..=MAX_DESCRIPTION).contains(&size) {
                    return Err(BAD);
                }
                let refused = self.may_not_offer(size).map(|why| self.refuse(number, why));
                let text = refused.is_none().then(Vec::new);
                *announced = Some(Announced { number, id, size, came: 0, text, held: Held::new(&self.shared) });
            }
            kind::TEXT => {
                let mut coming = announced.take().ok_or(BAD)?;
                if body.u32() != Some(coming.number) || coming.came + body.0.len() > coming.size {
                    return Err(BAD);
                }
                coming.came += body.0.len();
                if let Some(text) = &mut coming.text {
                    if coming.held.add(body.0.len()) {
                        text.extend_from_slice(body.0);
                    } else {
                        coming.text = None;
                        coming.held = Held::new(&self.shared);
                        self.refuse(coming.number, Refusal::Full);
                    }
                }
                if coming.came < coming.size {
                    *announced = Some(coming);
                    return Ok(());
                }
                if let Some(text) = coming.text {
                    if content::hash(&text) != coming.id {
                        return Err(Refusal::Damaged);
                    }
                    self.offer(coming.number, coming.id, text).await;
                }
            }
            kind::WITHDRAW => {
                let (number, id) = (body.u32().ok_or(BAD)?, body.array().ok_or(BAD)?);
                self.forget_offer(&mut lock(&self.work), number);
                let hosts = lock(&self.ticket).hosts;
                depot.withdraw(&self.room, &id, self.account, hosts, clock::unix());
            }
            kind::NEED => {
                let (number, id) = (body.u32().ok_or(BAD)?, body.array().ok_or(BAD)?);
                let mut work = lock(&self.work);
                if number == 0 || work.needs.len() >= MAX_PACKS || work.needs.contains_key(&number) {
                    return Err(BAD);
                }
                work.needs.insert(number, Need { id, pack: None });
            }
            kind::ASK => {
                let number = body.u32().ok_or(BAD)?;
                let mut work = lock(&self.work);
                let Some(need) = work.needs.get(&number) else { return Ok(()) }; // it is gone, and that was said
                let pieces = need.pack.as_ref().map_or(0, |pack| pack.pieces.len());
                while let Some(at) = body.u32() {
                    if at as usize >= pieces || work.asked.len() >= MAX_ASKED {
                        return Err(BAD);
                    }
                    work.asked.push_back((number, at));
                }
            }
            kind::DONE => {
                let number = body.u32().ok_or(BAD)?;
                self.forget_need(&mut lock(&self.work), number);
            }
            kind::SPEED => self.own.set(body.u64().ok_or(BAD)?),
            kind::PING if body.0.len() <= 16 => self.answer(content::message(kind::PONG, &[body.0])),
            kind::FORGET => {
                let numbers: Vec<u32> = lock(&self.work).offers.keys().copied().collect();
                numbers.iter().for_each(|number| self.forget_offer(&mut lock(&self.work), *number));
                let packs = depot.forget_account(self.account, clock::unix());
                log::info!("account {} takes everything back: {packs} packs", self.account);
            }
            _ => {} // of a later version
        }
        self.bell.ring.notify_one();
        Ok(())
    }

    async fn offer(&self, number: u32, id: Hash, text: Vec<u8>) {
        let pack_bytes = lock(&self.ticket).pack_bytes;
        // It writes to the disk, which takes a moment.
        let (shared, room, account, bell) = (Arc::clone(&self.shared), self.room, self.account, self.bell.clone());
        let offered = tokio::task::spawn_blocking(move || {
            let pack = shared.depot.offer(&room, account, &bell, text, pack_bytes, clock::unix())?;
            let missing = pack.pieces.len() - shared.depot.stored(&pack);
            log::info!(
                "account {account} offers pack {} to room {}: {} bytes, {missing} of {} pieces are new",
                hex(&pack.id),
                hex(&room[..4]),
                pack.bytes,
                pack.pieces.len()
            );
            Ok(pack)
        });
        match offered.await.unwrap_or(Err(Refusal::Full)) {
            Ok(pack) => {
                lock(&self.work).offers.insert(number, Offer { pack, owed: HashSet::new(), told: None });
                self.bell.ring.notify_one();
            }
            Err(why) => {
                log::info!("account {}: pack {} refused: {why:?}", self.account, hex(&id));
                self.refuse(number, why);
            }
        }
    }

    /// The piece's hash and size, when this client was asked for it.
    fn owed(&self, number: u32, at: u32) -> Option<Key> {
        let work = lock(&self.work);
        let offer = work.offers.get(&number).filter(|offer| offer.owed.contains(&at))?;
        offer.pack.pieces.get(at as usize).copied()
    }

    /// A part of a piece. Nothing is passed on before the whole piece is here and has its hash.
    async fn piece(&self, body: &[u8], partial: &mut Option<Partial>) -> Result<(), Refusal> {
        let mut body = Reader(body);
        let head = (|| Some((body.u32()?, body.u32()?, body.u32()? as usize)))();
        let Some((number, at, place)) = head else { return Err(Refusal::BadRequest) };
        let part = body.0;
        self.shared.metrics.bytes_in.add(part.len() as u64);
        let Some(key) = self.owed(number, at) else { return Ok(()) }; // taken back meanwhile
        let more = SMALLEST.saturating_sub(key.1.into());
        if place == 0 && more > 0 {
            // A file for every piece: thousands of tiny ones are work, too.
            self.shared.use_today(self.account, more, 0);
            self.gates.up.pass(more as usize).await;
        }
        let mut coming = match partial.take() {
            Some(coming) if place > 0 => coming,
            _ => Partial { number, at, bytes: Vec::with_capacity(key.1 as usize) },
        };
        let fits = (coming.number, coming.at, coming.bytes.len()) == (number, at, place)
            && (1..=key.1 as usize - place).contains(&part.len());
        if !fits {
            return Err(Refusal::BadRequest);
        }
        coming.bytes.extend_from_slice(part);
        if coming.bytes.len() < key.1 as usize {
            *partial = Some(coming);
            return Ok(());
        }
        let (shared, connection) = (Arc::clone(&self.shared), self.connection());
        let stored = tokio::task::spawn_blocking(move || {
            if content::hash(&coming.bytes) != key.0 {
                return Err(Refusal::Damaged);
            }
            if shared.depot.expects(connection, &key) {
                shared.depot.store(&key, &coming.bytes)?;
                shared.metrics.pieces_in.one();
            }
            Ok(())
        });
        let stored = stored.await.unwrap_or(Err(Refusal::Full));
        let mut work = lock(&self.work);
        if let Err(why) = stored {
            // The client's file is not what it said, or the disk is full: this connection sends no more of the pack.
            self.forget_offer(&mut work, number);
            drop(work);
            log::warn!("account {}: a piece was not stored: {why:?}", self.account);
            self.refuse(number, why);
        } else if let Some(offer) = work.offers.get_mut(&number) {
            offer.owed.remove(&at);
        }
        self.bell.ring.notify_one();
        Ok(())
    }

    async fn write(&self, stream: &mut OwnedWriteHalf, keys: &mut Direction) -> io::Result<()> {
        let mut told = Instant::now().checked_sub(TELL).unwrap_or_else(Instant::now);
        loop {
            self.send_answers(stream, keys).await?;
            if lock(&self.work).over {
                return Ok(());
            }
            if lock(&self.ticket).expires <= clock::unix().unsigned_abs() {
                return send(stream, keys, &refusal(0, Refusal::Ticket, 0)).await;
            }
            self.ask_for_pieces(told.elapsed() >= TELL).inspect(|()| told = Instant::now());
            self.send_descriptions(stream, keys).await?;
            if self.send_piece(stream, keys).await? || !lock(&self.work).answers.is_empty() {
                continue;
            }
            let pause = if lock(&self.work).offers.is_empty() { Duration::from_secs(1) } else { TELL };
            let _ = timeout(pause, self.bell.ring.notified()).await;
        }
    }

    async fn send_answers(&self, stream: &mut OwnedWriteHalf, keys: &mut Direction) -> io::Result<()> {
        loop {
            let Some(answer) = lock(&self.work).answers.pop_front() else { return Ok(()) };
            send(stream, keys, &answer).await?;
        }
    }

    /// Asks for what is missing of the client's offers and, with `tell`, says how much is here; `Some` when it did.
    fn ask_for_pieces(&self, tell: bool) -> Option<()> {
        let (depot, may_send) = (&self.shared.depot, self.left().0 > 0);
        let mut guard = lock(&self.work);
        let work = &mut *guard;
        let now = Instant::now();
        let again = work.looked.is_none_or(|looked| now.duration_since(looked) > LOOK_AGAIN);
        if again {
            work.looked = Some(now);
        }
        let (mut said, mut over) = (None, Vec::new());
        for (&number, offer) in &mut work.offers {
            if !depot.has(&self.room, &offer.pack.id) {
                over.push((number, depot.why_gone(self.account, &offer.pack)));
                continue;
            }
            let stored = depot.stored(&offer.pack);
            let all = offer.pack.pieces.len();
            if offer.told != Some(stored) && (tell || stored == all || offer.told.is_none()) {
                offer.told = Some(stored);
                work.answers.push_back(numbers(kind::STORED, &[number, stored as u32, all as u32]));
                said = Some(());
            }
            if stored == all || offer.owed.len() > WINDOW / 2 {
                continue;
            }
            if !may_send {
                over.push((number, Refusal::Limited));
                continue;
            }
            let count = WINDOW - offer.owed.len();
            let wanted = depot.want(self.connection(), &offer.pack.id, count, again, now);
            if !wanted.is_empty() {
                offer.owed.extend(&wanted);
                let list: Vec<u32> = std::iter::once(number).chain(wanted).collect();
                work.answers.push_back(numbers(kind::WANT, &list));
            }
        }
        for (number, _) in &over {
            self.forget_offer(work, *number);
        }
        drop(guard);
        for (number, why) in over {
            self.refuse(number, why);
        }
        said
    }

    /// The descriptions of packs that this client needs and that have come.
    async fn send_descriptions(&self, stream: &mut OwnedWriteHalf, keys: &mut Direction) -> io::Result<()> {
        let mut found = Vec::new();
        for (&number, need) in &mut lock(&self.work).needs {
            if need.pack.is_none()
                && let Some(pack) = self.shared.depot.find(&self.room, &need.id, &self.bell)
            {
                need.pack = Some(Arc::clone(&pack));
                found.push((number, pack));
            }
        }
        for (number, pack) in found {
            if self.left().1 == 0 {
                self.forget_need(&mut lock(&self.work), number);
                self.refuse(number, Refusal::Limited);
                continue;
            }
            let size = pack.text.len() as u32;
            let head = content::message(kind::PACK, &[&number.to_be_bytes(), &size.to_be_bytes()]);
            send(stream, keys, &head).await?;
            for part in pack.text.chunks(PART) {
                self.pass(part.len()).await;
                send(stream, keys, &content::message(kind::TEXT, &[&number.to_be_bytes(), part])).await?;
                self.shared.use_today(self.account, 0, part.len() as u64);
            }
        }
        Ok(())
    }

    async fn pass(&self, bytes: usize) {
        self.own.pass(bytes).await;
        self.gates.down.pass(bytes).await;
        self.shared.down.pass(bytes).await;
    }

    /// The bytes of one message: small ones on a slow line, so that a game's packets find a way between them.
    fn part(&self) -> usize {
        match self.own.rate() {
            0 => PART,
            rate => usize::try_from(rate / 100).unwrap_or(PART).clamp(1200, PART),
        }
    }

    /// The first piece of those asked for that is here; false when there is none.
    async fn send_piece(&self, stream: &mut OwnedWriteHalf, keys: &mut Direction) -> io::Result<bool> {
        let mut gone = Vec::new();
        let mut next = None;
        {
            let mut work = lock(&self.work);
            for place in 0..work.asked.len() {
                let (number, at) = work.asked[place];
                let Some(pack) = work.needs.get(&number).and_then(|need| need.pack.clone()) else { continue };
                match self.shared.depot.ready(&pack, at, &self.bell) {
                    Ready::Yes => {
                        next = Some((place, number, at, pack));
                        break;
                    }
                    Ready::Later => {}
                    Ready::Never => gone.push(number),
                }
            }
            if let Some((place, ..)) = &next {
                work.asked.remove(*place);
            }
            // A pack may be taken back while it is needed, also when no piece of it was asked for.
            let needs = &work.needs;
            let left = |need: &Need| need.pack.as_ref().is_some_and(|_| !self.shared.depot.has(&self.room, &need.id));
            gone.extend(needs.iter().filter(|(_, need)| left(need)).map(|(number, _)| *number));
            gone.sort_unstable();
            gone.dedup();
            gone.iter().for_each(|number| self.forget_need(&mut work, *number));
        }
        next = next.filter(|(_, number, ..)| !gone.contains(number));
        for number in gone {
            self.refuse(number, Refusal::Gone);
        }
        let Some((_, number, at, pack)) = next else { return Ok(false) };
        if self.left().1 == 0 {
            self.forget_need(&mut lock(&self.work), number);
            self.refuse(number, Refusal::Limited);
            return Ok(true);
        }
        let (shared, key) = (Arc::clone(&self.shared), pack.pieces[at as usize]);
        let Some(bytes) = tokio::task::spawn_blocking(move || shared.depot.read(&key)).await.unwrap_or(None) else {
            let mut work = lock(&self.work);
            if work.needs.contains_key(&number) {
                work.asked.push_back((number, at)); // it is wanted again
            }
            return Ok(true);
        };
        let mut place = 0;
        while place < bytes.len() && !lock(&self.work).over {
            let part = &bytes[place..(place + self.part()).min(bytes.len())];
            self.pass(part.len()).await;
            self.send_answers(stream, keys).await?;
            let head = [number, at, place as u32].map(u32::to_be_bytes).concat();
            send(stream, keys, &content::message(kind::PIECE, &[&head, part])).await?;
            self.shared.metrics.bytes_out.add(part.len() as u64);
            self.shared.use_today(self.account, 0, part.len() as u64);
            place += part.len();
        }
        self.shared.metrics.pieces_out.one();
        Ok(true)
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.shared.depot.leave(&self.room, self.connection(), clock::unix());
        self.shared.leave_account(self.account);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clocks_that_differ() {
        let ticket = Ticket {
            server: [0; 8],
            issued: 100_000,
            expires: 100_900,
            account: 1,
            room: [0; 16],
            offers: false,
            hosts: false,
            pack_bytes: 0,
            day_up: 0,
            day_down: 0,
            title: String::new(),
        };
        let left = |now: u64| timely(ticket.clone(), now).ok().map(|ticket| ticket.expires - now);
        assert_eq!((left(100_000), left(100_899), left(100_900)), (Some(900), Some(1), None));
        assert_eq!((left(100_600), left(99_400), left(96_400), left(96_399)), (Some(300), Some(900), Some(900), None));
        let long = Ticket { expires: 200_000, ..ticket.clone() };
        assert!(timely(long, 100_000).is_err());
        assert!(timely(Ticket { expires: 0, ..ticket }, 99_990).is_err());
    }
}
