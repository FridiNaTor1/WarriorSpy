// SPDX-License-Identifier: MIT
//! The abuse limits: `[limits]` in the configuration, token buckets and sliding windows.

use crate::Result;
use crate::core::ini::Ini;
use std::collections::HashMap;
use std::hash::Hash;
use std::time::{Duration, Instant};

macro_rules! limits {
    ($($(#[doc = $doc:literal])* $name:ident = $default:literal,)*) => {
        /// Every key of `[limits]`. Rates are per second unless named otherwise.
        #[derive(Clone, Debug)]
        pub struct Limits { $($(#[doc = $doc])* pub $name: u64,)* }

        impl Default for Limits {
            fn default() -> Self { Self { $($name: $default,)* } }
        }

        impl Limits {
            pub fn read(ini: &Ini) -> Result<Self> {
                let section = ini.section_or_empty("limits");
                Ok(Self { $($name: section.number(stringify!($name), $default)?.max(0) as u64,)* })
            }

            /// The keys and their defaults, for the documentation test.
            pub const DEFAULTS: &'static [(&'static str, u64)] = &[$((stringify!($name), $default),)*];
        }
    };
}

limits! {
    /// Simultaneous TCP connections, all services. Below the unit's LimitNOFILE, and what they need at worst below its
    /// MemoryMax.
    clients = 6000,
    /// Simultaneous TCP connections from one address.
    clients_per_ip = 160,
    /// Seconds until a connection ends whose computer does not answer any more.
    dead_seconds = 120,
    /// Peer lines per connection (burst 2x).
    chat_lines = 20,
    /// Failed logins per address per 10 minutes.
    login_failures = 15,
    /// Failed logins per account per 10 minutes.
    account_failures = 20,
    /// Device keys per account; the one unused for the longest time makes room.
    devices = 10,
    /// Days a device key lasts when it is not used.
    device_days = 180,
    /// New accounts per address.
    accounts_per_hour = 30,
    /// New accounts per address.
    accounts_per_day = 60,
    /// Database size cap.
    accounts_total = 100_000,
    /// Concurrent password checks (64 MiB each), no more than there are processor cores.
    password_checks = 4,
    /// Encrypted account channel handshakes per address (burst 5x).
    handshakes_per_ip = 60,
    /// Website requests per address (burst 6x).
    web_requests = 10,
    /// Simultaneous website connections (behind the proxy they all come from one address).
    web_connections = 256,
    /// Staging rooms.
    rooms = 2048,
    /// Game listings.
    hosts = 4096,
    /// Game listings from one address.
    hosts_per_ip = 32,
    /// QR2 / NAT packets from one address.
    udp_packets_per_ip = 200,
    /// NAT negotiations in progress.
    nat_sessions = 4096,
    /// Relay sessions.
    relay_sessions = 4096,
    /// Relay sessions of one address.
    relay_sessions_per_ip = 32,
    /// Bytes per second per player (burst 2 s).
    relay_rate = 131_072,
    /// Datagrams per second per player.
    relay_packets = 400,
    /// Bytes per second for all relay sessions.
    relay_total = 33_554_432,
    /// Seconds without traffic before a session closes.
    relay_idle = 60,
    /// Seconds a session may last.
    relay_lifetime = 43_200,
    /// Friend / invite commands per account (burst 10x).
    friend_ops = 1,
    /// Friends lists per player because of what friends do (burst 5x).
    friend_lists = 2,
    /// What a player does, achievements and friends' activity: requests per account (burst 10x).
    activity_ops = 2,
    /// Play time counted per connection at most, in seconds.
    played_seconds = 43_200,
    /// A game invite's lifetime.
    invite_seconds = 600,
    /// Cross-save: uncompressed profile bundle per account.
    cloud_bytes = 16_777_216,
    /// Cross-save: compressed bytes for all accounts together.
    cloud_total = 8_589_934_592,
    /// Cross-save requests per account per hour.
    cloud_ops = 20,
    /// Cross-save transfers at the same time.
    cloud_transfers = 8,
    /// Leaderboards: results an account hands in per hour.
    board_results = 60,
    /// Leaderboards: requests to read them per account (burst 10x).
    board_reads = 2,
    /// Leaderboards: single results kept per account and title; the totals do not need them.
    board_kept = 200,
    /// Admin panel actions per admin (burst 10x).
    admin_ops = 2,
}

/// Token bucket: `rate` per second with a burst of `burst`.
#[derive(Debug)]
pub struct Bucket {
    rate: f64,
    burst: f64,
    level: f64,
    stamp: Instant,
}

impl Bucket {
    pub fn new(rate: u64, burst: u64) -> Self {
        Self { rate: rate as f64, burst: burst as f64, level: burst as f64, stamp: Instant::now() }
    }

    fn refill(&mut self, now: Instant) {
        let passed = now.saturating_duration_since(self.stamp).as_secs_f64();
        self.level = self.burst.min(self.level + passed * self.rate);
        self.stamp = now;
    }

    pub fn take(&mut self, amount: f64) -> bool {
        self.take_at(amount, Instant::now())
    }

    pub fn take_at(&mut self, amount: f64, now: Instant) -> bool {
        self.refill(now);
        let enough = self.level >= amount;
        if enough {
            self.level -= amount;
        }
        enough
    }

    /// Whether nothing is spent: such a bucket is the same as a new one.
    fn full(&mut self, now: Instant) -> bool {
        self.refill(now);
        self.level >= self.burst
    }
}

/// One bucket per key (an address, an account).
#[derive(Debug)]
pub struct Buckets<K> {
    rate: u64,
    burst: u64,
    map: HashMap<K, Bucket>,
}

/// More keys than this trigger a clean-up.
const MANY: usize = 65_536;

impl<K: Hash + Eq> Buckets<K> {
    pub fn new(rate: u64, burst: u64) -> Self {
        Self { rate, burst, map: HashMap::new() }
    }

    pub fn take(&mut self, key: K, amount: f64) -> bool {
        if self.map.len() > MANY && !self.map.contains_key(&key) {
            self.tidy();
            if self.map.len() > MANY {
                self.map.clear(); // an address flood: everyone starts again with a full bucket
            }
        }
        let (rate, burst) = (self.rate, self.burst);
        self.map.entry(key).or_insert_with(|| Bucket::new(rate, burst)).take(amount)
    }

    /// Forgets the buckets that are full again.
    pub fn tidy(&mut self) {
        let now = Instant::now();
        self.map.retain(|_, bucket| !bucket.full(now));
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }
}

/// Events per key within a sliding period (failed logins, new accounts).
#[derive(Debug)]
pub struct Window<K> {
    period: Duration,
    events: HashMap<K, Vec<Instant>>,
}

impl<K: Hash + Eq> Window<K> {
    pub fn new(seconds: u64) -> Self {
        Self { period: Duration::from_secs(seconds), events: HashMap::new() }
    }

    pub fn count(&mut self, key: &K) -> u64 {
        let Some(times) = self.events.get_mut(key) else { return 0 };
        times.retain(|time| time.elapsed() < self.period);
        let left = times.len() as u64;
        if left == 0 {
            self.events.remove(key);
        }
        left
    }

    pub fn add(&mut self, key: K) {
        if self.events.len() > MANY {
            self.tidy();
        }
        let period = self.period;
        let times = self.events.entry(key).or_default();
        times.retain(|time| time.elapsed() < period);
        times.push(Instant::now());
    }

    pub fn tidy(&mut self) {
        let period = self.period;
        self.events.retain(|_, times| times.last().is_some_and(|time| time.elapsed() < period));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_refills() {
        let start = Instant::now();
        let mut bucket = Bucket { rate: 2.0, burst: 4.0, level: 4.0, stamp: start };
        assert!((0..4).all(|_| bucket.take_at(1.0, start)) && !bucket.take_at(1.0, start));
        let later = start + Duration::from_millis(500);
        assert!(bucket.take_at(1.0, later) && !bucket.take_at(1.0, later));
        let much_later = start + Duration::from_secs(60);
        assert!(bucket.take_at(4.0, much_later) && !bucket.take_at(0.5, much_later));
    }

    #[test]
    fn buckets_are_per_key() {
        let mut buckets = Buckets::new(1, 1);
        assert!(buckets.take("a", 1.0) && !buckets.take("a", 1.0) && buckets.take("b", 1.0));
        buckets.tidy();
        assert_eq!(buckets.len(), 2);
    }

    #[test]
    fn window_counts_and_forgets() {
        let mut window = Window::new(600);
        window.add("a");
        window.add("a");
        assert_eq!((window.count(&"a"), window.count(&"b")), (2, 0));
        window.period = Duration::ZERO;
        assert_eq!(window.count(&"a"), 0);
        assert!(window.events.is_empty());
    }

    #[test]
    fn limits_come_from_the_configuration() {
        let ini = Ini::parse("[limits]\nclients = 7\n").unwrap();
        let limits = Limits::read(&ini).unwrap();
        assert_eq!((limits.clients, limits.clients_per_ip), (7, 160));
        assert!(Limits::read(&Ini::parse("[limits]\nclients=x\n").unwrap()).is_err());
    }
}
