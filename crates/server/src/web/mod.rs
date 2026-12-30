// SPDX-License-Identifier: MIT
//! The website: the games with their open matches, players' pages, friends, sign-in, the account page and the admin
//! panel. Small pages made on the server, behind the host's HTTPS proxy.
//!
//! Session cookies are random 32-byte tokens (the database keeps a hash), HttpOnly, SameSite=Strict and, behind
//! HTTPS, Secure with the `__Host-` prefix. Every form carries a CSRF token (the session's, or a double-submit
//! cookie on the sign-in form), and posts from other sites are refused by Origin and Sec-Fetch-Site. Requests are
//! limited per address; failed sign-ins count together with the games'.

mod account;
mod admin;
mod games;
pub mod http;
mod pages;
mod player;

use crate::core::ini::Ini;
use crate::core::limits::Buckets;
use crate::core::net::{self, Connections, is_local};
use crate::core::random;
use crate::core::store::WebSession;
use crate::server::Shared;
use crate::services::account::Names;
use crate::{Error, Result, lock};
use http::{Request, Response, Unread};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use subtle::ConstantTimeEq;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Semaphore;

const STATIC: [(&str, &str, &[u8]); 4] = [
    ("logo.png", "image/png", include_bytes!("../../static/logo.png")),
    ("icon.png", "image/png", include_bytes!("../../static/icon.png")),
    ("site.css", "text/css; charset=utf-8", include_bytes!("../../static/site.css")),
    ("admin.js", "text/javascript; charset=utf-8", include_bytes!("../../static/admin.js")),
];

/// What a file costs of a visitor's requests: a page brings several.
const FILE_COST: f64 = 0.1;

const DAY: i64 = 86_400;

/// `[web]`.
pub struct Settings {
    pub ip: IpAddr,
    pub port: u16,
    /// The title whose accounts the site shows, as `[web] game` names it.
    game: Option<String>,
    secure: bool,
    proxy: bool,
    origin: String,
    pub names: Names,
    /// Seconds a session may last, and may be idle.
    pub lifetime: i64,
    pub idle: i64,
    /// Seconds after a sign-in in which the admin panel opens.
    admin_age: i64,
}

impl Settings {
    /// `None` without a `[web]` section. `internet`: the server's `allow = any`.
    pub fn read(ini: &Ini, internet: bool) -> Result<Option<Self>> {
        let Some(web) = ini.section("web") else { return Ok(None) };
        let bind = web.text("bind", "127.0.0.1");
        let ip = bind.replace("localhost", "127.0.0.1").parse();
        let port = web.number("port", 8090)?;
        Ok(Some(Self {
            ip: ip.map_err(|_| Error::Config(format!("[web] bind={bind}: not an address")))?,
            port: u16::try_from(port).map_err(|_| Error::Config(format!("[web] port={port}: not a port")))?,
            game: web.get("game").map(Into::into),
            secure: web.boolean("secure", internet)?,
            proxy: web.boolean("proxy", false)?,
            origin: web.text("origin", "").trim_end_matches('/').into(),
            names: Names {
                cooldown: web.number("nick_cooldown_days", 30)? * DAY,
                keep: web.number("name_reserved_days", 90)?.max(0) * DAY,
            },
            lifetime: web.number("session_days", 7)? * DAY,
            idle: web.number("idle_hours", 24)? * 3600,
            admin_age: web.number("admin_hours", 12)? * 3600,
        }))
    }
}

pub struct Site {
    shared: Arc<Shared>,
    settings: Settings,
    /// The realm of the accounts.
    realm: String,
    session_cookie: String,
    csrf_cookie: String,
    visitors: Connections,
    requests: Mutex<Buckets<IpAddr>>,
    admin_actions: Mutex<Buckets<i64>>,
    /// The open games of each title, as shown lately.
    open_games: Mutex<HashMap<String, Arc<games::Listed>>>,
    public_players: Mutex<games::PublicPlayers>,
}

/// A page's answer: `Err` is one too, so a page can end early with `?`.
type Page = std::result::Result<Response, Stop>;

/// Why a page ends early.
enum Stop {
    With(Box<Response>),
    Failed(Error),
}

impl From<Response> for Stop {
    fn from(response: Response) -> Self {
        Self::With(Box::new(response))
    }
}

impl From<Error> for Stop {
    fn from(error: Error) -> Self {
        Self::Failed(error)
    }
}

/// A signed-in browser.
struct Session {
    of: WebSession,
    token: Vec<u8>,
}

impl Session {
    fn csrf(&self) -> String {
        random::hex(&self.of.csrf)
    }
}

impl Site {
    pub fn new(shared: Arc<Shared>, settings: Settings) -> Result<Self> {
        let title = match &settings.game {
            Some(name) => shared.titles.get(name.as_bytes()),
            None => Some(shared.titles.first()),
        };
        let title = title.ok_or_else(|| Error::Config("[web] game must be one of the titles".into()))?;
        let (requests, actions) = (shared.limits.web_requests, shared.limits.admin_ops);
        let prefix = if settings.secure { "__Host-" } else { "" };
        Ok(Self {
            realm: title.realm.clone(),
            session_cookie: format!("{prefix}wsid"),
            csrf_cookie: format!("{prefix}wscsrf"),
            visitors: Connections::default(),
            requests: Mutex::new(Buckets::new(requests, requests * 6)),
            admin_actions: Mutex::new(Buckets::new(actions, actions * 10)),
            open_games: Mutex::default(),
            public_players: Mutex::default(),
            settings,
            shared,
        })
    }

    pub async fn run(self: Arc<Self>, listener: TcpListener) {
        let places = Arc::new(Semaphore::new(self.shared.limits.web_connections.clamp(1, 65_536) as usize));
        loop {
            // Without a free place the next connection waits in the listener's queue.
            let Ok(place) = Arc::clone(&places).acquire_owned().await else { return };
            let (stream, peer) = net::accept(&listener).await;
            let site = Arc::clone(&self);
            tokio::spawn(async move {
                site.connection(stream, peer.ip().to_canonical()).await;
                drop(place);
            });
        }
    }

    async fn connection(self: Arc<Self>, mut stream: TcpStream, peer: IpAddr) {
        let limit = Duration::from_secs(20);
        let response = match tokio::time::timeout(limit, self.answer(&mut stream, peer)).await {
            Ok(Ok(response)) => response,
            Ok(Err(Unread::Refused(status, text))) => pages::error(status, text),
            Ok(Err(Unread::Silent)) | Err(_) => return,
        };
        if net::write_all(&mut stream, &response.encode(self.settings.secure), 20).await.is_ok() {
            net::finish(stream).await;
        }
    }

    async fn answer(self: &Arc<Self>, stream: &mut TcpStream, peer: IpAddr) -> std::result::Result<Response, Unread> {
        let (head, rest) = http::read_head(stream).await?;
        let ip = head.client(peer, self.settings.proxy);
        if !self.shared.internet && !is_local(ip) {
            return Err(Unread::Silent);
        }
        // Forms that come slowly take a place each: a quarter of all is enough for one visitor.
        let most = self.shared.limits.web_connections;
        let Some(_place) = self.visitors.enter(ip, u64::MAX, most / 4 + 1) else {
            return Ok(pages::error(429, "Too many requests. Slow down and try again in a minute."));
        };
        self.shared.metrics.web_requests.one();
        let file = head.path.starts_with("/static/") || is_picture(&head.path);
        if !lock(&self.requests).take(ip, if file { FILE_COST } else { 1.0 }) {
            return Ok(pages::error(429, "Too many requests. Slow down and try again in a minute."));
        }
        let mut request = Request { head, form: Default::default(), ip };
        if request.head.method == "POST" {
            request.form = http::read_form(stream, &request.head, rest).await?;
            if !self.same_origin(&request) {
                return Ok(pages::error(403, "This form was sent from another site."));
            }
        }
        // In a task of its own: a page that fails is an error page, not a dead connection.
        let site = Arc::clone(self);
        match tokio::spawn(async move { site.route(&request).await }).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(Stop::With(response))) => Ok(*response),
            failed @ (Ok(Err(Stop::Failed(_))) | Err(_)) => {
                let why = if let Ok(Err(Stop::Failed(error))) = &failed { error.to_string() } else { "panic".into() };
                log::error!("website request failed: {why}");
                Ok(pages::error(500, "Something went wrong. Try again later."))
            }
        }
    }

    /// Browsers name the site a form came from; tools that do not still need the form's token.
    fn same_origin(&self, request: &Request) -> bool {
        if !matches!(request.head.header("sec-fetch-site"), None | Some("same-origin" | "none")) {
            return false;
        }
        let Some(origin) = request.head.header("origin") else { return true };
        if !self.settings.origin.is_empty() {
            return origin == self.settings.origin;
        }
        let scheme = if self.settings.secure { "https" } else { "http" };
        origin == format!("{scheme}://{}", request.head.header("host").unwrap_or_default())
    }

    async fn route(&self, request: &Request) -> Page {
        const PATHS: [&str; 20] = [
            "/",
            "/games",
            "/friends",
            "/login",
            "/account",
            "/account/privacy",
            "/account/name",
            "/account/password",
            "/account/devices",
            "/account/data",
            "/account/delete",
            "/logout",
            "/admin",
            "/admin/news",
            "/admin/versions",
            "/admin/restart",
            "/admin/accounts",
            "/admin/account",
            "/admin/log",
            "/admin/boards",
        ];
        let path = request.head.path.as_str();
        match (request.head.method.as_str(), path) {
            ("GET", "/") => self.home(request).await,
            ("GET", "/games") => self.game_list(request).await,
            ("GET", "/friends") => self.friends(request).await,
            ("POST", "/friends") => self.friends_action(request).await,
            ("GET", "/login") => self.login_form(request).await,
            ("POST", "/login") => self.login(request).await,
            ("GET", "/account") => self.account(request).await,
            ("POST", "/account/privacy") => self.change_privacy(request).await,
            ("POST", "/account/name") => self.rename(request).await,
            ("POST", "/account/password") => self.change_password(request).await,
            ("POST", "/account/devices") => self.end_devices(request).await,
            ("GET", "/account/data") => self.own_data(request).await,
            ("POST", "/account/delete") => self.delete_account(request).await,
            ("POST", "/logout") => self.logout(request).await,
            ("GET", "/admin") => self.admin_home(request).await,
            ("POST", "/admin/news") => self.admin_news(request).await,
            ("POST", "/admin/versions") => self.admin_versions(request).await,
            ("POST", "/admin/restart") => self.admin_restart(request).await,
            ("GET", "/admin/accounts") => self.admin_accounts(request).await,
            ("GET", "/admin/account") => self.admin_account(request).await,
            ("POST", "/admin/account") => self.admin_action(request).await,
            ("GET", "/admin/log") => self.admin_log(request).await,
            ("GET", "/admin/boards") => self.admin_boards(request).await,
            ("POST", "/admin/boards") => self.admin_board_action(request).await,
            ("GET", _) if path.starts_with("/static/") => {
                let file = STATIC.iter().find(|(name, ..)| *name == &path[8..]);
                Ok(file.map_or_else(no_page, |(_, kind, body)| Response::file(body, kind)))
            }
            ("GET", _) if path.starts_with("/games/") => self.game(request, &path[7..]).await,
            ("GET", _) if path.starts_with("/player/") => self.player(request, &path[8..]).await,
            _ if PATHS.contains(&path) || path.starts_with("/games/") || path.starts_with("/player/") => {
                Ok(pages::error(405, "That does not work here."))
            }
            _ => Ok(no_page()),
        }
    }

    fn cookie(&self, response: &mut Response, name: &str, value: &str, seconds: i64) {
        let secure = if self.settings.secure { "; Secure" } else { "" };
        let cookie = format!("{name}={value}; Path=/; HttpOnly; SameSite=Strict; Max-Age={seconds}{secure}");
        response.headers.push(("Set-Cookie", cookie));
    }

    /// The signed-in account. A disabled account's sessions end.
    async fn session(&self, request: &Request) -> Result<Option<Session>> {
        let Some(token) = random::unhex(request.head.cookie(&self.session_cookie)).filter(|token| token.len() == 32)
        else {
            return Ok(None);
        };
        let (lifetime, idle, key) = (self.settings.lifetime, self.settings.idle, token.clone());
        // A page that loads again by itself does not say that somebody is there.
        let renew = !request.head.path.starts_with("/games/");
        let session = self.shared.db.call(move |store| store.session(&key, lifetime, idle, renew)).await?;
        Ok(session.filter(|session| !session.account.disabled).map(|of| Session { of, token }))
    }

    /// The session of a post from a signed-in page.
    async fn authorised(&self, request: &Request) -> std::result::Result<Session, Stop> {
        let session = self.session(request).await?.ok_or_else(|| Response::redirect("/login"))?;
        if !token_matches(request, &session.csrf()) {
            return Err(pages::error(403, "The form expired. Open the page again.").into());
        }
        Ok(session)
    }
}

/// `/games/SLUG/PICTURE.png`: only that is a file; anything else that is called so is a page.
fn is_picture(path: &str) -> bool {
    path.strip_prefix("/games/").and_then(|path| path.split_once('/')).is_some_and(|(_, file)| file.ends_with(".png"))
}

fn no_page() -> Response {
    pages::error(404, "There is no such page.")
}

/// Whether a form carries the token.
fn token_matches(request: &Request, expected: &str) -> bool {
    !expected.is_empty() && bool::from(request.field("csrf").as_bytes().ct_eq(expected.as_bytes()))
}
