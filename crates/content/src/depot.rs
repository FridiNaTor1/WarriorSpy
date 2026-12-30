// SPDX-License-Identifier: MIT
//! What the server has: pieces, the packs made of them, and the rooms that use the packs.
//!
//! One mutex guards the index; no method holds it while it reads or writes a piece. A piece is known by its hash
//! alone, so whatever many packs, rooms or evenings have in common is stored once, and asked for once: the first
//! connection that can send it claims it, for half a minute.
//!
//! What one message can make the server do here must not grow with what the server has: every connection knows its own
//! claims and waits, every piece its packs, every pack how much of it is here.

use crate::blocks::Blocks;
use crate::disk::{Disk, RoomId};
use crate::settings::Limits;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::Notify;
use warriorspy::core::random::hex;
use warriorspy_proto::content::{self, Description, Hash, Refusal};

pub type ConnectionId = u64;

/// A piece: its hash and its size. A pack may lie about the size of a piece; then it waits for one that nobody has,
/// and the packs that tell the truth are not touched by it.
pub type Key = (Hash, u32);

/// What a small piece counts for on the disk and in the day's allowance: a file takes a block there and a place in the
/// index, however short it is.
pub const SMALLEST: u64 = 32 * 1024;
/// How long others wait for somebody who was asked for a piece, before one of them is asked, too.
const PATIENCE: Duration = Duration::from_secs(30);
/// Files and pieces of all packs together, and of those of one account: they are what takes the memory.
const PARTS: usize = 500_000;
const ACCOUNT_PARTS: usize = 32_768;
/// Packs that an account has in all rooms.
const ACCOUNT_PACKS: usize = 256;

/// Bytes that a piece counts for.
pub fn cost(size: u32) -> u64 {
    u64::from(size).next_multiple_of(4096).max(SMALLEST)
}

/// Who is told when something happens: a connection and its bell.
#[derive(Clone)]
pub struct Bell {
    pub connection: ConnectionId,
    pub ring: Arc<Notify>,
}

/// A pack that some room uses. It never changes.
pub struct Pack {
    pub id: Hash,
    pub text: Vec<u8>,
    pub bytes: u64,
    pub pieces: Vec<Key>,
    /// The places of the pieces, sorted by piece: the same ones side by side.
    order: Vec<u32>,
    files: HashSet<Hash>,
    /// Files and pieces.
    parts: usize,
    /// What its pieces count for.
    cost: u64,
}

impl Pack {
    fn new(text: Vec<u8>) -> Option<Self> {
        let known = Description::decode(&text)?;
        let files = known.files.iter().map(|file| file.hash).collect();
        let (id, bytes, sizes) = (content::hash(&text), known.bytes(), known.sizes());
        let parts = known.files.len() + known.pieces.len();
        let pieces: Vec<Key> = known.pieces.into_iter().zip(sizes).collect();
        let mut order: Vec<u32> = (0..pieces.len() as u32).collect();
        order.sort_unstable_by_key(|&at| pieces[at as usize]);
        let mut pack = Self { id, text, bytes, pieces, order, files, parts, cost: 0 };
        pack.cost = pack.distinct().map(|(key, _)| cost(key.1)).sum();
        Some(pack)
    }

    fn is_blocked(&self, blocks: &Blocks) -> bool {
        let blocked = |hash| blocks.hashes.contains(hash);
        blocked(&self.id) || self.files.iter().any(blocked) || self.pieces.iter().any(|(hash, _)| blocked(hash))
    }

    /// The pieces, each once, and how often it is there.
    fn distinct(&self) -> impl Iterator<Item = (Key, usize)> {
        let key = |at: &u32| self.pieces[*at as usize];
        self.order.chunk_by(move |a, b| key(a) == key(b)).map(move |same| (key(&same[0]), same.len()))
    }

    /// How often a piece is there.
    fn times(&self, key: &Key) -> usize {
        let from = self.order.partition_point(|&at| self.pieces[at as usize] < *key);
        self.order[from..].iter().take_while(|&&at| self.pieces[at as usize] == *key).count()
    }
}

struct Piece {
    /// Live packs that contain it.
    packs: Vec<Arc<Pack>>,
    stored: bool,
    /// Its hash was checked since the start.
    checked: bool,
    /// Who was asked for it, and when. Mostly one; another one when the last does not send it.
    claims: Vec<(ConnectionId, Instant)>,
    /// Unix time of the last use, for the clean-up.
    used: i64,
    waiting: Vec<Bell>,
}

impl Piece {
    fn new(stored: bool, used: i64) -> Self {
        Self { packs: Vec::new(), stored, checked: false, claims: Vec::new(), used, waiting: Vec::new() }
    }
}

struct Live {
    pack: Arc<Pack>,
    /// Rooms that use it.
    rooms: u32,
    /// Connections that can send its pieces.
    offered: Vec<Bell>,
    /// Pieces that somebody waits for: these first.
    wishes: VecDeque<u32>,
    /// How many of its pieces are here.
    stored: usize,
    /// All pieces before this one are here, or somebody was asked for them.
    next: usize,
}

/// What a connection has to do with the index.
#[derive(Default)]
struct Hand {
    claims: HashSet<Key>,
    waits: HashSet<Key>,
    offers: HashSet<Hash>,
}

#[derive(Default)]
struct Room {
    /// The packs and who offered them.
    packs: Vec<(Hash, u64)>,
    used: i64,
    /// The time that the disk knows.
    noted: i64,
    /// Those who need a pack that is not here yet.
    waiting: Vec<(Hash, Bell)>,
    connections: u32,
}

#[derive(Default)]
struct State {
    pieces: HashMap<Key, Piece>,
    packs: HashMap<Hash, Live>,
    rooms: HashMap<RoomId, Room>,
    hands: HashMap<ConnectionId, Hand>,
    /// Which packs each account offered, and where.
    accounts: HashMap<u64, Vec<(RoomId, Hash)>>,
    /// What the pieces on the disk count for, and those of them that no pack uses.
    stored: u64,
    unused: u64,
    /// Files and pieces of all live packs.
    parts: usize,
    blocks: Blocks,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub pieces: usize,
    pub bytes: u64,
    pub packs: usize,
    pub rooms: usize,
}

/// Whether a piece can be sent now.
#[derive(Debug, PartialEq, Eq)]
pub enum Ready {
    Yes,
    /// The bell rings when it has come.
    Later,
    Never,
}

pub struct Depot {
    pub disk: Disk,
    limits: Limits,
    state: Mutex<State>,
}

impl State {
    fn pack_joins(&mut self, pack: Arc<Pack>, now: i64) {
        if let Some(live) = self.packs.get_mut(&pack.id) {
            live.rooms += 1;
            return;
        }
        let mut stored = 0;
        for (key, times) in pack.distinct() {
            let piece = self.pieces.entry(key).or_insert_with(|| Piece::new(false, now));
            if piece.stored {
                stored += times;
                self.unused -= if piece.packs.is_empty() { cost(key.1) } else { 0 };
            }
            piece.packs.push(Arc::clone(&pack));
            piece.used = now;
        }
        self.parts += pack.parts;
        let (offered, wishes) = (Vec::new(), VecDeque::new());
        self.packs.insert(pack.id, Live { pack, rooms: 1, offered, wishes, stored, next: 0 });
    }

    /// Whether the pack is gone with it: no other room uses it.
    fn pack_leaves(&mut self, id: &Hash, now: i64) -> bool {
        let Some(live) = self.packs.get_mut(id) else { return false };
        live.rooms -= 1;
        if live.rooms > 0 {
            return false;
        }
        let Some(live) = self.packs.remove(id) else { return false };
        self.parts -= live.pack.parts;
        for (key, _) in live.pack.distinct() {
            let Some(piece) = self.pieces.get_mut(&key) else { continue };
            piece.packs.retain(|pack| pack.id != *id);
            piece.used = now;
            if !piece.packs.is_empty() {
                continue;
            }
            for bell in piece.waiting.drain(..) {
                if let Some(hand) = self.hands.get_mut(&bell.connection) {
                    hand.waits.remove(&key);
                }
                bell.ring.notify_one();
            }
            if piece.stored {
                self.unused += cost(key.1);
            } else if let Some(piece) = self.pieces.remove(&key) {
                self.drop_claims(&key, &piece.claims);
            }
        }
        for bell in &live.offered {
            if let Some(hand) = self.hands.get_mut(&bell.connection) {
                hand.offers.remove(id);
            }
            bell.ring.notify_one();
        }
        true
    }

    fn drop_claims(&mut self, key: &Key, claims: &[(ConnectionId, Instant)]) {
        for (connection, _) in claims {
            if let Some(hand) = self.hands.get_mut(connection) {
                hand.claims.remove(key);
            }
        }
    }

    /// The piece is on the disk now, or no longer.
    fn is_here(&mut self, key: &Key, here: bool) {
        let Some(piece) = self.pieces.get_mut(key).filter(|piece| piece.stored != here) else { return };
        piece.stored = here;
        let bytes = cost(key.1);
        let count = |sum: &mut u64| if here { *sum += bytes } else { *sum -= bytes };
        count(&mut self.stored);
        if piece.packs.is_empty() {
            count(&mut self.unused);
        }
        for pack in &piece.packs {
            let Some(live) = self.packs.get_mut(&pack.id) else { continue };
            if here {
                live.stored += pack.times(key);
            } else {
                live.stored -= pack.times(key);
                live.next = 0;
                live.offered.iter().for_each(|bell| bell.ring.notify_one());
            }
        }
    }

    /// The connection does not send these pieces: others may, and look again at what is missing.
    fn give_up(&mut self, connection: ConnectionId, keys: impl IntoIterator<Item = Key>) {
        for key in keys {
            if let Some(hand) = self.hands.get_mut(&connection) {
                hand.claims.remove(&key);
            }
            let Some(piece) = self.pieces.get_mut(&key) else { continue };
            piece.claims.retain(|(by, _)| *by != connection);
            for pack in piece.packs.iter().filter(|_| !piece.stored) {
                let Some(live) = self.packs.get_mut(&pack.id) else { continue };
                live.next = 0;
                live.offered.iter().for_each(|bell| bell.ring.notify_one());
            }
        }
    }

    fn stop_waiting(&mut self, connection: ConnectionId, keys: impl IntoIterator<Item = Key>) {
        for key in keys {
            if let Some(piece) = self.pieces.get_mut(&key) {
                piece.waiting.retain(|bell| bell.connection != connection);
            }
            if let Some(hand) = self.hands.get_mut(&connection) {
                hand.waits.remove(&key);
            }
        }
    }
}

impl Depot {
    /// Finds everything again that was there before a restart.
    pub fn open(disk: Disk, limits: Limits, now: i64) -> io::Result<Self> {
        let mut state = State { blocks: Blocks::read(&disk.path("blocked"))?, ..State::default() };
        for found in disk.pieces()? {
            state.stored += cost(found.size);
            state.unused += cost(found.size);
            state.pieces.insert((found.hash, found.size), Piece::new(true, found.used));
        }
        for (number, used, packs) in disk.rooms()? {
            let mut room = Room { used, noted: used, ..Room::default() };
            for (id, account) in packs {
                let known = state.packs.get(&id).map(|live| Arc::clone(&live.pack));
                let pack = known.or_else(|| Some(Arc::new(Pack::new(disk.read_pack(&id).ok()?)?)));
                let Some(pack) = pack.filter(|pack| !pack.is_blocked(&state.blocks)) else { continue };
                state.pack_joins(pack, used);
                state.accounts.entry(account).or_default().push((number, id));
                room.packs.push((id, account));
            }
            state.rooms.insert(number, room);
        }
        for id in disk.packs()?.iter().filter(|id| !state.packs.contains_key(*id)) {
            disk.remove_pack(id);
        }
        let depot = Self { disk, limits, state: Mutex::new(state) };
        depot.tidy(now);
        Ok(depot)
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn counts(&self) -> Counts {
        let state = self.lock();
        let pieces = state.pieces.values().filter(|piece| piece.stored).count();
        Counts { pieces, bytes: state.stored, packs: state.packs.len(), rooms: state.rooms.len() }
    }

    /// A player with a ticket for the room is here.
    pub fn enter(&self, room: &RoomId, connection: ConnectionId, now: i64) {
        let mut state = self.lock();
        state.hands.insert(connection, Hand::default());
        let entry = state.rooms.entry(*room).or_default();
        entry.connections += 1;
        entry.used = now;
    }

    /// The connection is over: what it was to send others may send, and nobody rings its bell any more.
    pub fn leave(&self, room: &RoomId, connection: ConnectionId, now: i64) {
        let mut state = self.lock();
        if let Some(hand) = state.hands.remove(&connection) {
            for id in &hand.offers {
                if let Some(live) = state.packs.get_mut(id) {
                    live.offered.retain(|bell| bell.connection != connection);
                }
            }
            state.give_up(connection, hand.claims);
            state.stop_waiting(connection, hand.waits);
        }
        let Some(entry) = state.rooms.get_mut(room) else { return };
        entry.connections -= 1;
        entry.used = now;
        entry.waiting.retain(|(_, bell)| bell.connection != connection);
        if entry.packs.is_empty() && entry.connections == 0 {
            state.rooms.remove(room);
        }
    }

    /// A player has a pack for its room. The bell rings whenever there may be something to send ([`Depot::want`]).
    /// `most`: the bytes of a pack that the player may offer.
    pub fn offer(
        &self,
        room: &RoomId,
        account: u64,
        bell: &Bell,
        text: Vec<u8>,
        most: u64,
        now: i64,
    ) -> Result<Arc<Pack>, Refusal> {
        let pack = Pack::new(text).ok_or(Refusal::BadRequest)?;
        let known = Description::decode(&pack.text).ok_or(Refusal::BadRequest)?;
        let limits = &self.limits;
        if pack.bytes > limits.pack_bytes.min(most)
            || known.files.len() as u64 > limits.pack_files
            || known.files.iter().any(|file| file.size > limits.file_bytes)
        {
            return Err(Refusal::TooLarge);
        }
        let mut state = self.lock();
        if pack.is_blocked(&state.blocks) || state.blocks.accounts.contains(&account) {
            return Err(Refusal::Blocked);
        }
        let here = state.rooms.get(room).is_some_and(|entry| entry.packs.iter().any(|(id, _)| *id == pack.id));
        let pack = match state.packs.get(&pack.id) {
            Some(live) => Arc::clone(&live.pack),
            None => Arc::new(pack),
        };
        if !here {
            let entry = state.rooms.entry(*room).or_default();
            let others: Vec<Hash> = entry.packs.iter().map(|(id, _)| *id).collect();
            let bytes: u64 = others.iter().filter_map(|id| Some(state.packs.get(id)?.pack.bytes)).sum();
            if others.len() as u64 >= limits.room_packs || bytes + pack.bytes > limits.room_bytes {
                return Err(Refusal::TooLarge);
            }
            if !self.has_place(&mut state, account, &pack, now) {
                return Err(Refusal::Full);
            }
            state.pack_joins(Arc::clone(&pack), now);
            state.accounts.entry(account).or_default().push((*room, pack.id));
            let packs = {
                let entry = state.rooms.entry(*room).or_default();
                entry.packs.push((pack.id, account));
                entry.packs.clone()
            };
            // Only whether it can fit: the place is taken when the pieces come, so that a promise costs nobody anything.
            let is_new = |key: &Key| !state.pieces.get(key).is_some_and(|piece| piece.stored);
            let new = pack.distinct().filter(|(key, _)| is_new(key)).map(|(key, _)| cost(key.1)).sum();
            let fits = new == 0 || self.missing(&state, new).is_some_and(|over| over <= state.unused);
            let noted = fits && self.disk.write_pack(&pack.id, &pack.text).is_ok();
            if !noted || self.disk.write_room(room, &packs).is_err() {
                self.take_back(&mut state, room, &pack.id, now);
                return Err(Refusal::Full);
            }
        }
        // Without a hand the connection has ended meanwhile.
        let State { packs, hands, .. } = &mut *state;
        if let (Some(live), Some(hand)) = (packs.get_mut(&pack.id), hands.get_mut(&bell.connection))
            && hand.offers.insert(pack.id)
        {
            live.offered.push(bell.clone());
        }
        if let Some(entry) = state.rooms.get_mut(room) {
            let (come, wait) = std::mem::take(&mut entry.waiting).into_iter().partition(|(id, _)| *id == pack.id);
            entry.waiting = wait;
            let come: Vec<(Hash, Bell)> = come;
            come.iter().for_each(|(_, bell)| bell.ring.notify_one());
        }
        Ok(pack)
    }

    /// Whether the account may have one more pack, and the index has room for it. If not, packs of rooms where nobody
    /// is make room, the longest unused first: whoever comes back offers them again.
    fn has_place(&self, state: &mut State, account: u64, pack: &Pack, now: i64) -> bool {
        loop {
            let offered = state.accounts.get(&account).map(Vec::as_slice).unwrap_or_default();
            let others: HashSet<Hash> = offered.iter().map(|(_, id)| *id).filter(|id| *id != pack.id).collect();
            let sum = |of: fn(&Pack) -> u64| -> u64 {
                others.iter().filter_map(|id| Some(of(&state.packs.get(id)?.pack))).sum::<u64>() + of(pack)
            };
            if offered.len() < ACCOUNT_PACKS
                && sum(|pack| pack.parts as u64) <= ACCOUNT_PARTS as u64
                && sum(|pack| pack.cost) <= self.limits.account_bytes
            {
                break;
            }
            let empty = |(room, _): &&(RoomId, Hash)| state.rooms.get(room).is_some_and(|room| room.connections == 0);
            let used = |(room, _): &&(RoomId, Hash)| state.rooms.get(room).map(|room| room.used);
            let Some((room, id)) = offered.iter().filter(empty).min_by_key(used).copied() else { return false };
            self.take_back(state, &room, &id, now);
        }
        while !state.packs.contains_key(&pack.id) && state.parts + pack.parts > PARTS {
            let empty = state.rooms.iter().filter(|(_, room)| room.connections == 0 && !room.packs.is_empty());
            let oldest = empty.min_by_key(|(_, room)| room.used);
            let Some((room, packs)) = oldest.map(|(room, entry)| (*room, entry.packs.clone())) else { return false };
            packs.iter().for_each(|(id, _)| self.take_back(state, &room, id, now));
        }
        true
    }

    /// The bytes that have to go before `new` ones fit on the disk; `None` when it does not answer.
    fn missing(&self, state: &State, new: u64) -> Option<u64> {
        let over = (state.stored + new).saturating_sub(self.limits.disk_bytes);
        Some(over.max((new + self.limits.disk_free).saturating_sub(self.disk.free().ok()?)))
    }

    /// Whether `new` bytes fit on the disk, after cleaning up if need be. Then more goes than has to, so that not
    /// every piece needs a look at all others.
    fn make_room(&self, state: &mut State, new: u64) -> bool {
        match self.missing(state, new) {
            Some(0) => true,
            Some(over) if over <= state.unused => {
                self.clean_up(state, over.max(self.limits.disk_bytes / 64));
                true
            }
            _ => false,
        }
    }

    /// Removes pieces that no pack uses, the longest unused first, until `bytes` are free.
    fn clean_up(&self, state: &mut State, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let unused = state.pieces.iter().filter(|(_, piece)| piece.packs.is_empty());
        let mut unused: Vec<(i64, Key)> = unused.map(|(key, piece)| (piece.used, *key)).collect();
        unused.sort_unstable();
        let mut gone = 0;
        for (_, key) in unused {
            if gone >= bytes {
                break;
            }
            self.drop_unused(state, std::iter::once(key));
            gone += cost(key.1);
        }
    }

    fn take_back(&self, state: &mut State, room: &RoomId, id: &Hash, now: i64) {
        let Some(entry) = state.rooms.get_mut(room) else { return };
        let Some(at) = entry.packs.iter().position(|(known, _)| known == id) else { return };
        let (_, account) = entry.packs.remove(at);
        let packs = entry.packs.clone();
        if packs.is_empty() && entry.connections == 0 {
            state.rooms.remove(room);
        }
        if let Some(offered) = state.accounts.get_mut(&account) {
            offered.retain(|entry| *entry != (*room, *id));
            if offered.is_empty() {
                state.accounts.remove(&account);
            }
        }
        if let Err(error) = self.disk.write_room(room, &packs) {
            log::warn!("cannot write down a room's packs: {error}");
        }
        if state.pack_leaves(id, now) {
            self.disk.remove_pack(id);
        }
    }

    /// The room has the pack no more. `anybodys`: also when another account offered it.
    pub fn withdraw(&self, room: &RoomId, id: &Hash, account: u64, anybodys: bool, now: i64) {
        let mut state = self.lock();
        let mine = |entry: &Room| entry.packs.iter().any(|(known, by)| known == id && (anybodys || *by == account));
        if state.rooms.get(room).is_some_and(mine) {
            self.take_back(&mut state, room, id, now);
        }
    }

    /// Takes back everything that an account offered, and removes the pieces that nothing else uses.
    pub fn forget_account(&self, account: u64, now: i64) -> usize {
        self.forget_offers(&mut self.lock(), account, now)
    }

    fn forget_offers(&self, state: &mut State, account: u64, now: i64) -> usize {
        let found = state.accounts.get(&account).cloned().unwrap_or_default();
        for (room, id) in &found {
            let pack = state.packs.get(id).map(|live| Arc::clone(&live.pack));
            self.take_back(state, room, id, now);
            self.drop_unused(state, pack.iter().flat_map(|pack| pack.pieces.iter().copied()));
        }
        found.len()
    }

    fn drop_unused(&self, state: &mut State, keys: impl Iterator<Item = Key>) {
        for key in keys {
            if state.pieces.get(&key).is_some_and(|piece| piece.packs.is_empty()) {
                state.is_here(&key, false);
                state.pieces.remove(&key);
                self.disk.remove_piece(&key);
            }
        }
    }

    /// The same for a piece of which only the hash is known.
    fn drop_unused_hash(&self, state: &mut State, hashes: &HashSet<Hash>) {
        if !hashes.is_empty() {
            let keys: Vec<Key> = state.pieces.keys().filter(|(hash, _)| hashes.contains(hash)).copied().collect();
            self.drop_unused(state, keys.into_iter());
        }
    }

    /// Takes every pack out of every room for which `matches` says so, with the pieces that nothing else uses.
    fn drop_packs(&self, state: &mut State, now: i64, matches: impl Fn(&Pack) -> bool) -> usize {
        let packs: Vec<Arc<Pack>> =
            state.packs.values().map(|live| Arc::clone(&live.pack)).filter(|pack| matches(pack)).collect();
        for pack in &packs {
            let uses =
                |(room, entry): (&RoomId, &Room)| entry.packs.iter().any(|(id, _)| *id == pack.id).then_some(*room);
            let rooms: Vec<RoomId> = state.rooms.iter().filter_map(uses).collect();
            rooms.iter().for_each(|room| self.take_back(state, room, &pack.id, now));
            self.drop_unused(state, pack.pieces.iter().copied());
        }
        packs.len()
    }

    /// Removes the pack, file or piece with this hash now; it may be offered again.
    pub fn forget_hash(&self, hash: &Hash, now: i64) -> usize {
        let blocks = Blocks { hashes: HashSet::from([*hash]), ..Blocks::default() };
        let mut state = self.lock();
        let gone = self.drop_packs(&mut state, now, |pack| pack.is_blocked(&blocks));
        self.drop_unused_hash(&mut state, &blocks.hashes);
        gone
    }

    /// Takes over what an administrator blocks, and removes what is blocked now.
    pub fn block(&self, blocks: Blocks, now: i64) -> usize {
        let mut state = self.lock();
        let mut gone = self.drop_packs(&mut state, now, |pack| pack.is_blocked(&blocks));
        self.drop_unused_hash(&mut state, &blocks.hashes);
        for &account in &blocks.accounts {
            gone += self.forget_offers(&mut state, account, now);
        }
        state.blocks = blocks;
        gone
    }

    /// A pack that the room has; otherwise the bell rings when somebody offers it.
    pub fn find(&self, room: &RoomId, id: &Hash, bell: &Bell) -> Option<Arc<Pack>> {
        let mut state = self.lock();
        let entry = state.rooms.get_mut(room)?;
        if entry.packs.iter().any(|(known, _)| known == id) {
            return state.packs.get(id).map(|live| Arc::clone(&live.pack));
        }
        let known = |(waits, other): &(Hash, Bell)| waits == id && other.connection == bell.connection;
        if !entry.waiting.iter().any(known) {
            entry.waiting.push((*id, bell.clone()));
        }
        None
    }

    /// The connection needs the pack no more, nor these pieces of it.
    pub fn stop(&self, room: &RoomId, id: &Hash, connection: ConnectionId, pieces: Vec<Key>) {
        let mut state = self.lock();
        if let Some(entry) = state.rooms.get_mut(room) {
            entry.waiting.retain(|(waits, bell)| waits != id || bell.connection != connection);
        }
        state.stop_waiting(connection, pieces);
    }

    /// Why the room does not have this offer of the account any more.
    pub fn why_gone(&self, account: u64, pack: &Pack) -> Refusal {
        let state = self.lock();
        let blocked = state.blocks.accounts.contains(&account) || pack.is_blocked(&state.blocks);
        if blocked { Refusal::Blocked } else { Refusal::Gone }
    }

    /// Whether the room still has the pack.
    pub fn has(&self, room: &RoomId, id: &Hash) -> bool {
        self.lock().rooms.get(room).is_some_and(|entry| entry.packs.iter().any(|(known, _)| known == id))
    }

    /// Pieces of a pack that the server has.
    pub fn stored(&self, pack: &Pack) -> usize {
        self.lock().packs.get(&pack.id).map_or(0, |live| live.stored)
    }

    /// Up to `count` pieces that this connection is to send now: first those that somebody waits for, then in order.
    /// `again`: also looks at those that others were asked for and have not sent. That is a look at the whole pack, so
    /// not each time.
    pub fn want(&self, connection: ConnectionId, id: &Hash, count: usize, again: bool, now: Instant) -> Vec<u32> {
        let mut state = self.lock();
        let State { pieces, packs, hands, .. } = &mut *state;
        let (Some(live), Some(hand)) = (packs.get_mut(id), hands.get_mut(&connection)) else { return Vec::new() };
        let mut out = Vec::new();
        let mut claim = |at: u32| {
            let Some(key) = live.pack.pieces.get(at as usize) else { return false };
            let Some(piece) = pieces.get_mut(key).filter(|piece| !piece.stored) else { return false };
            let is_free = piece.claims.last().is_none_or(|(_, since)| now.duration_since(*since) > PATIENCE);
            if is_free && !piece.claims.iter().any(|(by, _)| *by == connection) {
                piece.claims.push((connection, now));
                hand.claims.insert(*key);
                out.push(at);
            }
            out.len() >= count
        };
        while let Some(at) = live.wishes.pop_front() {
            if claim(at) {
                return out;
            }
        }
        for at in if again { 0 } else { live.next }..live.pack.pieces.len() {
            live.next = live.next.max(at + 1);
            if claim(at as u32) {
                break;
            }
        }
        out
    }

    /// Whether the connection was asked for this piece and nobody else has sent it.
    pub fn expects(&self, connection: ConnectionId, key: &Key) -> bool {
        self.lock()
            .pieces
            .get(key)
            .is_some_and(|piece| !piece.stored && piece.claims.iter().any(|(by, _)| *by == connection))
    }

    /// Others may send what the connection has not sent of a pack.
    pub fn give_up(&self, connection: ConnectionId, pack: &Pack, pieces: impl IntoIterator<Item = u32>) {
        let keys = pieces.into_iter().filter_map(|at| pack.pieces.get(at as usize).copied());
        self.lock().give_up(connection, keys);
    }

    /// Stores a piece whose hash and size were checked. Blocks for the time of the write.
    pub fn store(&self, key: &Key, bytes: &[u8]) -> Result<(), Refusal> {
        if !self.make_room(&mut self.lock(), cost(key.1)) {
            return Err(Refusal::Full);
        }
        if let Err(error) = self.disk.write_piece(&key.0, bytes) {
            log::warn!("cannot store a piece: {error}");
            return Err(Refusal::Full);
        }
        let mut state = self.lock();
        let Some(piece) = state.pieces.get_mut(key) else {
            self.disk.remove_piece(key); // nobody needs it any more
            return Ok(());
        };
        if !piece.stored {
            piece.checked = true;
            let (claims, waiting) = (std::mem::take(&mut piece.claims), std::mem::take(&mut piece.waiting));
            state.is_here(key, true);
            state.drop_claims(key, &claims);
            for bell in waiting {
                if let Some(hand) = state.hands.get_mut(&bell.connection) {
                    hand.waits.remove(key);
                }
                bell.ring.notify_one();
            }
        }
        Ok(())
    }

    /// Whether piece `at` of a pack can be sent; if not, it is wanted before others.
    pub fn ready(&self, pack: &Pack, at: u32, bell: &Bell) -> Ready {
        let mut state = self.lock();
        let State { pieces, packs, hands, .. } = &mut *state;
        let Some(key) = pack.pieces.get(at as usize) else { return Ready::Never };
        let (Some(piece), Some(live)) = (pieces.get_mut(key), packs.get_mut(&pack.id)) else { return Ready::Never };
        if piece.stored {
            return Ready::Yes;
        }
        if !piece.waiting.iter().any(|known| known.connection == bell.connection) {
            piece.waiting.push(bell.clone());
            if let Some(hand) = hands.get_mut(&bell.connection) {
                hand.waits.insert(*key);
            }
        }
        if piece.claims.is_empty() && !live.wishes.contains(&at) && live.wishes.len() < 4 * content::MAX_ASKED {
            live.wishes.push_back(at);
            live.offered.iter().for_each(|bell| bell.ring.notify_one());
        }
        Ready::Later
    }

    /// Reads a piece; `None` when it is damaged or gone: then it is wanted again. Blocks for the time of the read.
    pub fn read(&self, key: &Key) -> Option<Vec<u8>> {
        let checked = self.lock().pieces.get(key).filter(|piece| piece.stored)?.checked;
        let read = self.disk.read_piece(&key.0, !checked).ok().filter(|bytes| bytes.len() == key.1 as usize);
        let mut state = self.lock();
        let piece = state.pieces.get_mut(key)?;
        if read.is_some() {
            piece.checked = true;
            return read;
        }
        if piece.stored {
            log::warn!("piece {} is damaged on the disk", hex(&key.0));
            self.disk.remove_piece(key);
            let is_unused = piece.packs.is_empty();
            state.is_here(key, false);
            if is_unused {
                state.pieces.remove(key);
            }
        }
        None
    }

    /// Forgets the rooms that nobody used for long and the pieces that no room needed for longer.
    pub fn tidy(&self, now: i64) {
        let mut state = self.lock();
        let old = now - (self.limits.room_hours * 3600).min(1 << 40) as i64;
        for (number, room) in &mut state.rooms {
            if room.connections > 0 {
                room.used = now;
            }
            if room.used - room.noted >= 600 && !room.packs.is_empty() {
                room.noted = room.used;
                self.disk.touch_room(number, room.used);
            }
        }
        let over = state.rooms.iter().filter(|(_, room)| room.connections == 0 && room.used < old);
        let over: Vec<(RoomId, Vec<Hash>)> =
            over.map(|(number, room)| (*number, room.packs.iter().map(|(id, _)| *id).collect())).collect();
        for (number, packs) in over {
            for id in packs {
                let pieces = state.packs.get(&id).map(|live| Arc::clone(&live.pack));
                self.take_back(&mut state, &number, &id, now);
                if !state.packs.contains_key(&id) {
                    pieces.iter().flat_map(|pack| &pack.pieces).for_each(|(hash, _)| self.disk.touch_piece(hash, now));
                }
            }
            state.rooms.remove(&number);
        }
        let old = now - (self.limits.keep_days * 86_400).min(1 << 40) as i64;
        let unused = state.pieces.iter().filter(|(_, piece)| piece.packs.is_empty() && piece.used < old);
        let unused: Vec<Key> = unused.map(|(key, _)| *key).collect();
        self.drop_unused(&mut state, unused.into_iter());
        let over = state.stored.saturating_sub(self.limits.disk_bytes);
        self.clean_up(&mut state, over);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use warriorspy_proto::content::{File, PIECE};

    const ROOM: RoomId = [1; 16];

    struct Bench {
        depot: Depot,
        folder: tempfile::TempDir,
    }

    fn bench() -> Bench {
        let folder = tempfile::tempdir().unwrap();
        let limits = Limits { disk_free: 0, ..Limits::default() };
        Bench { depot: Depot::open(Disk::open(folder.path()).unwrap(), limits, 0).unwrap(), folder }
    }

    impl Bench {
        fn player(&self, connection: ConnectionId) -> Bell {
            self.depot.enter(&ROOM, connection, 0);
            Bell { connection, ring: Arc::default() }
        }

        fn offer(&self, bell: &Bell, text: &[u8]) -> Arc<Pack> {
            self.depot.offer(&ROOM, bell.connection, bell, text.to_vec(), u64::MAX, 0).unwrap()
        }

        /// What is counted is what is there.
        fn check(&self) {
            let state = self.depot.lock();
            let sum = |all: bool| -> u64 {
                let stored = state.pieces.iter().filter(|(_, piece)| piece.stored && (all || piece.packs.is_empty()));
                stored.map(|(key, _)| cost(key.1)).sum()
            };
            assert_eq!((state.stored, state.unused), (sum(true), sum(false)));
            assert_eq!(state.parts, state.packs.values().map(|live| live.pack.parts).sum::<usize>());
            for live in state.packs.values() {
                let here = live.pack.pieces.iter().filter(|key| state.pieces[*key].stored).count();
                assert_eq!(live.stored, here);
                assert!(live.offered.iter().all(|bell| state.hands[&bell.connection].offers.contains(&live.pack.id)));
            }
            for (key, piece) in &state.pieces {
                assert!(piece.stored || !piece.packs.is_empty());
                assert!(piece.claims.iter().all(|(by, _)| state.hands[by].claims.contains(key)));
                assert!(piece.waiting.iter().all(|bell| state.hands[&bell.connection].waits.contains(key)));
            }
            let claims: usize = state.hands.values().map(|hand| hand.claims.len() + hand.waits.len()).sum();
            let known: usize = state.pieces.values().map(|piece| piece.claims.len() + piece.waiting.len()).sum();
            assert_eq!(claims, known);
            let offered: usize = state.accounts.values().map(Vec::len).sum();
            assert_eq!(offered, state.rooms.values().map(|room| room.packs.len()).sum::<usize>());
        }
    }

    /// A pack of whole pieces, each filled with its byte.
    fn text(pieces: &[u8]) -> Vec<u8> {
        let hashes = pieces.iter().map(|&byte| content::hash(&vec![byte; PIECE])).collect();
        let file = File { name: "a".into(), size: (pieces.len() * PIECE) as u64, hash: [0; 32] };
        Description { files: vec![file], pieces: hashes }.encode()
    }

    fn send(bench: &Bench, pack: &Pack, at: u32, byte: u8) {
        bench.depot.store(&pack.pieces[at as usize], &vec![byte; PIECE]).unwrap();
        bench.check();
    }

    #[test]
    fn whoever_does_not_send_a_piece_does_not_keep_it_from_others() {
        let (bench, now) = (bench(), Instant::now());
        let (slow, other) = (bench.player(1), bench.player(2));
        let pack = bench.offer(&slow, &text(&[1, 2, 3]));
        bench.offer(&other, &text(&[1, 2, 3]));
        let want = |bell: &Bell, again, now| bench.depot.want(bell.connection, &pack.id, 8, again, now);
        assert_eq!(want(&slow, true, now), [0, 1, 2]);
        assert!(want(&other, true, now + PATIENCE).is_empty());
        let later = now + PATIENCE + Duration::from_secs(1);
        assert!(want(&slow, true, later).is_empty(), "it was asked already");
        assert_eq!(want(&other, true, later), [0, 1, 2]);
        // Both may bring it.
        assert!(bench.depot.expects(1, &pack.pieces[0]) && bench.depot.expects(2, &pack.pieces[0]));
        send(&bench, &pack, 0, 1);
        assert!(!bench.depot.expects(1, &pack.pieces[0]) && !bench.depot.expects(2, &pack.pieces[0]));
        bench.depot.give_up(2, &pack, [1, 2]);
        bench.check();
        bench.depot.leave(&ROOM, 1, 0);
        bench.check();
        assert_eq!(want(&other, false, later), [1, 2]);
    }

    /// Everything that players can do, in any order, in three rooms that have pieces in common.
    #[test]
    fn whatever_happens_the_counts_stay_right() {
        let mut bench = bench();
        bench.depot.limits.disk_bytes = 5 * PIECE as u64;
        let mut state = 1u32;
        let mut any = |below: u32| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 16) % below
        };
        let mut bells: HashMap<u64, Bell> = HashMap::new();
        let mut packs: Vec<Arc<Pack>> = Vec::new();
        for now in 0..4000 {
            let (connection, room) = (u64::from(any(6)), [any(3) as u8; 16]);
            let depot = &bench.depot;
            let room = bells.get(&connection).map_or(room, |_| [connection as u8 % 3; 16]);
            let Some(bell) = bells.get(&connection).cloned() else {
                depot.enter(&[connection as u8 % 3; 16], connection, now);
                bells.insert(connection, Bell { connection, ring: Arc::default() });
                continue;
            };
            let pack = (!packs.is_empty()).then(|| Arc::clone(&packs[any(packs.len() as u32) as usize]));
            match (any(12), pack) {
                (0, _) => {
                    depot.leave(&room, connection, now);
                    bells.remove(&connection);
                }
                (1 | 2, _) => {
                    let pieces: Vec<u8> = (0..=any(3)).map(|_| any(7) as u8).collect();
                    if let Ok(pack) = depot.offer(&room, connection / 2, &bell, text(&pieces), u64::MAX, now) {
                        packs.push(pack);
                    }
                }
                (3 | 4, Some(pack)) => {
                    let later = Instant::now() + Duration::from_secs(u64::from(any(2)) * 40);
                    depot.want(connection, &pack.id, 3, any(2) == 0, later);
                }
                (5 | 6, Some(pack)) => {
                    let byte = (0..7).find(|&byte| content::hash(&vec![byte; PIECE]) == pack.pieces[0].0).unwrap();
                    let _ = depot.store(&pack.pieces[0], &vec![byte; PIECE]);
                }
                (7, Some(pack)) => _ = depot.ready(&pack, any(4), &bell),
                (8, Some(pack)) => depot.withdraw(&room, &pack.id, connection / 2, any(2) == 0, now),
                (9, Some(pack)) => depot.give_up(connection, &pack, 0..2),
                (10, Some(pack)) if any(4) == 0 => _ = depot.forget_hash(&pack.pieces[0].0, now),
                (11, Some(pack)) => depot.stop(&room, &pack.id, connection, vec![pack.pieces[0]]),
                _ => depot.tidy(now),
            }
            bench.check();
            assert!(bench.depot.lock().stored <= 5 * PIECE as u64);
        }
        assert!(packs.len() > 100);
    }

    #[test]
    fn a_need_that_is_over_leaves_nothing() {
        let bench = bench();
        let (host, guest) = (bench.player(1), bench.player(2));
        for n in 0..100u8 {
            assert!(bench.depot.find(&ROOM, &[n; 32], &guest).is_none());
            bench.depot.stop(&ROOM, &[n; 32], 2, Vec::new());
        }
        assert!(bench.depot.lock().rooms[&ROOM].waiting.is_empty());
        let pack = bench.offer(&host, &text(&[1, 2]));
        assert_eq!(bench.depot.ready(&pack, 1, &guest), Ready::Later);
        bench.check();
        bench.depot.stop(&ROOM, &pack.id, 2, vec![pack.pieces[1]]);
        assert!(bench.depot.lock().hands[&2].waits.is_empty());
        bench.check();
    }

    #[test]
    fn the_counts_stay_right() {
        let bench = bench();
        let (host, guest) = (bench.player(1), bench.player(2));
        let one = bench.offer(&host, &text(&[1, 2, 1]));
        let two = bench.offer(&guest, &text(&[2, 3]));
        bench.check();
        assert_eq!(bench.depot.want(1, &one.id, 8, false, Instant::now()), [0, 1]);
        assert_eq!(bench.depot.ready(&two, 0, &guest), Ready::Later);
        send(&bench, &one, 0, 1);
        assert_eq!((bench.depot.stored(&one), bench.depot.stored(&two)), (2, 0));
        send(&bench, &one, 1, 2);
        assert_eq!((bench.depot.stored(&one), bench.depot.stored(&two)), (3, 1));
        // A damaged piece is missed by every pack that has it.
        std::fs::write(
            bench.depot.disk.path("pieces").join(&hex(&one.pieces[1].0)[..2]).join(&hex(&one.pieces[1].0)[2..]),
            "x",
        )
        .unwrap();
        assert!(bench.depot.read(&one.pieces[1]).is_none());
        bench.check();
        assert_eq!((bench.depot.stored(&one), bench.depot.stored(&two)), (2, 0));
        assert_eq!(bench.depot.want(1, &one.id, 8, false, Instant::now()), [1]);
        bench.depot.withdraw(&ROOM, &one.id, 1, false, 0);
        bench.check();
        assert_eq!(bench.depot.forget_account(2, 0), 1);
        bench.check();
        bench.depot.leave(&ROOM, 1, 0);
        bench.depot.leave(&ROOM, 2, 0);
        bench.check();
        assert!(bench.depot.lock().rooms.is_empty() && bench.depot.lock().hands.is_empty());
        // A file that a power failure cut off is another piece with the same name: cleaning it up spares the right one.
        let whole = vec![9; PIECE];
        bench.depot.disk.write_piece(&content::hash(&whole), &whole[..100]).unwrap();
        let limits = Limits { disk_free: 0, ..Limits::default() };
        let bench = Bench { depot: Depot::open(Disk::open(bench.folder.path()).unwrap(), limits, 0).unwrap(), ..bench };
        let host = bench.player(1);
        let pack = bench.offer(&host, &text(&[9]));
        assert_eq!(bench.depot.stored(&pack), 0);
        send(&bench, &pack, 0, 9);
        bench.depot.enter(&ROOM, 5, i64::MAX / 2);
        bench.depot.tidy(i64::MAX / 2);
        bench.check();
        assert_eq!(bench.depot.read(&pack.pieces[0]).unwrap(), whole);
        // An offer that ends after its connection does not wait for it.
        bench.depot.leave(&ROOM, 1, 0);
        let late = bench.offer(&host, &text(&[7]));
        assert!(bench.depot.lock().packs[&late.id].offered.is_empty());
    }
}
