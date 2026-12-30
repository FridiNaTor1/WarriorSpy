// SPDX-License-Identifier: MIT
//! Who is connected to the chat service: rooms, names, presence. One mutex guards it; no method waits for anything.
//!
//! Work that also needs the database (the friends list) runs on the database thread, which may lock the hub. The hub
//! never waits for the database.

use crate::core::clock;
use crate::core::limits::{Bucket, Limits};
use crate::core::metrics::Metrics;
use crate::core::random;
use crate::core::store::DeviceId;
use crate::core::versions::Version;
use crate::lock;
use crate::titles::Title;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::OwnedWriteHalf;
use tokio::sync::{Notify, watch};
use warriorspy_proto::gamespy::ChatStream;

pub type ConnectionId = u64;

/// Unsent bytes at which a connection that stopped reading is closed.
const OVERFLOW: usize = 65_536;
/// The most lobby members a joining player is told.
const LOBBY_NAMES: usize = 64;
/// The most staging rooms one connection may be in. A game is in one; without a bound a single player could take
/// every room of the server.
const ROOMS_EACH: usize = 4;

struct Queue {
    cipher: ChatStream,
    waiting: Vec<u8>,
    /// Bytes the writer took and has not finished sending.
    sending: usize,
}

struct OutboxState {
    queue: Mutex<Queue>,
    wake: Notify,
    closing: watch::Sender<bool>,
    metrics: Arc<Metrics>,
}

/// The way to one player: lines are encrypted in the order they are sent and written by the connection's own task.
#[derive(Clone)]
pub struct Outbox(Arc<OutboxState>);

impl Outbox {
    pub fn new(cipher: ChatStream, metrics: Arc<Metrics>) -> Self {
        Self(Arc::new(OutboxState {
            queue: Mutex::new(Queue { cipher, waiting: Vec::new(), sending: 0 }),
            wake: Notify::new(),
            closing: watch::Sender::new(false),
            metrics,
        }))
    }

    pub fn send(&self, line: &str) {
        self.send_all(std::slice::from_ref(&line));
    }

    /// Sends lines that belong together: no other line comes between them.
    pub fn send_all<S: AsRef<str>>(&self, lines: &[S]) {
        let mut queue = lock(&self.0.queue);
        for line in lines {
            if *self.0.closing.borrow() {
                return;
            }
            if queue.waiting.len() + queue.sending > OVERFLOW {
                self.0.metrics.chat_overflows.one();
                self.0.closing.send_replace(true);
                self.0.wake.notify_one();
                return;
            }
            let start = queue.waiting.len();
            queue.waiting.extend_from_slice(line.as_ref().as_bytes());
            queue.waiting.extend_from_slice(b"\r\n");
            let Queue { cipher, waiting, .. } = &mut *queue;
            cipher.apply(&mut waiting[start..]);
        }
        self.0.wake.notify_one();
    }

    /// Ends the connection after what was sent so far.
    pub fn close(&self) {
        self.0.closing.send_replace(true);
        self.0.wake.notify_one();
    }

    /// Returns once the connection is to end.
    pub async fn closed(&self) {
        let _ = self.0.closing.subscribe().wait_for(|closing| *closing).await;
    }

    /// Writes the lines until the connection ends; the socket's half back.
    pub async fn run(self, mut writer: OwnedWriteHalf) -> OwnedWriteHalf {
        loop {
            let closing = *self.0.closing.borrow();
            let data = {
                let mut queue = lock(&self.0.queue);
                queue.sending = queue.waiting.len();
                std::mem::take(&mut queue.waiting)
            };
            if !data.is_empty() {
                let written = if closing {
                    matches!(tokio::time::timeout(Duration::from_secs(2), writer.write_all(&data)).await, Ok(Ok(())))
                } else {
                    tokio::select! {
                        written = writer.write_all(&data) => written.is_ok(),
                        // a client that does not read holds nothing up
                        () = async { self.closed().await; tokio::time::sleep(Duration::from_secs(2)).await } => false,
                    }
                };
                lock(&self.0.queue).sending = 0;
                if !written {
                    self.0.closing.send_replace(true);
                    return writer;
                }
            } else if closing {
                return writer;
            } else {
                self.0.wake.notified().await;
            }
        }
    }
}

struct Player {
    title: Arc<Title>,
    nick: String,
    /// 0 for a guest.
    account: i64,
    version: Option<Version>,
    out: Outbox,
    /// In the order of joining.
    rooms: Vec<String>,
    visible: bool,
    mission: bool,
    voice: bool,
    crc: u32,
    /// The friends list it was sent last, as a hash.
    list: u64,
}

impl Player {
    /// Whether the title takes the game's version no more. Nobody else can come into its room then.
    fn refused(&self) -> bool {
        self.version.is_some_and(|version| version < self.title.gate.needed(clock::unix()))
    }

    /// The staging room of its game. A party is none.
    fn staging(&self) -> Option<&str> {
        let lobby = self.title.lobby();
        self.rooms.iter().find(|room| **room != lobby && !self.title.is_party(room)).map(String::as_str)
    }

    fn party(&self) -> Option<&str> {
        self.rooms.iter().find(|room| self.title.is_party(room)).map(String::as_str)
    }

    /// 0 the menus, 1 the title's lobby, 2 a staging room, 3 a mission, 4 a party and no game.
    fn activity(&self) -> u8 {
        match self.staging() {
            Some(_) if self.mission => 3,
            Some(_) => 2,
            None if self.party().is_some() => 4,
            None => u8::from(!self.rooms.is_empty()),
        }
    }
}

/// A connection that shows an account's presence in a title, and its play time.
struct Shown {
    title: String,
    connection: ConnectionId,
    /// Play time counts from here on.
    counted: Instant,
    /// Seconds counted for this connection so far.
    seconds: u64,
    began: Instant,
}

impl Shown {
    /// The whole seconds since the last call, `most` for the connection in all.
    fn take(&mut self, most: u64) -> u64 {
        let passed = self.counted.elapsed().as_secs();
        self.counted += Duration::from_secs(passed);
        let new = passed.min(most.saturating_sub(self.seconds));
        self.seconds += new;
        new
    }
}

/// What a player does in a game.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Doing {
    Menus,
    Lobby,
    Match,
}

/// What a game says about its player from time to time (the account channel's PLAYING).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Playing {
    pub doing: Doing,
    /// Words of the game, for example `race`; the title knows their names.
    pub mode: String,
    pub place: String,
}

/// Seconds until a game that says nothing more is gone.
pub const REPORT_LASTS: Duration = Duration::from_secs(150);

/// The last thing a game said about its player.
struct Report {
    title: String,
    playing: Playing,
    seen: Instant,
    began: Instant,
    /// Play time counts from here on, while no connection of the title counts it.
    counted: Instant,
    /// Seconds counted so far.
    seconds: u64,
    /// The player appeared offline when its connection ended, and does so until it says otherwise.
    hidden: bool,
}

impl Report {
    fn lasts(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.seen) <= REPORT_LASTS
    }

    /// The whole seconds since the last call, `most` for the report in all. After a silence nobody knows whether
    /// the player was there: that time does not count.
    fn take(&mut self, now: Instant, most: u64) -> u64 {
        if !self.lasts(now) {
            self.counted = now;
            return 0;
        }
        let passed = now.saturating_duration_since(self.counted).as_secs();
        self.counted += Duration::from_secs(passed);
        let new = passed.min(most.saturating_sub(self.seconds));
        self.seconds += new;
        new
    }
}

/// What an account plays now in one title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Now {
    pub title: String,
    pub playing: Playing,
    /// The level's checksum, from games that name it so; 0 for none.
    pub crc: u32,
    pub seconds: u64,
    /// The host of the open staging room it is in.
    pub host: String,
}

/// Play time to add to the accounts' titles, until it is written down.
pub type PlayTimes = BTreeMap<(i64, String), PlayTime>;

/// Between two moments (Unix time), and how much of it was play time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayTime {
    pub first: i64,
    pub last: i64,
    pub seconds: u64,
}

impl PlayTime {
    pub fn now(seconds: u64) -> Self {
        let now = clock::unix();
        Self { first: now, last: now, seconds }
    }
}

/// Adds a piece of play time.
pub fn add_play_time(to: &mut PlayTimes, account: i64, title: String, time: PlayTime) {
    let whole = to.entry((account, title)).or_insert(PlayTime { seconds: 0, ..time });
    whole.first = whole.first.min(time.first);
    whole.last = whole.last.max(time.last);
    whole.seconds += time.seconds;
}

struct Member {
    connection: ConnectionId,
    nick: String,
    flags: Option<String>,
}

/// Members in the order of joining; the first one is the host.
struct Room {
    /// Tells this room from another one that had, or gets, the same name.
    number: [u8; 16],
    members: BTreeMap<u64, Member>,
    by_nick: HashMap<String, u64>,
    next: u64,
    password: Option<String>,
    /// In a party: the accounts that may come back, because they were in it and nobody removed them.
    known: HashSet<i64>,
}

impl Default for Room {
    fn default() -> Self {
        Self {
            number: random::bytes(),
            members: BTreeMap::new(),
            by_nick: HashMap::new(),
            next: 0,
            password: None,
            known: HashSet::new(),
        }
    }
}

impl Room {
    fn host(&self) -> Option<&Member> {
        self.members.values().next()
    }

    fn member(&mut self, nick: &str) -> Option<&mut Member> {
        let at = self.by_nick.get(nick)?;
        self.members.get_mut(at)
    }

    fn add(&mut self, connection: ConnectionId, nick: &str) {
        if !self.by_nick.contains_key(nick) {
            self.by_nick.insert(nick.into(), self.next);
            self.members.insert(self.next, Member { connection, nick: nick.into(), flags: None });
            self.next += 1;
        }
    }

    fn remove(&mut self, nick: &str) {
        if let Some(at) = self.by_nick.remove(nick) {
            self.members.remove(&at);
        }
    }
}

#[derive(Default)]
struct State {
    next: ConnectionId,
    players: HashMap<ConnectionId, Player>,
    /// The account of each signed-in connection.
    accounts: HashMap<ConnectionId, i64>,
    rooms: HashMap<String, Room>,
    /// Title and lower-case name.
    names: HashSet<(String, String)>,
    /// The connections of an account that show its presence, one per title.
    present: HashMap<i64, Vec<Shown>>,
    /// What games said about their players, one per title.
    reports: HashMap<i64, Vec<Report>>,
    /// Play time that is not in the database yet. Players come and go without a write each: after a restart all
    /// come at once, and a write takes the disk some milliseconds.
    played: PlayTimes,
    /// How many more friends lists the accounts that are shown may be sent because a friend did something, and the
    /// ones that wait for that.
    lists: HashMap<i64, Bucket>,
    lists_waiting: BTreeSet<i64>,
    /// Every signed-in connection of an account.
    signed_in: HashMap<i64, Vec<SignedIn>>,
}

#[derive(Clone)]
struct SignedIn {
    connection: ConnectionId,
    /// The device whose key it signed in with.
    device: Option<DeviceId>,
    out: Outbox,
}

impl State {
    fn report(&mut self, account: i64, title: &str) -> Option<&mut Report> {
        self.reports.get_mut(&account)?.iter_mut().find(|report| report.title == title)
    }

    /// Whether other players may know that the account is here: no, when it appears offline in some game.
    fn shows(&self, account: i64) -> bool {
        let mut players = self.present.get(&account).into_iter().flatten();
        let mut reports = self.reports.get(&account).into_iter().flatten();
        players.all(|shown| self.players.get(&shown.connection).is_none_or(|player| player.visible))
            && !reports.any(|report| report.hidden)
    }

    fn to_room(&self, room: &Room, line: &str, except: Option<ConnectionId>) {
        for member in room.members.values().filter(|member| Some(member.connection) != except) {
            if let Some(player) = self.players.get(&member.connection) {
                player.out.send(line);
            }
        }
    }

    fn presence(&self, account: i64, title: &str) -> Option<&Player> {
        let shown = self.present.get(&account)?.iter().find(|shown| shown.title == title)?;
        self.players.get(&shown.connection)
    }
}

/// An account's place in a room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Place {
    /// The room's number, another one for each room that was ever opened.
    pub number: [u8; 16],
    pub host: bool,
}

/// Why a player did not get into a room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinRefusal {
    Full,
    WrongPassword,
    /// An invite's token for a room that is gone.
    InviteExpired,
    /// A party that did not invite the player.
    Uninvited,
}

/// What a player tells its friends about itself.
#[derive(Clone, Copy, Debug)]
pub struct Told {
    pub mission: bool,
    pub crc: u32,
    pub voice: bool,
    pub visible: bool,
}

/// A friend as another player's list shows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub online: bool,
    pub voice: bool,
    pub activity: u8,
    pub crc: u32,
    /// In a public staging room with a free place.
    pub joinable: bool,
}

/// A connection that shows an account's presence.
pub struct Viewer {
    pub connection: ConnectionId,
    pub title: String,
    /// The title's players have avatars.
    pub avatars: bool,
    /// The title has parties.
    pub parties: bool,
    pub nick: String,
    pub out: Outbox,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    pub online: usize,
    pub rooms: usize,
    pub signed_in: usize,
    pub missions: usize,
}

pub struct Hub {
    state: Mutex<State>,
    /// Seconds of play time a connection counts at most: a game that nobody turned off is not played.
    most_played: u64,
    /// Friends lists a second that a player is sent because of what friends do.
    lists_each: u64,
}

impl Hub {
    pub fn new(limits: &Limits) -> Self {
        Self { state: Mutex::default(), most_played: limits.played_seconds, lists_each: limits.friend_lists.max(1) }
    }

    /// A few at once are normal: a friend comes, joins a room and is ready.
    fn lists(&self) -> Bucket {
        Bucket::new(self.lists_each, self.lists_each * 5)
    }

    pub fn connect(&self) -> ConnectionId {
        let mut state = lock(&self.state);
        state.next += 1;
        state.next
    }

    /// Notes a signed-in connection, so [`Hub::close_account`] reaches it.
    pub fn sign_in(&self, id: ConnectionId, account: i64, device: Option<DeviceId>, out: Outbox) {
        let mut state = lock(&self.state);
        state.accounts.insert(id, account);
        state.signed_in.entry(account).or_default().push(SignedIn { connection: id, device, out });
    }

    /// Ends the other connections of this one's device in a title: a device that slept or changed its network comes
    /// back before the server notices that the old connection is dead. Whether there were any.
    pub fn replace(&self, id: ConnectionId, title: &str) -> bool {
        let state = lock(&self.state);
        let Some(open) = state.accounts.get(&id).and_then(|account| state.signed_in.get(account)) else { return false };
        let Some(device) = open.iter().find(|open| open.connection == id).and_then(|open| open.device) else {
            return false;
        };
        let same = |open: &&SignedIn| {
            open.connection != id
                && open.device == Some(device)
                && state.players.get(&open.connection).is_some_and(|player| player.title.name == title)
        };
        let mut found = false;
        for old in open.iter().filter(same) {
            old.out.send(":s 434 * :Signed in again on this device");
            old.out.close();
            found = true;
        }
        found
    }

    /// Gives a connection its name; false when another player of the title has it.
    pub fn enter(
        &self,
        id: ConnectionId,
        title: &Arc<Title>,
        nick: &str,
        account: i64,
        version: Option<Version>,
        out: Outbox,
    ) -> bool {
        let mut state = lock(&self.state);
        if !state.names.insert((title.name.clone(), nick.to_lowercase())) {
            return false;
        }
        let player = Player {
            title: Arc::clone(title),
            nick: nick.into(),
            account,
            version,
            out,
            rooms: Vec::new(),
            visible: true,
            mission: false,
            voice: false,
            crc: 0,
            list: 0,
        };
        state.players.insert(id, player);
        if account != 0 {
            let mut seconds = 0;
            // A second sign-in of the same account replaces the first one's presence.
            let shown = state.present.entry(account).or_default();
            match shown.iter_mut().find(|shown| shown.title == title.name) {
                Some(shown) => shown.connection = id,
                None => {
                    let now = Instant::now();
                    shown.push(Shown {
                        title: title.name.clone(),
                        connection: id,
                        counted: now,
                        seconds: 0,
                        began: now,
                    });
                    // From here on the connection counts.
                    seconds = state.report(account, &title.name).map_or(0, |report| report.take(now, self.most_played));
                }
            }
            add_play_time(&mut state.played, account, title.name.clone(), PlayTime::now(seconds));
            state.lists.remove(&account); // the new connection has no list yet
        }
        true
    }

    /// The account a connection signed in with, 0 for none.
    pub fn account_of(&self, id: ConnectionId) -> i64 {
        lock(&self.state).accounts.get(&id).copied().unwrap_or(0)
    }

    /// Ends a player's presence and frees the name. The player has left its rooms before. The account whose
    /// presence this connection showed.
    pub fn leave(&self, id: ConnectionId) -> Option<i64> {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let mut hidden = false;
        if let Some(player) = state.players.remove(&id) {
            state.names.remove(&(player.title.name.clone(), player.nick.to_lowercase()));
            hidden = !player.visible;
        }
        let account = state.accounts.remove(&id)?;
        if let Some(connections) = state.signed_in.get_mut(&account) {
            connections.retain(|open| open.connection != id);
            if connections.is_empty() {
                state.signed_in.remove(&account);
            }
        }
        let shown = state.present.get_mut(&account)?;
        let mut ended = shown.swap_remove(shown.iter().position(|shown| shown.connection == id)?);
        if shown.is_empty() {
            state.present.remove(&account);
            state.lists.remove(&account);
            state.lists_waiting.remove(&account);
        }
        let seconds = ended.take(self.most_played);
        if let Some(report) = state.report(account, &ended.title) {
            report.counted = Instant::now();
            report.hidden = hidden;
        }
        add_play_time(&mut state.played, account, ended.title, PlayTime::now(seconds));
        Some(account)
    }

    /// The play time since the last call.
    pub fn take_played(&self) -> PlayTimes {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let now = Instant::now();
        state.reports.retain(|_, reports| {
            reports.retain(|report| report.lasts(now));
            !reports.is_empty()
        });
        let mut played = std::mem::take(&mut state.played);
        for (&account, shown) in &mut state.present {
            for shown in shown {
                let seconds = shown.take(self.most_played);
                if seconds > 0 {
                    add_play_time(&mut played, account, shown.title.clone(), PlayTime::now(seconds));
                }
            }
        }
        played
    }

    /// Takes back play time that could not be written down.
    pub fn keep_played(&self, played: PlayTimes) {
        let mut state = lock(&self.state);
        for ((account, title), time) in played {
            add_play_time(&mut state.played, account, title, time);
        }
    }

    /// A game says what its player does; `None`: it ends. Between two reports the player played: only the server
    /// measures that time, and it counts it once however many machines report.
    pub fn play(&self, account: i64, title: &str, playing: Option<Playing>) {
        self.play_at(account, title, playing, Instant::now());
    }

    fn play_at(&self, account: i64, title: &str, playing: Option<Playing>, now: Instant) {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let connected = state.presence(account, title).is_some();
        let mut seconds = 0;
        if let Some(report) = state.report(account, title) {
            if connected {
                report.counted = now;
            } else {
                seconds = report.take(now, self.most_played);
            }
        }
        let reports = state.reports.entry(account).or_default();
        let known = reports.iter().position(|report| report.title == title);
        let begins = playing.is_some() && known.is_none();
        match (playing, known) {
            (Some(playing), Some(at)) if reports[at].lasts(now) => {
                (reports[at].playing, reports[at].seen) = (playing, now);
            }
            (Some(playing), known) => {
                let old = known.map(|at| reports.swap_remove(at));
                let (title, hidden) = (title.to_owned(), old.is_some_and(|old| old.hidden));
                reports.push(Report { title, playing, seen: now, began: now, counted: now, seconds: 0, hidden });
            }
            (None, known) => {
                known.map(|at| reports.swap_remove(at));
            }
        }
        if reports.is_empty() {
            state.reports.remove(&account);
        }
        if seconds > 0 || begins {
            add_play_time(&mut state.played, account, title.into(), PlayTime::now(seconds));
        }
    }

    /// What an account plays now, the game that began last first. `also_hidden`: also when it appears offline.
    pub fn now(&self, account: i64, also_hidden: bool) -> Vec<Now> {
        self.now_at(account, also_hidden, Instant::now())
    }

    fn now_at(&self, account: i64, also_hidden: bool, now: Instant) -> Vec<Now> {
        let state = lock(&self.state);
        if !also_hidden && !state.shows(account) {
            return Vec::new();
        }
        let since = |began: Instant| now.saturating_duration_since(began).as_secs();
        let reports = state.reports.get(&account).into_iter().flatten().filter(|report| report.lasts(now));
        let mut all: Vec<Now> = reports
            .map(|report| Now {
                title: report.title.clone(),
                playing: report.playing.clone(),
                crc: 0,
                seconds: since(report.began),
                host: String::new(),
            })
            .collect();
        for shown in state.present.get(&account).into_iter().flatten() {
            let Some(player) = state.players.get(&shown.connection) else { continue };
            let room = player.staging().and_then(|room| state.rooms.get(room)).filter(|room| room.password.is_none());
            let host = room.and_then(Room::host).map_or_else(String::new, |host| host.nick.clone());
            if let Some(known) = all.iter_mut().find(|known| known.title == shown.title) {
                known.seconds = known.seconds.max(since(shown.began));
                known.host = host;
                continue;
            }
            let doing = match player.activity() {
                3 => Doing::Match,
                2 => Doing::Lobby,
                _ => Doing::Menus,
            };
            all.push(Now {
                title: shown.title.clone(),
                playing: Playing { doing, mode: String::new(), place: String::new() },
                crc: if doing == Doing::Match { player.crc } else { 0 },
                seconds: since(shown.began),
                host,
            });
        }
        all.sort_by(|one, two| (one.seconds, &one.title).cmp(&(two.seconds, &two.title)));
        all
    }

    /// The players of a title who do not appear offline: the accounts, and how many guests there are.
    pub fn players(&self, title: &str) -> (BTreeSet<i64>, usize) {
        let (state, now) = (lock(&self.state), Instant::now());
        let here = state.players.values().filter(|player| player.title.name == title && player.visible);
        let guests = here.clone().filter(|player| player.account == 0).count();
        let connected = here.map(|player| player.account).filter(|&account| account != 0);
        let reported = state
            .reports
            .iter()
            .filter(|(_, reports)| reports.iter().any(|report| report.title == title && report.lasts(now)));
        let accounts = connected.chain(reported.map(|(&account, _)| account)).filter(|&account| state.shows(account));
        (accounts.collect(), guests)
    }

    /// The staging rooms of a title whose players say that they are in a mission.
    pub fn matches(&self, title: &str) -> usize {
        let state = lock(&self.state);
        let playing = state.players.values().filter(|player| player.title.name == title && player.mission);
        playing.filter_map(Player::staging).collect::<HashSet<_>>().len()
    }

    /// The names of a title's players who have a staging room of their own, in small letters: a host's report can
    /// claim any name.
    pub fn hosts(&self, title: &str) -> HashSet<String> {
        let state = lock(&self.state);
        let host = |(name, room): (&String, &Room)| {
            let player = state.players.get(&room.host()?.connection)?;
            let game = *name != player.title.lobby() && !player.title.is_party(name);
            (player.title.name == title && game).then(|| player.nick.to_lowercase())
        };
        state.rooms.iter().filter_map(host).collect()
    }

    /// The name an account is connected with in a title. After a change of the name it is the former one until the
    /// next sign-in.
    pub fn name_in(&self, title: &str, account: i64) -> Option<String> {
        let state = lock(&self.state);
        state.presence(account, title).filter(|player| player.visible).map(|player| player.nick.clone())
    }

    /// The hosts of a title's staging rooms whose games are too old by now, as their reports name them.
    pub fn refused_hosts(&self, title: &Title) -> HashSet<Vec<u8>> {
        let needed = title.gate.needed(clock::unix());
        if needed == Version::default() {
            return HashSet::new();
        }
        let state = lock(&self.state);
        let refused = |player: &&Player| {
            player.title.name == title.name && player.version.is_some_and(|version| version < needed)
        };
        state.players.values().filter(refused).map(|player| player.nick.clone().into_bytes()).collect()
    }

    pub fn has_room(&self, room: &str) -> bool {
        lock(&self.state).rooms.contains_key(room)
    }

    /// Joins a room and tells everyone in it. `invited`: an invite's token let the player in.
    pub fn join(
        &self,
        id: ConnectionId,
        room: &str,
        password: &str,
        invited: bool,
        most_rooms: u64,
    ) -> Result<(), JoinRefusal> {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let Some(player) = state.players.get_mut(&id) else { return Ok(()) };
        let lobby = player.title.lobby();
        let staging = room != lobby;
        if staging
            && !player.rooms.iter().any(|joined| joined == room)
            && player.rooms.iter().filter(|joined| **joined != lobby).count() >= ROOMS_EACH
        {
            return Err(JoinRefusal::Full);
        }
        let party = player.title.is_party(room);
        if party {
            let known = state.rooms.get(room).is_none_or(|entry| entry.known.contains(&player.account));
            if player.account == 0 || !(known || invited) {
                return Err(JoinRefusal::Uninvited);
            }
            if player.party().is_some_and(|other| other != room) {
                return Err(JoinRefusal::Full);
            }
        }
        if !state.rooms.contains_key(room) {
            if invited {
                return Err(JoinRefusal::InviteExpired);
            }
            if state.rooms.len() as u64 >= most_rooms {
                return Err(JoinRefusal::Full);
            }
            let password = (staging && !party && !password.is_empty()).then(|| password.to_owned());
            state.rooms.insert(room.into(), Room { password, ..Room::default() });
        }
        let entry = state.rooms.get_mut(room).expect("the room was just made");
        if !invited && entry.password.as_deref().is_some_and(|wanted| !same(wanted, password)) {
            return Err(JoinRefusal::WrongPassword);
        }
        if staging && entry.members.len() >= player.title.places(room) {
            return Err(JoinRefusal::Full);
        }
        if party {
            entry.known.insert(player.account);
        }
        entry.add(id, &player.nick);
        if !player.rooms.iter().any(|joined| joined == room) {
            player.rooms.push(room.into());
        }
        let nick = player.nick.clone();
        let (player, entry) = (&state.players[&id], &state.rooms[room]);
        state.to_room(entry, &format!(":{nick}!u@local JOIN :{room}"), None);
        // The lobby can hold everyone online: name at most a page of members.
        let skipped = if staging { 0 } else { entry.members.len().saturating_sub(LOBBY_NAMES) };
        let names: Vec<&str> = entry.members.values().skip(skipped).map(|member| member.nick.as_str()).collect();
        let mut lines = vec![format!(":s 353 {nick} = {room} :@{}", names.join(" "))];
        for member in entry.members.values() {
            if let Some(flags) = &member.flags {
                lines.push(format!(":s 702 {nick} {room} {} BCAST :\\b_flags\\{flags}", member.nick));
            }
        }
        lines.push(format!(":s 366 {nick} {room} :End"));
        player.out.send_all(&lines);
        Ok(())
    }

    /// Leaves a room; false when the player was not in it.
    pub fn part(&self, id: ConnectionId, room: &str) -> bool {
        Self::remove(&mut lock(&self.state), id, room, None)
    }

    fn remove(state: &mut State, id: ConnectionId, room: &str, kicked_by: Option<&str>) -> bool {
        let Some(player) = state.players.get_mut(&id) else { return false };
        let Some(at) = player.rooms.iter().position(|joined| joined == room) else { return false };
        player.rooms.remove(at);
        let nick = player.nick.clone();
        let line = match kicked_by {
            Some(host) => format!(":{host}!u@local KICK {room} {nick} :Removed"),
            None => format!(":{nick}!u@local PART {room}"),
        };
        if let Some(entry) = state.rooms.get(room) {
            state.to_room(entry, &line, None);
        }
        if let Some(entry) = state.rooms.get_mut(room) {
            entry.remove(&nick);
            if entry.members.is_empty() {
                state.rooms.remove(room);
            }
        }
        true
    }

    /// The rooms a player is in.
    pub fn rooms_of(&self, id: ConnectionId) -> Vec<String> {
        lock(&self.state).players.get(&id).map(|player| player.rooms.clone()).unwrap_or_default()
    }

    /// The host removes a player from its staging room; the removed player's account (0 for a guest).
    pub fn kick(&self, id: ConnectionId, room: &str, nick: &str) -> Option<i64> {
        let mut state = lock(&self.state);
        let host = state.players.get(&id)?;
        if room == host.title.lobby() || nick == host.nick {
            return None;
        }
        let by = host.nick.clone();
        let entry = state.rooms.get(room)?;
        if entry.host()?.connection != id {
            return None;
        }
        let target = entry.members.get(entry.by_nick.get(nick)?)?.connection;
        let account = state.players.get(&target)?.account;
        state.rooms.get_mut(room)?.known.remove(&account);
        Self::remove(&mut state, target, room, Some(&by)).then_some(account)
    }

    /// The host sets or removes its staging room's password.
    pub fn set_password(&self, id: ConnectionId, room: &str, password: Option<&str>) {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let Some(player) = state.players.get(&id) else { return };
        if room == player.title.lobby() || player.title.is_party(room) {
            return;
        }
        if let Some(entry) = state.rooms.get_mut(room)
            && entry.host().is_some_and(|host| host.connection == id)
        {
            entry.password = password.map(Into::into);
        }
    }

    /// A player's flags in a staging room (`s` staging, `r` ready, `v` in VR); the host's always end in `h`.
    pub fn set_flags(&self, id: ConnectionId, room: &str, member: &str, flags: &str) {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let Some(player) = state.players.get(&id) else { return };
        if member != player.nick || room == player.title.lobby() {
            return;
        }
        let Some(entry) = state.rooms.get_mut(room) else { return };
        let host = entry.host().is_some_and(|host| host.connection == id);
        let Some(member) = entry.member(&player.nick).filter(|member| member.connection == id) else { return };
        let flags = format!("{}{}", flags.trim_end_matches('h'), if host { "h" } else { "" });
        member.flags = Some(flags.clone());
        let entry = &state.rooms[room];
        for member in entry.members.values() {
            if let Some(target) = state.players.get(&member.connection) {
                target.out.send(&format!(":s 702 {} {room} {} BCAST :\\b_flags\\{flags}", member.nick, player.nick));
            }
        }
    }

    /// Passes a message to everyone else in the room.
    pub fn message(&self, id: ConnectionId, room: &str, text: &str) {
        let state = lock(&self.state);
        let Some(player) = state.players.get(&id).filter(|player| player.rooms.iter().any(|joined| joined == room))
        else {
            return;
        };
        if let Some(entry) = state.rooms.get(room) {
            state.to_room(entry, &format!(":{}!u@local PRIVMSG {room} :{text}", player.nick), Some(id));
        }
    }

    pub fn tell(&self, id: ConnectionId, told: Told) {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let Some(player) = state.players.get_mut(&id) else { return };
        (player.mission, player.crc, player.voice, player.visible) = (told.mission, told.crc, told.voice, told.visible);
        let (account, title) = (player.account, Arc::clone(&player.title));
        // From here on the connection says it.
        if let Some(report) = state.report(account, &title.name) {
            report.hidden = false;
        }
    }

    /// Where the account is in one of a title's staging rooms, or `None` when it is not in it.
    pub fn place_in(&self, account: i64, title: &str, room: &str) -> Option<Place> {
        let state = lock(&self.state);
        let entry = state.rooms.get(room)?;
        let here = |member: &&Member| {
            let player = state.players.get(&member.connection);
            player.is_some_and(|player| {
                player.account == account && player.title.name == title && player.title.lobby() != room
            })
        };
        let mine = entry.members.values().find(here).filter(|_| account != 0)?;
        let host = entry.host().is_some_and(|host| host.connection == mine.connection);
        Some(Place { number: entry.number, host })
    }

    /// The accounts in a room.
    pub fn accounts_in(&self, room: &str) -> Vec<i64> {
        let state = lock(&self.state);
        let Some(entry) = state.rooms.get(room) else { return Vec::new() };
        let accounts = entry.members.values().filter_map(|member| Some(state.players.get(&member.connection)?.account));
        accounts.filter(|&account| account != 0).collect()
    }

    /// The staging room into which a player invites, when it still has a free place: the one it names, or its game's,
    /// or its party.
    pub fn open_staging(&self, id: ConnectionId, named: Option<&str>) -> Option<String> {
        let state = lock(&self.state);
        let player = state.players.get(&id)?;
        let room = match named {
            Some(named) => player.rooms.iter().find(|room| *room == named && **room != player.title.lobby())?,
            None => player.staging().or_else(|| player.party())?,
        };
        (state.rooms.get(room)?.members.len() < player.title.places(room)).then(|| room.to_owned())
    }

    /// The connections that show an account's friends list.
    pub fn viewers(&self, account: i64) -> Vec<Viewer> {
        let state = lock(&self.state);
        let shown = state.present.get(&account).into_iter().flatten();
        let players = shown.filter_map(|shown| Some((shown.connection, state.players.get(&shown.connection)?)));
        players
            .map(|(connection, player)| Viewer {
                connection,
                title: player.title.name.clone(),
                avatars: player.title.module.about().avatars,
                parties: player.title.module.parties(),
                nick: player.nick.clone(),
                out: player.out.clone(),
            })
            .collect()
    }

    /// Notes the friends list a connection is about to be sent; false when it has just this one already.
    pub fn new_list(&self, id: ConnectionId, lines: &[String]) -> bool {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        lines.hash(&mut hasher);
        let list = hasher.finish();
        let mut state = lock(&self.state);
        state.players.get_mut(&id).is_some_and(|player| std::mem::replace(&mut player.list, list) != list)
    }

    /// Whether an account's list may be made now, because of what a friend did. When it was just made it waits for
    /// [`Hub::lists_due`]: friends who come and go without a pause would otherwise keep the server busy.
    pub fn list_due(&self, account: i64) -> bool {
        let mut state = lock(&self.state);
        if !state.present.contains_key(&account) {
            return false;
        }
        let due = state.lists.entry(account).or_insert_with(|| self.lists()).take(1.0);
        if !due {
            state.lists_waiting.insert(account);
        }
        due
    }

    /// The accounts whose list waited long enough.
    pub fn lists_due(&self) -> Vec<i64> {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        let lists = &mut state.lists;
        let mut may = |account: &i64| lists.entry(*account).or_insert_with(|| self.lists()).take(1.0);
        let accounts: Vec<i64> = state.lists_waiting.iter().copied().filter(|account| may(account)).collect();
        for account in &accounts {
            state.lists_waiting.remove(account);
        }
        accounts
    }

    /// How a viewer in `title` sees a friend. A friend in another title of the same accounts is online, no more.
    pub fn see(&self, title: &str, friend: i64) -> Seen {
        let state = lock(&self.state);
        let Some(player) = state.presence(friend, title) else {
            let elsewhere = state.present.get(&friend).into_iter().flatten();
            let mut players = elsewhere.filter_map(|shown| state.players.get(&shown.connection));
            return Seen { online: players.any(|player| player.visible), ..Seen::default() };
        };
        if !player.visible {
            return Seen::default();
        }
        let activity = player.activity();
        let room = player.staging().and_then(|room| state.rooms.get(room));
        let open = room.is_some_and(|room| room.password.is_none() && room.members.len() < player.title.players);
        Seen {
            online: true,
            voice: player.voice,
            activity,
            crc: player.crc,
            joinable: activity == 2 && open && !player.refused(),
        }
    }

    /// Whether an invite of `friend` into `room` can still be used in `title`.
    pub fn invite_open(&self, title: &str, friend: i64, room: &str) -> bool {
        let state = lock(&self.state);
        state.presence(friend, title).is_some_and(|player| {
            player.rooms.iter().any(|joined| joined == room)
                && state.rooms.get(room).is_some_and(|entry| entry.members.len() < player.title.places(room))
        })
    }

    /// Ends every game connection of an account; how many there were.
    pub fn close_account(&self, account: i64) -> usize {
        let mut state = lock(&self.state);
        state.reports.remove(&account);
        let connections = state.signed_in.get(&account).cloned().unwrap_or_default();
        drop(state);
        for open in &connections {
            open.out.close();
        }
        connections.len()
    }

    /// Ends every game connection that rests on a device's key.
    pub fn close_device(&self, device: &DeviceId) {
        let state = lock(&self.state);
        for open in state.signed_in.values().flatten().filter(|open| open.device.as_ref() == Some(device)) {
            open.out.close();
        }
    }

    pub fn connections_of(&self, account: i64) -> usize {
        lock(&self.state).signed_in.get(&account).map_or(0, Vec::len)
    }

    pub fn counts(&self) -> Counts {
        let state = lock(&self.state);
        let shown = state.present.values().flatten().filter_map(|shown| state.players.get(&shown.connection));
        Counts {
            online: state.names.len(),
            rooms: state.rooms.len(),
            signed_in: state.signed_in.len(),
            missions: shown.filter(|player| player.mission).count(),
        }
    }
}

fn same(wanted: &str, given: &str) -> bool {
    use subtle::ConstantTimeEq;
    wanted.as_bytes().ct_eq(given.as_bytes()).into()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
pub mod tests {
    use super::*;
    use crate::core::ini::Ini;
    use crate::titles::Titles;

    /// A hub that counts 100 seconds of play time at most.
    pub fn hub() -> Hub {
        Hub::new(&Limits { played_seconds: 100, ..Limits::default() })
    }

    /// A player who is signed in to `title` as `account`.
    pub fn player(hub: &Hub, title: &str, nick: &str, account: i64) -> ConnectionId {
        let ini = Ini::parse(&format!("[games]\n{title}=KEY\n")).unwrap();
        let title = Titles::read(&ini).unwrap().get(title.as_bytes()).unwrap().clone();
        let (id, out) = (hub.connect(), Outbox::new(ChatStream::new(b"0123456789abcdef", b"KEY"), Arc::default()));
        hub.sign_in(id, account, None, out.clone());
        assert!(hub.enter(id, &title, nick, account, None, out));
        id
    }

    fn turn_back(hub: &Hub, account: i64, seconds: u64) {
        for shown in lock(&hub.state).present.get_mut(&account).unwrap() {
            shown.counted = shown.counted.checked_sub(Duration::from_secs(seconds)).unwrap();
        }
    }

    #[test]
    fn play_time_is_counted_once_and_not_for_ever() {
        let hub = hub();
        let taken = || -> Vec<(String, u64)> {
            hub.take_played().into_iter().map(|((_, title), time)| (title, time.seconds)).collect()
        };
        let played = |title: &str, seconds| (title.to_owned(), seconds);
        let one = player(&hub, "one", "Alpha", 7);
        assert_eq!(taken(), [played("one", 0)], "a sign-in is noted at once");
        assert_eq!(taken(), []);
        turn_back(&hub, 7, 30);
        assert_eq!(taken(), [played("one", 30)]);
        assert_eq!(taken(), []);
        // Two titles at once are two times.
        let two = player(&hub, "two", "Alpha", 7);
        turn_back(&hub, 7, 40);
        assert_eq!(hub.leave(two), Some(7));
        // A game left on counts up to the limit.
        turn_back(&hub, 7, 40);
        let both = hub.take_played();
        assert_eq!(both.values().map(|time| time.seconds).collect::<Vec<_>>(), [70, 40]);
        hub.keep_played(both);
        assert_eq!(taken(), [played("one", 70), played("two", 40)], "what could not be written comes again");
        turn_back(&hub, 7, 1000);
        assert_eq!(taken(), []);
        assert_eq!(hub.leave(one), Some(7));
        assert_eq!(hub.leave(one), None);
        assert_eq!(taken(), [played("one", 0)]);
        // The next connection has a limit of its own.
        let one = player(&hub, "one", "Alpha", 7);
        turn_back(&hub, 7, 1000);
        assert_eq!(hub.leave(one), Some(7));
        assert_eq!(taken(), [played("one", 100)]);
    }

    fn playing(doing: Doing, place: &str) -> Option<Playing> {
        Some(Playing { doing, mode: "race".into(), place: place.into() })
    }

    #[test]
    fn reports_are_presence_and_play_time() {
        let hub = Hub::new(&Limits { played_seconds: 1000, ..Limits::default() });
        let taken = || -> u64 { hub.take_played().values().map(|time| time.seconds).sum() };
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        hub.play_at(7, "one", playing(Doing::Menus, ""), at(0));
        assert_eq!(hub.take_played().len(), 1, "a start is noted at once");
        // Many reports are no more time than passed, whoever sends them.
        for second in 1..=50 {
            hub.play_at(7, "one", playing(Doing::Match, "a"), at(second));
        }
        hub.play_at(7, "one", playing(Doing::Match, "b"), at(110));
        assert_eq!(taken(), 110);
        let now = hub.now_at(7, false, at(150));
        assert_eq!((now.len(), now[0].seconds, now[0].playing.place.as_str()), (1, 150, "b"));
        assert_eq!((hub.players("one").0.len(), hub.players("two").0.len()), (1, 0));
        // It says nothing more: gone, and the silence is not play time.
        assert!(hub.now_at(7, true, at(261)).is_empty());
        hub.play_at(7, "one", playing(Doing::Lobby, ""), at(400));
        assert_eq!((taken(), hub.now_at(7, false, at(410))[0].seconds), (0, 10));
        hub.play_at(7, "one", None, at(430));
        assert_eq!(taken(), 30);
        assert!(hub.now_at(7, true, at(430)).is_empty());
        hub.play_at(7, "one", None, at(431));
        assert!(hub.take_played().is_empty() && lock(&hub.state).reports.is_empty());
        // A game that nobody turned off counts up to the limit.
        for minute in 0..60 {
            hub.play_at(7, "one", playing(Doing::Menus, ""), at(1000 + 60 * minute));
        }
        assert_eq!(taken(), 1000);
        hub.close_account(7);
        assert!(hub.now_at(7, true, at(1000 + 60 * 59)).is_empty());
    }

    #[test]
    fn a_connection_and_reports_are_one_time() {
        let hub = hub();
        let taken = || -> u64 { hub.take_played().values().map(|time| time.seconds).sum() };
        hub.play(7, "one", playing(Doing::Menus, ""));
        lock(&hub.state).report(7, "one").unwrap().counted -= Duration::from_secs(20);
        let one = player(&hub, "one", "Alpha", 7);
        assert_eq!(taken(), 20);
        turn_back(&hub, 7, 30);
        lock(&hub.state).report(7, "one").unwrap().counted -= Duration::from_secs(30);
        hub.play(7, "one", playing(Doing::Match, "a"));
        assert_eq!(taken(), 30);
        let now = hub.now(7, false);
        assert_eq!((now.len(), now[0].playing.doing), (1, Doing::Match));
        assert_eq!(hub.players("one").0.len(), 1);
        // Who appears offline does so in what the game reports, too.
        hub.tell(one, Told { mission: true, crc: 5, voice: false, visible: false });
        assert!(hub.now(7, false).is_empty() && hub.players("one").0.is_empty());
        assert_eq!(hub.now(7, true).len(), 1);
        hub.leave(one);
        assert!(hub.now(7, false).is_empty() && hub.players("one").0.is_empty(), "still");
        hub.play(7, "one", playing(Doing::Match, "a"));
        assert_eq!(taken(), 0);
    }

    #[test]
    fn what_a_connection_alone_tells() {
        let hub = hub();
        let one = player(&hub, "one", "Alpha", 7);
        player(&hub, "one", "Guest1", 0);
        assert_eq!(hub.now(7, false)[0].playing.doing, Doing::Menus);
        hub.join(one, "#GSP!one!Mabc", "", false, 9).unwrap();
        assert_eq!(hub.now(7, false)[0].playing.doing, Doing::Lobby);
        hub.tell(one, Told { mission: true, crc: 5, voice: false, visible: true });
        let now = &hub.now(7, false)[0];
        assert_eq!((now.playing.doing, now.crc, now.host.as_str(), hub.matches("one")), (Doing::Match, 5, "Alpha", 1));
        let (accounts, guests) = hub.players("one");
        assert_eq!((accounts.len(), guests), (1, 1));
        let guest = player(&hub, "one", "Bravo", 8);
        hub.join(guest, "#GSP!one!Mabc", "", false, 9).unwrap();
        assert!(hub.hosts("one") == ["alpha".to_owned()].into() && hub.hosts("two").is_empty());
        hub.set_password(one, "#GSP!one!Mabc", Some("x"));
        assert_eq!(hub.now(7, false)[0].host, "", "a private room is nobody's business");
    }

    #[test]
    fn lists_that_change_all_the_time_wait_for_each_other() {
        let hub = hub();
        assert!(!hub.list_due(7) && hub.lists_due().is_empty(), "nobody looks at it");
        let one = player(&hub, "one", "Alpha", 7);
        assert!((0..10).all(|_| hub.list_due(7)) && !hub.list_due(7) && !hub.list_due(7));
        assert!(hub.lists_due().is_empty(), "not yet");
        lock(&hub.state).lists.insert(7, Bucket::new(1, 1));
        assert_eq!(hub.lists_due(), [7]);
        assert!(hub.lists_due().is_empty() && !hub.list_due(7), "it was just made");
        hub.leave(one);
        assert!(lock(&hub.state).lists.is_empty() && lock(&hub.state).lists_waiting.is_empty());
    }

    #[test]
    fn a_newer_connection_takes_over_the_presence() {
        let hub = hub();
        let old = player(&hub, "one", "Alpha", 7);
        assert_eq!(hub.name_in("one", 7).as_deref(), Some("Alpha"));
        let _new = player(&hub, "one", "Bravo", 7);
        assert_eq!(hub.leave(old), None);
        assert_eq!(hub.now(7, false).len(), 1);
        assert_eq!(hub.name_in("one", 7).as_deref(), Some("Bravo"));
        assert_eq!(hub.name_in("two", 7), None);
    }
}
