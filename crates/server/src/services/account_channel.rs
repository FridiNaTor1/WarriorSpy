// SPDX-License-Identifier: MIT
//! TCP 29901: the encrypted account channel (one request per connection: registration, sign-in, news, cross-save,
//! leaderboards, what players do and the operations of the titles' modules), and the original registration request, which only a LAN server accepts.

use crate::core::net::{self, read_array, read_exact};
use crate::core::password::Letters;
use crate::core::signin::{Proof, SignedIn};
use crate::core::store::device_id;
use crate::core::versions::{Judged, Verdict, Version};
use crate::core::{clock, logging, random, rules};
use crate::server::Shared;
use crate::services::{account, activity, boards, cloud, content, scores};
use crate::titles::{Access, Call, Title};
use crate::{Error, Result, lock};
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpStream;
use warriorspy_proto::channel::{self, Direction, MAX_REQUEST, Status, op, parse_message, push_field};
use warriorspy_proto::{is_field, seal::TAG};

/// The longest version or platform text a client may send.
pub const MAX_TEXT: usize = 32;

/// The records of one connection.
pub struct Channel<'a> {
    pub stream: &'a mut TcpStream,
    inbound: Direction,
    outbound: Direction,
}

impl Channel<'_> {
    pub async fn send(&mut self, plain: &[u8]) -> io::Result<()> {
        let record = self.outbound.seal(plain);
        net::write_all(self.stream, &record, 60).await
    }

    pub async fn status(&mut self, status: Status) -> io::Result<()> {
        self.send(&[status as u8]).await
    }

    /// The next record of at most `limit` bytes, or `None` when it is damaged or too long.
    pub async fn receive(&mut self, limit: usize, seconds: u64) -> io::Result<Option<Vec<u8>>> {
        let size = usize::from(u16::from_be_bytes(read_array(self.stream, seconds).await?));
        if !(TAG..=limit + TAG).contains(&size) {
            return Ok(None);
        }
        let mut sealed = vec![0; size];
        read_exact(self.stream, &mut sealed, seconds).await?;
        Ok(self.inbound.open(&sealed))
    }
}

pub async fn serve(shared: &Arc<Shared>, stream: &mut TcpStream, ip: Ipv4Addr) -> Result<()> {
    let head: [u8; 4] = read_array(stream, 60).await?;
    if head != channel::MAGIC {
        return original(shared, stream, ip, &head).await;
    }
    if !shared.signin.handshake(ip.into()) {
        logging::refused(ip.into(), "account channel", "rate limit");
        return Ok(());
    }
    let client = read_array(stream, 10).await?;
    let Some((hello, keys)) = channel::accept(&shared.secret, &random::bytes(), &client) else { return Ok(()) };
    net::write_all(stream, &hello, 30).await?;
    let mut channel = Channel { stream, inbound: keys.inbound, outbound: keys.outbound };
    let Some(request) = channel.receive(MAX_REQUEST - TAG, 30).await?.filter(|request| !request.is_empty()) else {
        return Ok(());
    };
    if matches!(request[0], op::CLOUD_INFO..=op::CLOUD_DELETE) {
        return cloud::serve(shared, &mut channel, ip, &request).await;
    }
    let answered = tokio::select! {
        answered = answer(shared, ip, &request) => answered,
        // A client that gave up waiting must not keep its place in the queue for password checks.
        () = gone(channel.stream) => return Ok(()),
    };
    let reply = match answered {
        Ok(reply) => reply,
        Err(status) => vec![status? as u8],
    };
    Ok(channel.send(&reply).await?)
}

/// Ends when the client closed its side. A client that sends more than its request keeps its place.
async fn gone(stream: &TcpStream) {
    match stream.peek(&mut [0]).await {
        Ok(0) | Err(_) => {}
        Ok(_) => std::future::pending().await,
    }
}

/// A refusal with a status, or an error that ends the connection without an answer.
pub(super) type Refused = Result<Status>;

fn failed(error: Error) -> Refused {
    Err(error)
}

/// The title of a request when it is known and has the service.
pub fn title<'a>(shared: &'a Shared, name: &[u8], uses: impl Fn(&Title) -> bool) -> Option<&'a Arc<Title>> {
    shared.titles.get(name).filter(|title| uses(title))
}

/// A name and password of a request, when a game can have sent them.
pub(super) fn password<'a>(nick: &'a [u8], password: &'a [u8]) -> Option<(&'a str, &'a [u8])> {
    let nick = std::str::from_utf8(nick).ok().filter(|nick| rules::is_game_nick(nick))?;
    rules::is_game_password(password).then_some((nick, password))
}

/// Whether a player may choose the name now. Accounts from before the rule keep theirs.
fn is_new_name(shared: &Shared, title: &Title, nick: &str) -> bool {
    let guests = shared.titles.guest_prefixes(&title.realm);
    rules::nick_problem(nick, guests.iter().map(String::as_str)).is_none()
}

/// What a request signs in with: a name and a password, or no name and a device key.
pub fn proof<'a>(nick: &'a [u8], secret: &'a [u8]) -> Option<Proof<'a>> {
    if nick.is_empty() {
        return secret.try_into().ok().map(Proof::Key);
    }
    password(nick, secret).map(|(nick, password)| Proof::Password(nick, password))
}

/// Tells a game that it is too old. Games from before the version check know only that online play is off.
pub(super) fn outdated(title: &Title, versioned: bool, needed: Version) -> std::result::Result<Vec<u8>, Refused> {
    if !versioned {
        return Err(Ok(Status::Disabled));
    }
    let latest = title.gate.latest().map(|latest| latest.to_string()).unwrap_or_default();
    Ok(channel::message(Status::UpdateRequired as u8, &[latest.as_bytes(), needed.to_string().as_bytes()]))
}

async fn answer(shared: &Arc<Shared>, ip: Ipv4Addr, request: &[u8]) -> std::result::Result<Vec<u8>, Refused> {
    let refuse = |status| Err(Ok(status));
    let Some((op, fields)) = parse_message(request) else { return refuse(Status::BadRequest) };
    if op >= op::MODULE {
        return module(shared, ip, op, &fields).await;
    }
    // Builds with the version check add their version (and to CREATE and LOGIN their platform). News with the platform,
    // too, are for games from 0.5.0 on, which write the line about a newer release themselves.
    let (plain, versioned) = match op {
        op::NEWS => (1, if fields.len() == 3 { 3 } else { 2 }),
        op::CREATE | op::LOGIN => (3, 5),
        op::KEY => (3, 6),
        op::END_KEY => return end_key(shared, &fields).await,
        op::WHERE => return places(shared, &fields),
        op::BOARD_RESULT | op::BOARD_READ => return boards::answer(shared, ip, op, &fields).await,
        op::CLOUD_LIST => return cloud::list(shared, ip, &fields).await,
        op::SCORE => return scores::hand_in(shared, ip, &fields).await,
        op::SCORES => return scores::read(shared, ip, &fields).await,
        op::MANAGE => return account::manage(shared, ip, &fields).await,
        op::CONTENT => return content::answer(shared, ip, &fields).await,
        op::PLAYING..=op::AVATAR => return activity::answer(shared, ip, op, &fields).await,
        _ => return refuse(Status::BadRequest),
    };
    if fields.len() != versioned && (fields.len() != plain || op == op::KEY) {
        return refuse(Status::BadRequest);
    }
    let uses = |title: &Title| if op == op::NEWS { title.services.news } else { title.services.accounts };
    let Some(title) = title(shared, fields[0], uses) else { return refuse(Status::Disabled) };
    let versioned = fields.len() == versioned;
    if !fields[plain..].iter().all(|text| text.len() <= MAX_TEXT && is_field(text)) {
        return refuse(Status::BadRequest);
    }
    let text = |at: usize| fields.get(at).map_or("", |text| std::str::from_utf8(text).unwrap_or(""));
    let version = versioned.then(|| text(plain));
    let now = clock::unix();
    let judged = title.gate.judge(version, now);

    let mut reply = vec![Status::Ok as u8];
    if op == op::NEWS {
        if judged.verdict == Verdict::Refused && !versioned {
            reply.extend_from_slice(title.outdated_news.as_bytes());
            return Ok(reply);
        }
        let restart = shared.restart.seconds(clock::unix_millis() as f64 / 1000.0);
        let mut line = None;
        if fields.len() == 3 {
            push_field(&mut reply, news_words(restart, &judged).as_bytes());
        } else if versioned {
            push_field(&mut reply, restart.map(|seconds| seconds.to_string()).unwrap_or_default().as_bytes());
            line = title.notice(&judged);
        }
        let name = title.name.clone();
        let news = shared.db.call(move |store| store.news(Some(&name))).await.map_err(failed)?;
        let texts: Vec<&str> =
            [line.as_deref(), Some(&news)].into_iter().flatten().filter(|text| !text.is_empty()).collect();
        reply.extend_from_slice(texts.join(" - ").as_bytes());
        return Ok(reply);
    }
    if judged.verdict == Verdict::Refused {
        let (what, platform) = (if op == op::CREATE { "account creation" } else { "sign-in" }, text(4));
        let needed = title.gate.needed(now);
        log::info!(
            "{what} refused for game version {} ({}) from {ip}: minimum {needed}",
            version.unwrap_or("none"),
            if versioned { platform } else { "unknown" },
        );
        return outdated(title, versioned, needed);
    }
    let capitals_only = !title.types_small_letters(version);
    if op == op::CREATE {
        let Some((nick, password)) = password(fields[1], fields[2]) else { return refuse(Status::BadRequest) };
        if !is_new_name(shared, title, nick) {
            // The games explain no other answer better: "That username is taken."
            return refuse(Status::Taken);
        }
        // A game that types only capitals knows no other: its password goes on counting in any case.
        let typed = !capitals_only || Letters::of(password) == Letters::Small;
        let letters = if typed { Letters::of(password) } else { Letters::AnyCase };
        let made = shared.signin.create(ip.into(), &title.realm, nick, password, letters, false);
        let made = made.await.map_err(failed)?;
        push_field(&mut reply, made.map_err(Ok)?.to_string().as_bytes());
    } else {
        let proof = proof(fields[1], fields[2]).filter(|proof| op == op::LOGIN || matches!(proof, Proof::Password(..)));
        let Some(proof) = proof else { return refuse(Status::BadRequest) };
        let checked = shared.signin.prove(ip.into(), &title.realm, proof, capitals_only);
        let mut signed_in = match checked.await.map_err(failed)? {
            Ok(signed_in) => signed_in,
            Err(Status::UpdateRequired) => {
                log::info!(
                    "sign-in refused for game version {}: a password with small letters",
                    version.unwrap_or("none")
                );
                return outdated(title, versioned, title.small_letters);
            }
            Err(status) => return refuse(status),
        };
        let mut key = None;
        if op == op::KEY {
            let made = shared.signin.new_key(&signed_in.account, text(5), text(4)).await.map_err(failed)?;
            // The game then signs in without a key, for this run.
            let Some((new, device)) = made else { return refuse(Status::Full) };
            log::info!("account {} has a key for a new device ({}) from {ip}", signed_in.account.id, text(4));
            key = Some(new);
            signed_in = SignedIn { device: Some(device), ..signed_in };
        }
        push_field(&mut reply, signed_in.account.id.to_string().as_bytes());
        push_field(&mut reply, signed_in.account.nick.as_bytes());
        push_field(
            &mut reply,
            &shared.signin.ticket(title, &signed_in, version.and_then(Version::parse).unwrap_or_default()),
        );
        if let Some(key) = key {
            push_field(&mut reply, &key);
        }
    }
    if versioned {
        push_field(&mut reply, judged.newest.map(|newest| newest.to_string()).unwrap_or_default().as_bytes());
    }
    Ok(reply)
}

/// What the news say in numbers: words `NAME=VALUE`. More may come, so games skip those they do not know.
fn news_words(restart: Option<u64>, judged: &Judged) -> String {
    let words = [
        restart.map(|seconds| format!("restart={seconds}")),
        judged.newest.map(|newest| format!("newest={newest}")),
        judged.left.map(|seconds| format!("update={seconds}")),
    ];
    words.into_iter().flatten().collect::<Vec<_>>().join(" ")
}

/// Where the services are. Fields: title and version; the version is not looked at yet.
fn places(shared: &Shared, fields: &[&[u8]]) -> std::result::Result<Vec<u8>, Refused> {
    let &[name, _version] = fields else { return Err(Ok(Status::BadRequest)) };
    title(shared, name, |_| true).ok_or(Ok(Status::Disabled))?;
    Ok(channel::message(Status::Ok as u8, &shared.places.lines().collect::<Vec<_>>()))
}

/// A device gives its key back. The answer does not tell whether there was one.
async fn end_key(shared: &Arc<Shared>, fields: &[&[u8]]) -> std::result::Result<Vec<u8>, Refused> {
    let &[name, key] = fields else { return Err(Ok(Status::BadRequest)) };
    let Ok(key) = key.try_into() else { return Err(Ok(Status::BadRequest)) };
    title(shared, name, |title| title.services.accounts).ok_or(Ok(Status::Disabled))?;
    shared.end_device(device_id(key)).await.map_err(failed)?;
    Err(Ok(Status::Ok))
}

/// An operation of a title's own module.
async fn module(shared: &Arc<Shared>, ip: Ipv4Addr, op: u8, fields: &[&[u8]]) -> std::result::Result<Vec<u8>, Refused> {
    let Some((name, mut own)) = fields.split_first() else { return Err(Ok(Status::BadRequest)) };
    let title = title(shared, name, |_| true).ok_or(Ok(Status::Disabled))?;
    let access = title.module.operations(op).ok_or(Ok(Status::BadRequest))?;
    let account = match access {
        Access::Open => None,
        Access::Account => {
            let ([nick, secret], rest) = own.split_first_chunk().ok_or(Ok(Status::BadRequest))?;
            own = rest;
            let proof = proof(nick, secret).ok_or(Ok(Status::BadRequest))?;
            let checked = shared.signin.prove(ip.into(), &title.realm, proof, false).await.map_err(failed)?;
            let account = checked.map_err(Ok)?.account;
            if !lock(&shared.activity_ops).take(account.id, 1.0) {
                return Err(Ok(Status::Limited));
            }
            Some(account)
        }
    };
    let (title, fields) = (Arc::clone(title), own.iter().map(|field| field.to_vec()).collect::<Vec<_>>());
    let call = move |store: &mut crate::core::store::Store| {
        title.module.operation(Call { title: &title, account: account.as_ref(), op, fields: &fields, store })
    };
    shared.db.call(call).await.map_err(failed)
}

/// The original registration request, in clear text.
async fn original(shared: &Arc<Shared>, stream: &mut TcpStream, ip: Ipv4Addr, head: &[u8]) -> Result<()> {
    const REFUSED: &[u8] = b"\\nur\\516\\final\\";
    let reading = net::read_until(stream, head, b"\\final\\", 8192);
    let (request, _) = tokio::time::timeout(Duration::from_secs(60), reading)
        .await
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let parts: Vec<&[u8]> = request[..request.len() - 7].split(|&c| c == b'\\').collect();
    if parts.len() > 40 || parts.get(..3) != Some(&[b"".as_slice(), b"newuser", b""]) {
        return Ok(());
    }
    let find =
        |key: &[u8]| parts[3..].as_chunks().0.iter().rev().find(|[name, _]| *name == key).map(|[_, value]| *value);
    let (Some(game), Some(nick), Some(password)) = (find(b"gamename"), find(b"nick"), find(b"pass")) else {
        return Ok(());
    };
    let Some(title) = title(shared, game, |title| title.services.accounts) else { return Ok(()) };
    let Some((nick, password)) = self::password(nick, password) else { return Ok(()) };
    if shared.internet {
        logging::refused(ip.into(), "clear-text account creation", "only on a LAN");
        return Ok(net::write_all(stream, REFUSED, 30).await?);
    }
    if !is_new_name(shared, title, nick) {
        return Ok(net::write_all(stream, REFUSED, 30).await?);
    }
    let reply = match shared.signin.create(ip.into(), &title.realm, nick, password, Letters::AnyCase, true).await? {
        Ok(id) => format!("\\nur\\0\\pid\\{id}\\final\\").into_bytes(),
        Err(_) => REFUSED.to_vec(),
    };
    Ok(net::write_all(stream, &reply, 30).await?)
}
