// SPDX-License-Identifier: MIT
//! Puts the parts together: opens the port, keeps the clock's work going, runs until SIGTERM or SIGINT.

use crate::blocks::{Blocks, Subject};
use crate::depot::{ConnectionId, Depot};
use crate::disk::Disk;
use crate::link::{self, Gates};
use crate::metrics::Metrics;
use crate::settings::Settings;
use crate::speed::{Gate, MESSAGE, MESSAGES};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv6Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};
use tokio::net::TcpListener;
use warriorspy::core::ini::Ini;
use warriorspy::core::keyfile::{self, Secret};
use warriorspy::core::limits::Buckets;
use warriorspy::core::net::{self, Connections};
use warriorspy::core::{clock, logging, notify, random};
use warriorspy::{Error, Result};
use warriorspy_proto::content::server_name;
use warriorspy_proto::seal;

const DAY: i64 = 86_400;
/// Seconds until a connection ends whose computer does not answer any more.
const DEAD: u64 = 60;

struct Usage {
    day: i64,
    /// Bytes from and to each account.
    accounts: HashMap<u64, (u64, u64)>,
    changed: bool,
}

pub struct Shared {
    pub settings: Settings,
    pub depot: Depot,
    pub metrics: Metrics,
    pub secret: Secret,
    /// The name of this server in tickets.
    pub name: [u8; 8],
    /// The speed of everybody together.
    pub up: Gate,
    pub down: Gate,
    accounts: Mutex<HashMap<u64, (u64, Arc<Gates>)>>,
    usage: Mutex<Usage>,
    handshakes: Mutex<Buckets<IpAddr>>,
    connections: Connections,
    next: AtomicU64,
    /// Bytes of the descriptions that are on their way in.
    texts: AtomicU64,
}

/// The most of them at the same time, whoever sends them.
const TEXTS: u64 = 128 << 20;

/// Some of these bytes, until dropped.
pub struct Held(Arc<Shared>, u64);

impl Held {
    pub fn new(shared: &Arc<Shared>) -> Self {
        Self(Arc::clone(shared), 0)
    }

    /// Counts some more; false when there are too many.
    pub fn add(&mut self, bytes: usize) -> bool {
        let bytes = bytes as u64;
        self.1 += bytes;
        self.0.texts.fetch_add(bytes, Ordering::Relaxed) + bytes <= TEXTS
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.0.texts.fetch_sub(self.1, Ordering::Relaxed);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What counts as one address: a home has a whole /64 of IPv6.
fn home(ip: IpAddr) -> IpAddr {
    match ip.to_canonical() {
        IpAddr::V6(ip) => Ipv6Addr::from(u128::from(ip) >> 64 << 64).into(),
        ip => ip,
    }
}

impl Shared {
    pub fn new(settings: Settings) -> Result<Self> {
        let now = clock::unix();
        let disk = Disk::open(&settings.data)
            .map_err(|error| Error::Config(format!("Cannot use the folder {}: {error}", settings.data.display())))?;
        let usage = Usage { day: now / DAY, accounts: disk.usage(now / DAY), changed: false };
        let depot = Depot::open(disk, settings.limits.clone(), now)?;
        let secret = keyfile::load(&settings.key)?;
        let limits = &settings.limits;
        Ok(Self {
            name: server_name(&seal::public_key(&secret)),
            secret,
            depot,
            metrics: Metrics::default(),
            up: Gate::new(limits.total_up),
            down: Gate::new(limits.total_down),
            accounts: Mutex::default(),
            usage: Mutex::new(usage),
            handshakes: Mutex::new(Buckets::new(limits.handshakes_per_ip, limits.handshakes_per_ip * 5)),
            connections: Connections::default(),
            next: AtomicU64::new(1),
            texts: AtomicU64::new(0),
            settings,
        })
    }

    pub fn next_connection(&self) -> ConnectionId {
        self.next.fetch_add(1, Ordering::Relaxed)
    }

    pub fn handshake(&self, ip: IpAddr) -> bool {
        lock(&self.handshakes).take(home(ip), 1.0)
    }

    /// Counts a connection of an account, unless it has too many; the account's speeds.
    pub fn enter_account(&self, account: u64) -> Option<Arc<Gates>> {
        let limits = &self.settings.limits;
        let mut accounts = lock(&self.accounts);
        let new = || {
            let (up, down) = (Gate::new(limits.account_up), Gate::new(limits.account_down));
            Arc::new(Gates { up, down, messages: Gate::new(MESSAGES * MESSAGE as u64) })
        };
        let (count, gates) = accounts.entry(account).or_insert_with(|| (0, new()));
        if *count >= limits.connections_per_account {
            return None;
        }
        *count += 1;
        Some(Arc::clone(gates))
    }

    pub fn leave_account(&self, account: u64) {
        let mut accounts = lock(&self.accounts);
        if let Some((count, _)) = accounts.get_mut(&account) {
            *count -= 1;
            if *count == 0 {
                accounts.remove(&account);
            }
        }
    }

    fn today(&self) -> MutexGuard<'_, Usage> {
        let (day, mut usage) = (clock::unix() / DAY, lock(&self.usage));
        if usage.day != day {
            *usage = Usage { day, accounts: HashMap::new(), changed: true };
        }
        usage
    }

    /// Bytes from and to an account since midnight (UTC).
    pub fn used_today(&self, account: u64) -> (u64, u64) {
        self.today().accounts.get(&account).copied().unwrap_or_default()
    }

    pub fn use_today(&self, account: u64, up: u64, down: u64) {
        let mut usage = self.today();
        let entry = usage.accounts.entry(account).or_default();
        *entry = (entry.0 + up, entry.1 + down);
        usage.changed = true;
    }

    fn note_usage(&self) {
        let mut usage = lock(&self.usage);
        if std::mem::take(&mut usage.changed)
            && let Err(error) = self.depot.disk.write_usage(usage.day, &usage.accounts)
        {
            log::warn!("cannot write down the day's usage: {error}");
        }
    }

    fn gauges(&self) -> [(&'static str, u64); 6] {
        let counts = self.depot.counts();
        [
            ("connected", self.connections.total()),
            ("players", lock(&self.accounts).len() as u64),
            ("rooms", counts.rooms as u64),
            ("packs", counts.packs as u64),
            ("pieces", counts.pieces as u64),
            ("disk_bytes", counts.bytes),
        ]
    }
}

async fn listen(shared: Arc<Shared>, listener: TcpListener) {
    loop {
        let (stream, peer) = net::accept(&listener).await;
        let (ip, limits) = (peer.ip().to_canonical(), &shared.settings.limits);
        let Some(slot) = shared.connections.enter(home(ip), limits.connections, limits.connections_per_ip) else {
            shared.metrics.refused.one();
            logging::refused(ip, "connection", "connection limit");
            continue;
        };
        shared.metrics.connections.one();
        if let Err(error) = net::prepare(&stream, DEAD) {
            log::debug!("connection from {ip}: {error}"); // it is gone already
        }
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            if let Err(error) = link::serve(&shared, stream, ip).await {
                log::debug!("connection from {ip}: {error}");
            }
            drop(slot);
        });
    }
}

/// Carries out what `warriorspy-content admin` left in the folder `orders`: a file for each, gone when it is done.
fn carry_out_orders(depot: &Depot) {
    let Ok(orders) = std::fs::read_dir(depot.disk.path("orders")) else { return };
    for order in orders.flatten() {
        let text = std::fs::read_to_string(order.path()).unwrap_or_default();
        match text.trim().rsplit(' ').next().map(Subject::parse) {
            Some(Ok(Subject::Hash(hash))) => {
                let packs = depot.forget_hash(&hash, clock::unix());
                log::info!("removed {}: {packs} packs", random::hex(&hash));
            }
            Some(Ok(Subject::Account(account))) => {
                let packs = depot.forget_account(account, clock::unix());
                log::info!("removed what account {account} offered: {packs} packs");
            }
            _ => log::warn!("an order that is none was thrown away"),
        }
        let _ = std::fs::remove_file(order.path());
    }
}

/// Looks every second whether an administrator changed something.
async fn watch_orders(shared: Arc<Shared>) {
    let path = shared.depot.disk.path("blocked");
    let stamp =
        |path: &Path| std::fs::metadata(path).ok().and_then(|known| Some((known.modified().ok()?, known.len())));
    let mut seen: Option<(SystemTime, u64)> = None; // so that a change just before the start counts, too
    loop {
        let now = stamp(&path);
        let changed = now != seen;
        seen = now;
        let shared = Arc::clone(&shared);
        let path = path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if changed {
                match Blocks::read(&path) {
                    Ok(blocks) => {
                        let (hashes, accounts) = (blocks.hashes.len(), blocks.accounts.len());
                        let gone = shared.depot.block(blocks, clock::unix());
                        log::info!("blocked: {hashes} hashes, {accounts} accounts; {gone} packs removed");
                    }
                    Err(error) => log::warn!("cannot read {}: {error}", path.display()),
                }
            }
            carry_out_orders(&shared.depot);
        })
        .await;
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

/// Cleans up and writes the day's usage down, every minute.
async fn tidy(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        let shared = Arc::clone(&shared);
        let _ = tokio::task::spawn_blocking(move || {
            shared.depot.tidy(clock::unix());
            shared.note_usage();
            lock(&shared.handshakes).tidy();
        })
        .await;
    }
}

async fn report(shared: Arc<Shared>, period: Duration) {
    loop {
        tokio::time::sleep(period).await;
        logging::tidy();
        let numbers = shared.gauges().map(|(name, value)| format!("{value} {}", name.replace('_', " ")));
        let (up, down) = (shared.metrics.bytes_in.get() >> 20, shared.metrics.bytes_out.get() >> 20);
        log::info!("status: {}; {up} MiB in, {down} MiB out since the start", numbers.join(", "));
    }
}

/// How busy the server is, for the updater: it waits a little for transfers, which go on by themselves afterwards.
async fn publish_status(shared: Arc<Shared>, path: PathBuf) {
    let mut before = 0;
    loop {
        let moved = shared.metrics.bytes_in.get() + shared.metrics.bytes_out.get();
        let busy = u64::from(moved > before) * lock(&shared.accounts).len() as u64;
        before = moved;
        let state = serde_json::json!({
            "online": busy, "missions": busy, "time": clock::unix(), "pid": std::process::id(),
        });
        let mut temporary = path.as_os_str().to_owned();
        temporary.push(".tmp");
        let written = std::fs::write(&temporary, state.to_string());
        if let Err(error) = written.and_then(|()| std::fs::rename(&temporary, &path)) {
            log::warn!("status file {}: {error}", path.display());
        }
        tokio::time::sleep(Duration::from_secs(10)).await;
    }
}

async fn serve_metrics(shared: Arc<Shared>, listener: TcpListener) {
    loop {
        let (mut stream, _) = net::accept(&listener).await;
        let reading = net::read_until(&mut stream, b"", b"\r\n\r\n", 8192);
        if !matches!(tokio::time::timeout(Duration::from_secs(5), reading).await, Ok(Ok(_))) {
            continue;
        }
        let body = shared.metrics.render(&shared.gauges());
        let answer = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = net::write_all(&mut stream, answer.as_bytes(), 5).await;
        net::finish(stream).await;
    }
}

/// Tells systemd that the server is alive, as long as the index and the disk answer.
async fn watchdog(shared: Arc<Shared>, period: Duration) {
    loop {
        let look = Arc::clone(&shared);
        let looked = tokio::task::spawn_blocking(move || (look.depot.counts(), look.depot.disk.free().is_ok()));
        if matches!(tokio::time::timeout(period, looked).await, Ok(Ok((_, true)))) {
            notify::send("WATCHDOG=1");
        }
        tokio::time::sleep(period / 2).await;
    }
}

fn raise_file_limit() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let limit = getrlimit(Resource::Nofile);
    let wanted = limit.maximum.unwrap_or(16_384).min(16_384);
    if limit.current.is_some_and(|current| current < wanted) {
        let _ = setrlimit(Resource::Nofile, Rlimit { current: Some(wanted), maximum: limit.maximum });
    }
}

/// Runs the server until it is told to stop.
pub fn run(config: &Path) -> Result<()> {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    let ini = Ini::read(config)?;
    let settings = Settings::read(&ini)?;
    logging::start(&ini.section_or_empty("server"))?;
    raise_file_limit();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(std::thread::available_parallelism().map_or(2, usize::from).clamp(2, 8))
        .max_blocking_threads(32)
        .build()?;
    let result = runtime.block_on(start(settings));
    runtime.shutdown_timeout(Duration::from_secs(3));
    if result.is_ok() {
        log::info!("stopped");
    }
    result
}

async fn start(settings: Settings) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let listener = net::listen(settings.bind, settings.port)?;
    let metrics = settings.metrics.map(|(ip, port)| net::listen(ip, port)).transpose()?;
    let shared = Arc::new(Shared::new(settings)?);
    let (settings, counts) = (&shared.settings, shared.depot.counts());
    log::info!("content key {}", random::hex(&seal::public_key(&shared.secret)));
    log::info!(
        "listening on {} port {}; {} rooms, {} packs, {} pieces, {} MiB on the disk",
        settings.bind,
        settings.port,
        counts.rooms,
        counts.packs,
        counts.pieces,
        counts.bytes >> 20
    );
    tokio::spawn(listen(Arc::clone(&shared), listener));
    tokio::spawn(watch_orders(Arc::clone(&shared)));
    tokio::spawn(tidy(Arc::clone(&shared)));
    tokio::spawn(report(Arc::clone(&shared), Duration::from_secs(settings.status_seconds)));
    if let Some(listener) = metrics {
        tokio::spawn(serve_metrics(Arc::clone(&shared), listener));
    }
    if let Some(path) = settings.status_file.clone() {
        tokio::spawn(publish_status(Arc::clone(&shared), path));
    }
    if let Some(period) = notify::watchdog() {
        tokio::spawn(watchdog(Arc::clone(&shared), period));
    }
    println!("WarriorSpy content ready");
    notify::send("READY=1");
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
    notify::send("STOPPING=1");
    shared.note_usage();
    if let Some(path) = &shared.settings.status_file {
        let _ = std::fs::remove_file(path);
    }
    Ok(())
}
