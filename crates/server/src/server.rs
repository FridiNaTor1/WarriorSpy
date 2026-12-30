// SPDX-License-Identifier: MIT
//! Puts the parts together: reads the configuration, opens the listeners, runs until SIGTERM or SIGINT.

use crate::core::ini::{Ini, Section};
use crate::core::limits::{Buckets, Limits, Window};
use crate::core::metrics::{self, Metrics};
use crate::core::net::{self, Connections, is_local};
use crate::core::places::Places;
use crate::core::signin::SignIn;
use crate::core::store::{Db, DeviceId, Store};
use crate::core::versions::Restart;
use crate::core::{clock, keyfile, logging, notify, random};
use crate::services::account::Names;
use crate::services::directory::{self, Directory};
use crate::services::hub::Hub;
use crate::services::negotiation::Negotiator;
use crate::services::udp::{self, Gate};
use crate::services::{account_channel, chat, content, friends};
use crate::titles::{Title, Titles};
use crate::web::{Settings, Site};
use crate::{Error, Result, lock};
use sha2::{Digest, Sha256};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

/// Overrides the ports for the tests: "master,natneg,account,chat,list".
pub const PORTS_ENV: &str = "FSW_WARRIORSPY_PORTS";
/// The longest an account channel connection may last (a whole cross-save transfer).
const ACCOUNT_CHANNEL: Duration = Duration::from_secs(900);

/// The ports of the game services. Released games know the defaults.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ports {
    /// UDP: host reports.
    pub master: u16,
    /// UDP: NAT negotiation and relay.
    pub natneg: u16,
    pub account: u16,
    pub chat: u16,
    pub list: u16,
}

impl Default for Ports {
    fn default() -> Self {
        Self { master: 27900, natneg: 27901, account: 29901, chat: 6667, list: 28910 }
    }
}

impl Ports {
    /// `[ports]`, then the environment.
    pub fn read(ini: &Ini) -> Result<Self> {
        let section = ini.section_or_empty("ports");
        let mut ports = Self::default();
        for (name, port) in ports.each() {
            let value = section.number(name, i64::from(*port))?;
            *port = u16::try_from(value).map_err(|_| Error::Config(format!("[ports] {name}={value}: not a port")))?;
        }
        ports.apply(&std::env::var(PORTS_ENV).unwrap_or_default());
        Ok(ports)
    }

    fn apply(&mut self, text: &str) {
        for ((_, port), text) in self.each().into_iter().zip(text.split(',')) {
            if let Some(value) = text.trim().parse().ok().filter(|&value| value > 0) {
                *port = value;
            }
        }
    }

    fn each(&mut self) -> [(&'static str, &mut u16); 5] {
        [
            ("master", &mut self.master),
            ("natneg", &mut self.natneg),
            ("account", &mut self.account),
            ("chat", &mut self.chat),
            ("list", &mut self.list),
        ]
    }
}

/// What runs: the release folder's name with its version, and a short hash of the program.
pub struct Release {
    pub name: String,
    pub code: String,
}

impl Release {
    fn read() -> Self {
        let program = std::env::current_exe().and_then(std::fs::canonicalize).unwrap_or_default();
        let code = std::fs::read(&program).map(|bytes| random::hex(&Sha256::digest(bytes)[..6])).unwrap_or_default();
        // <prefix>/releases/<name>/bin/<program>
        let folder = program.parent().and_then(Path::parent);
        let installed = folder.filter(|folder| folder.parent().is_some_and(|parent| parent.ends_with("releases")));
        let mut name =
            installed.and_then(Path::file_name).map_or("source".into(), |name| name.to_string_lossy().into());
        if let Some(version) = installed.and_then(crate::update::release::installed_version) {
            name = format!("{name} ({version})");
        }
        Self { name, code }
    }
}

/// The server's state, shared by every service.
pub struct Shared {
    pub titles: Arc<Titles>,
    pub limits: Arc<Limits>,
    pub metrics: Arc<Metrics>,
    /// `allow = any`: everyone may connect, clear-text passwords are refused and the limits per address apply.
    pub internet: bool,
    pub secret: keyfile::Secret,
    pub db: Db,
    pub signin: SignIn,
    pub hub: Arc<Hub>,
    pub directory: Arc<Directory>,
    pub negotiator: Arc<Negotiator>,
    pub gate: Arc<Gate>,
    pub connections: Connections,
    pub restart: Arc<Restart>,
    pub names: Names,
    pub places: Places,
    /// The content server that tickets are given for.
    pub content: Option<content::Settings>,
    /// Friend commands. Kept over reconnects; players behind one address have limits of their own.
    pub friend_ops: Mutex<Buckets<i64>>,
    /// Requests of [`crate::services::activity`].
    pub activity_ops: Mutex<Buckets<i64>>,
    /// Cross-save requests; with the title when it has a limit of its own.
    pub cloud_window: Mutex<Window<(i64, Option<String>)>>,
    pub cloud_places: Arc<Semaphore>,
    /// Results handed in for the leaderboards, and requests to read them.
    pub board_window: Mutex<Window<(i64, Option<String>)>>,
    pub board_reads: Mutex<Buckets<i64>>,
    /// The accounts and addresses of the running transfers.
    pub cloud_active: Mutex<Vec<(i64, Ipv4Addr)>>,
    /// Lifetime and idle time of website sessions, in seconds.
    web_sessions: (i64, i64),
    pub started: i64,
    pub release: Release,
}

/// The numbers of the status line, the status file and the admin panel.
#[derive(Clone, Copy, Debug)]
pub struct Status {
    pub connections: u64,
    pub online: usize,
    pub rooms: usize,
    pub listings: usize,
    /// Listings with a measured round trip to the host.
    pub measured: usize,
    pub nat: usize,
    pub relays: usize,
    pub accounts: i64,
    pub sessions: i64,
    pub signed_in: usize,
    pub missions: usize,
}

impl Shared {
    pub async fn status(&self) -> Result<Status> {
        let (accounts, sessions) = self.db.call(|store| Ok((store.count()?, store.session_count()?))).await?;
        let (hub, (nat, relays)) = (self.hub.counts(), self.negotiator.counts());
        let (listings, measured) = self.directory.listings();
        Ok(Status {
            connections: self.connections.total(),
            online: hub.online,
            rooms: hub.rooms,
            listings,
            measured,
            nat,
            relays,
            accounts,
            sessions,
            signed_in: hub.signed_in,
            missions: hub.missions,
        })
    }

    /// Writes down how long everyone has played since the last time.
    async fn note_played(&self) {
        let played = self.hub.take_played();
        if played.is_empty() {
            return;
        }
        let hub = Arc::clone(&self.hub);
        let job = move |store: &mut Store| {
            let done = store.add_played(&played);
            if done.is_err() {
                hub.keep_played(played);
            }
            done
        };
        let _ = self.db.call(job).await;
    }

    /// Signs an account out everywhere: device keys, website sessions, unused tickets and game connections; how many
    /// of the last.
    pub async fn sign_out(&self, account: i64) -> Result<usize> {
        // The database first: a sign-in that is under way looks there again before it is done.
        let end = move |store: &mut Store| {
            store.end_devices(account)?;
            store.close_sessions(account)
        };
        self.db.call(end).await?;
        self.signin.drop_tickets(account);
        Ok(self.hub.close_account(account))
    }

    /// Ends a device's key and what is signed in with it.
    pub async fn end_device(&self, device: DeviceId) -> Result<()> {
        self.db.call(move |store| store.end_device(&device)).await?;
        self.signin.drop_device(&device);
        self.hub.close_device(&device);
        Ok(())
    }
}

/// A TCP service of the games.
#[derive(Clone, Copy)]
enum Service {
    Account,
    Chat,
    List,
}

async fn listen(shared: Arc<Shared>, listener: TcpListener, service: Service) {
    loop {
        let (stream, peer) = net::accept(&listener).await;
        let std::net::IpAddr::V4(ip) = peer.ip() else { continue };
        if !shared.internet && !is_local(ip.into()) {
            continue;
        }
        let limits = &shared.limits;
        let Some(slot) = shared.connections.enter(ip.into(), limits.clients, limits.clients_per_ip) else {
            shared.metrics.connections_refused.one();
            logging::refused(ip.into(), "connection", "connection limit");
            continue;
        };
        shared.metrics.connections.one();
        if let Err(error) = net::prepare(&stream, shared.limits.dead_seconds) {
            log::debug!("connection from {ip}: {error}"); // it is gone already
        }
        let shared = Arc::clone(&shared);
        tokio::spawn(async move {
            // The services log what matters; a client that went away or sent nonsense is no news.
            if let Err(error) = serve(&shared, stream, ip, service).await {
                log::debug!("connection from {ip}: {error}");
            }
            drop(slot);
        });
    }
}

async fn serve(shared: &Arc<Shared>, mut stream: TcpStream, ip: Ipv4Addr, service: Service) -> Result<()> {
    let result = match service {
        Service::Chat => return chat::serve(shared, stream, ip).await,
        Service::List => directory::serve(shared, &mut stream, ip).await,
        Service::Account => {
            let serving = account_channel::serve(shared, &mut stream, ip);
            tokio::time::timeout(ACCOUNT_CHANNEL, serving).await.unwrap_or(Err(Error::Damaged("timed out")))
        }
    };
    net::finish(stream).await;
    result
}

fn write_status(path: &Path, status: &Status, release: &str) -> std::io::Result<()> {
    let state = serde_json::json!({
        "connections": status.connections,
        "online": status.online,
        "rooms": status.rooms,
        "listings": status.listings,
        "nat": status.nat,
        "relays": status.relays,
        "accounts": status.accounts,
        "sessions": status.sessions,
        "signed_in": status.signed_in,
        "missions": status.missions,
        "time": clock::unix(),
        "pid": std::process::id(),
        "release": release,
    });
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(".tmp");
    std::fs::write(&temporary, state.to_string())?;
    std::fs::rename(&temporary, path)
}

/// The status numbers as JSON for the updater, which waits until nobody is online.
async fn publish_status(shared: Arc<Shared>, path: PathBuf) {
    loop {
        if let Ok(status) = shared.status().await
            && let Err(error) = write_status(&path, &status, &shared.release.name)
        {
            log::warn!("status file {}: {error}", path.display());
        }
        tokio::time::sleep(Duration::from_secs(15)).await;
    }
}

/// Writes the play time down every now and then.
async fn note_played(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        shared.note_played().await;
    }
}

/// The periodic status line, and what is cleaned up with it.
async fn report(shared: Arc<Shared>, period: Duration) {
    loop {
        tokio::time::sleep(period).await;
        logging::tidy();
        lock(&shared.friend_ops).tidy();
        lock(&shared.activity_ops).tidy();
        lock(&shared.cloud_window).tidy();
        lock(&shared.board_window).tidy();
        lock(&shared.board_reads).tidy();
        shared.gate.tidy();
        shared.signin.tidy();
        let ((lifetime, idle), days) = (shared.web_sessions, shared.limits.device_days);
        let tidy = move |store: &mut Store| {
            store.expire_names()?;
            store.expire_devices(days)?;
            store.expire_sessions(lifetime, idle)
        };
        let _ = shared.db.call(tidy).await;
        let Ok(status) = shared.status().await else { continue };
        log::info!(
            "status: {} connections, {} online, {} rooms, {} listings, {} NAT sessions, {} relays, {} accounts, \
             {} website sessions",
            status.connections,
            status.online,
            status.rooms,
            status.listings,
            status.nat,
            status.relays,
            status.accounts,
            status.sessions
        );
    }
}

/// What the log said last of each title's version check.
#[derive(Default)]
struct Versions(Vec<String>);

impl Versions {
    fn log(&mut self, titles: &Titles) {
        let first = &titles.first().name;
        let line = |title: &Arc<Title>| {
            let name = if title.name == *first { String::new() } else { format!(" of {}", title.name) };
            format!("game versions{name}: {}", title.gate)
        };
        let lines: Vec<String> = titles.iter().map(line).collect();
        lines.iter().filter(|line| !self.0.contains(line)).for_each(|line| log::info!("{line}"));
        self.0 = lines;
    }
}

/// Tells the log when the updater found another release.
async fn watch_versions(shared: Arc<Shared>, mut versions: Versions) {
    loop {
        tokio::time::sleep(Duration::from_secs(60)).await;
        versions.log(&shared.titles);
    }
}

/// Answers every request on the metrics port with the numbers.
async fn serve_metrics(shared: Arc<Shared>, listener: TcpListener) {
    loop {
        let (mut stream, _) = net::accept(&listener).await;
        let reading = net::read_until(&mut stream, b"", b"\r\n\r\n", 8192);
        if !matches!(tokio::time::timeout(Duration::from_secs(5), reading).await, Ok(Ok(_))) {
            continue;
        }
        let Ok(status) = shared.status().await else { continue };
        let times = shared.db.times();
        let gauges = [
            ("connected", status.connections),
            ("online", status.online as u64),
            ("rooms", status.rooms as u64),
            ("listings", status.listings as u64),
            ("listings_measured", status.measured as u64),
            ("nat_sessions", status.nat as u64),
            ("relays", status.relays as u64),
            ("accounts", status.accounts.unsigned_abs()),
            ("missions", status.missions as u64),
            ("database_jobs", times.jobs.get()),
            ("database_waited_microseconds", times.waited.get()),
            ("database_worked_microseconds", times.worked.get()),
        ];
        let body = metrics::render(&shared.metrics, &gauges);
        let answer = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain; version=0.0.4\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = net::write_all(&mut stream, answer.as_bytes(), 5).await;
        net::finish(stream).await;
    }
}

/// Tells systemd that the server is alive, as long as the database answers.
async fn watchdog(shared: Arc<Shared>, period: Duration) {
    loop {
        if matches!(tokio::time::timeout(period, shared.db.call(|_| Ok(()))).await, Ok(Ok(()))) {
            notify::send("WATCHDOG=1");
        }
        tokio::time::sleep(period / 2).await;
    }
}

/// `[server]`, checked.
struct Basics {
    ip: Ipv4Addr,
    internet: bool,
    cost: u8,
    status_period: Duration,
}

impl Basics {
    fn read(server: &Section) -> Result<Self> {
        let bind = server.text("bind", "127.0.0.1");
        let ip: Ipv4Addr = if bind == "localhost" { Ok(Ipv4Addr::LOCALHOST) } else { bind.parse() }
            .map_err(|_| Error::Config(format!("[server] bind={bind}: not an IPv4 address")))?;
        let internet = match server.text("allow", "local") {
            "any" => true,
            "local" => false,
            _ => return Err(Error::Config("allow must be local or any".into())),
        };
        if !internet && !ip.is_unspecified() && !is_local(ip.into()) {
            return Err(Error::Config("A public bind address needs allow = any".into()));
        }
        let cost = server.number("password_cost", 16)?;
        if !(4..=20).contains(&cost) {
            return Err(Error::Config(format!("[server] password_cost={cost}: use 14 to 18")));
        }
        let period = server.number("status_seconds", 600)?.max(1).unsigned_abs();
        Ok(Self { ip, internet, cost: cost as u8, status_period: Duration::from_secs(period) })
    }
}

/// Reads a whole configuration as a start does, and starts nothing.
pub fn read(ini: &Ini) -> Result<()> {
    let server = ini.section("server").ok_or_else(|| Error::Config("There is no [server] section.".into()))?;
    let basics = Basics::read(server)?;
    server.get("database").ok_or_else(no_database)?;
    Titles::read(ini)?;
    Limits::read(ini)?;
    Ports::read(ini)?;
    Places::read(ini)?;
    content::Settings::read(ini)?;
    Settings::read(ini, basics.internet)?;
    crate::update::run::check(&crate::update::run::SERVER, ini)
}

fn no_database() -> Error {
    Error::Config("[server] database is not set".into())
}

/// Opens more connections than most systems allow by default, as far as the system lets it.
fn raise_file_limit() {
    use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
    let limit = getrlimit(Resource::Nofile);
    let wanted = limit.maximum.unwrap_or(65_536).min(65_536);
    if limit.current.is_some_and(|current| current < wanted) {
        let _ = setrlimit(Resource::Nofile, Rlimit { current: Some(wanted), maximum: limit.maximum });
    }
}

/// Runs the server until it is told to stop.
pub fn run(config: &Path) -> Result<()> {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o077));
    let ini = Ini::read(config)?;
    let server = ini.section("server").ok_or_else(|| Error::Config("There is no [server] section.".into()))?;
    logging::start(server)?;
    for problem in crate::cli::check::problems(&ini) {
        log::warn!("configuration: {problem}");
    }
    let basics = Basics::read(server)?;
    raise_file_limit();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .worker_threads(std::thread::available_parallelism().map_or(2, usize::from).clamp(2, 8))
        .max_blocking_threads(32)
        .build()?;
    let (stop, mut threads) = (Arc::new(AtomicBool::new(false)), Vec::new());
    let result = runtime.block_on(start(&ini, server, &basics, &stop, &mut threads));
    stop.store(true, Ordering::Relaxed);
    // Ends the connections; what the database already took on is still finished below.
    runtime.shutdown_timeout(Duration::from_secs(3));
    let until = std::time::Instant::now() + Duration::from_secs(5);
    while threads.iter().any(|thread: &JoinHandle<()>| !thread.is_finished()) && std::time::Instant::now() < until {
        std::thread::sleep(Duration::from_millis(10));
    }
    if result.is_ok() {
        log::info!("stopped");
    }
    result
}

async fn start(
    ini: &Ini,
    server: &Section,
    basics: &Basics,
    stop: &Arc<AtomicBool>,
    threads: &mut Vec<JoinHandle<()>>,
) -> Result<()> {
    let titles = Arc::new(Titles::read(ini)?);
    let limits = Arc::new(Limits::read(ini)?);
    let ports = Ports::read(ini)?;
    let places = Places::read(ini)?;
    let content = content::Settings::read(ini)?;
    let web = Settings::read(ini, basics.internet)?;
    let update = ini.section_or_empty("update");
    let database = server.get("database").ok_or_else(no_database)?;
    let mut store = Store::open(Path::new(database))?;
    for title in titles.iter() {
        store.add_tables(title.module.tables())?;
        title.gate.allow_older(store.older_allowed(&title.name)?);
        if let Some(boards) = &title.boards {
            store.forget_listed(&title.name, boards)?;
            let changed = store.rate_boards(&title.name, boards)?;
            if changed > 0 {
                log::info!("leaderboards of {}: {changed} ratings changed with the configuration", title.name);
            }
        }
        for (board, rule) in title.scores.iter() {
            store.order_scores(&title.name, board, rule)?;
        }
    }
    let secret = keyfile::load(Path::new(server.text("key", "account.key")))?;
    let metrics = Arc::new(Metrics::default());
    let gate = Arc::new(Gate::new(basics.internet, &limits, Arc::clone(&metrics)));

    let restart = Arc::new(Restart::new(update.text("restart_file", "")));

    let ip = basics.ip;
    let directory = Arc::new(Directory::new(
        udp::bind(ip, ports.master)?,
        Arc::clone(&titles),
        Arc::clone(&limits),
        Arc::clone(&gate),
        Arc::clone(&metrics),
    ));
    let negotiator = Arc::new(Negotiator::new(
        udp::bind(ip, ports.natneg)?,
        Arc::clone(&titles),
        Arc::clone(&limits),
        Arc::clone(&gate),
        Arc::clone(&metrics),
        Arc::clone(&restart),
    ));
    let listeners = [(ports.account, Service::Account), (ports.chat, Service::Chat), (ports.list, Service::List)]
        .into_iter()
        .map(|(port, service)| Ok((net::listen(ip.into(), port)?, service)))
        .collect::<Result<Vec<_>>>()?;
    let web_listener = web.as_ref().map(|web| net::listen(web.ip, web.port)).transpose()?;
    let metrics_listener = metrics_listener(ini)?;

    let (db, database_thread) = Db::start(store)?;
    threads.push(database_thread);
    let hub = Arc::new(Hub::new(&limits));
    let shared = Arc::new(Shared {
        signin: SignIn::new(db.clone(), Arc::clone(&limits), Arc::clone(&metrics), basics.internet, basics.cost),
        friend_ops: Mutex::new(Buckets::new(limits.friend_ops, limits.friend_ops * 10)),
        activity_ops: Mutex::new(Buckets::new(limits.activity_ops, limits.activity_ops * 10)),
        cloud_window: Mutex::new(Window::new(3600)),
        cloud_places: Arc::new(Semaphore::new(limits.cloud_transfers.clamp(1, 1024) as usize)),
        cloud_active: Mutex::default(),
        board_window: Mutex::new(Window::new(3600)),
        board_reads: Mutex::new(Buckets::new(limits.board_reads, limits.board_reads * 10)),
        names: web.as_ref().map_or_else(Names::default, |web| web.names),
        web_sessions: web.as_ref().map_or((7 * 86_400, 86_400), |web| (web.lifetime, web.idle)),
        titles,
        limits,
        metrics,
        internet: basics.internet,
        secret,
        db,
        hub,
        directory,
        negotiator,
        gate,
        connections: Connections::default(),
        restart,
        places,
        content,
        started: clock::unix(),
        release: Release::read(),
    });
    let public = warriorspy_proto::seal::public_key(&shared.secret);
    log::info!("account key {}", random::hex(&public));
    if let Some(content) = &shared.content {
        let key = warriorspy_proto::content::TicketKey::new(&shared.secret).public();
        log::info!("content server {}:{}, tickets signed with {}", content.host, content.port, random::hex(&key));
    }

    let (hosts, relays) = (Arc::clone(&shared.directory), Arc::clone(&shared.negotiator));
    let (stop_hosts, stop_relays) = (Arc::clone(stop), Arc::clone(stop));
    threads.push(std::thread::Builder::new().name("reports".into()).spawn(move || hosts.run(&stop_hosts))?);
    threads.push(std::thread::Builder::new().name("relay".into()).spawn(move || relays.run(&stop_relays))?);
    for (listener, service) in listeners {
        tokio::spawn(listen(Arc::clone(&shared), listener, service));
    }
    let mut website = String::new();
    if let (Some(web), Some(listener)) = (web, web_listener) {
        website = format!("; website http://{}:{}/", web.ip, web.port);
        tokio::spawn(Arc::new(Site::new(Arc::clone(&shared), web)?).run(listener));
    }
    log::info!(
        "listening on {ip} ({} clients): TCP {}, {}, {}; UDP {}, {}{website}",
        if basics.internet { "any" } else { "local" },
        ports.account,
        ports.chat,
        ports.list,
        ports.master,
        ports.natneg
    );
    let mut versions = Versions::default();
    versions.log(&shared.titles);
    tokio::spawn(watch_versions(Arc::clone(&shared), versions));
    tokio::spawn(report(Arc::clone(&shared), basics.status_period));
    tokio::spawn(note_played(Arc::clone(&shared)));
    tokio::spawn(friends::keep_up(shared.db.clone(), Arc::clone(&shared.hub)));
    if let Some(listener) = metrics_listener {
        tokio::spawn(serve_metrics(Arc::clone(&shared), listener));
    }
    let status_file = Some(update.text("status_file", "")).filter(|path| !path.is_empty()).map(PathBuf::from);
    if let Some(path) = status_file.clone() {
        tokio::spawn(publish_status(Arc::clone(&shared), path));
    }
    if let Some(period) = notify::watchdog() {
        tokio::spawn(watchdog(Arc::clone(&shared), period));
    }
    println!("WarriorSpy ready");
    notify::send("READY=1");

    let result = wait(&threads[..]).await;
    notify::send("STOPPING=1");
    shared.note_played().await;
    if let Some(path) = status_file {
        let _ = std::fs::remove_file(path);
    }
    result
}

fn metrics_listener(ini: &Ini) -> Result<Option<TcpListener>> {
    let Some(section) = ini.section("metrics") else { return Ok(None) };
    let bind = section.text("bind", "127.0.0.1");
    let ip = bind.parse().ok().filter(|&ip| is_local(ip));
    let ip = ip.ok_or_else(|| Error::Config(format!("[metrics] bind={bind}: use a loopback or private address")))?;
    let port = section.number("port", 9105)?;
    let port = u16::try_from(port).map_err(|_| Error::Config(format!("[metrics] port={port}: not a port")))?;
    Ok(Some(net::listen(ip, port)?))
}

/// Returns when the server is told to stop, or with an error when one of its threads died.
async fn wait(threads: &[JoinHandle<()>]) -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let (mut term, mut int) = (signal(SignalKind::terminate())?, signal(SignalKind::interrupt())?);
    let mut look = tokio::time::interval(Duration::from_secs(1));
    loop {
        tokio::select! {
            _ = term.recv() => return Ok(()),
            _ = int.recv() => return Ok(()),
            _ = look.tick() => {
                if threads.iter().any(JoinHandle::is_finished) {
                    log::error!("a service thread ended; stopping");
                    return Err(Error::Stopped);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports() {
        let mut ports = Ports::read(&Ini::parse("[ports]\nchat = 7000\n").unwrap()).unwrap();
        assert_eq!((ports.chat, ports.list), (7000, 28910));
        ports.apply("1,,x,4");
        assert_eq!(ports, Ports { master: 1, natneg: 27901, account: 29901, chat: 4, list: 28910 });
        assert!(Ports::read(&Ini::parse("[ports]\nchat = 70000\n").unwrap()).is_err());
    }

    #[test]
    fn basics() {
        let read = |text: &str| Basics::read(Ini::parse(text).unwrap().section("server").unwrap());
        assert!(!read("[server]\n").unwrap().internet);
        assert!(read("[server]\nbind=8.8.8.8\nallow=any\n").unwrap().internet);
        for wrong in ["bind=8.8.8.8", "bind=x", "allow=all", "password_cost=40"] {
            assert!(read(&format!("[server]\n{wrong}\n")).is_err(), "{wrong}");
        }
    }
}
