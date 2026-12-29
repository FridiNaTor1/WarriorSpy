// SPDX-License-Identifier: MIT
//! TCP 6667: the original Peer chat protocol (an IRC dialect behind a stream cipher) with sign-in by ticket, the
//! title's lobby, staging rooms and the friends list ([`crate::services::friends`]).

use crate::core::limits::Bucket;
use crate::core::signin::Pass;
use crate::core::store::{Account, Store};
use crate::core::versions::{Verdict, Version};
use crate::core::{clock, logging, net, random, rules};
use crate::server::Shared;
use crate::services::friends::{self, Caller, FriendStatus, Reply};
use crate::services::hub::{ConnectionId, JoinRefusal, Outbox};
use crate::titles::Title;
use crate::{Result, lock};
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::net::tcp::OwnedReadHalf;
use tokio::time::timeout;
use warriorspy_proto::gamespy::ChatStream;

/// The longest line a client may send.
const MAX_LINE: usize = 4096;
/// The longest message to a room, in characters.
const MAX_MESSAGE: usize = 400;
/// The longest room password or invite token.
const MAX_PASSWORD: usize = 30;

pub async fn serve(shared: &Arc<Shared>, mut stream: TcpStream, ip: Ipv4Addr) -> Result<()> {
    let hello = timeout(Duration::from_secs(60), net::read_until(&mut stream, b"", b"\n", 8192)).await;
    let (hello, rest) = hello.map_err(|_| io::Error::from(io::ErrorKind::TimedOut))??;
    let words: Vec<&[u8]> = hello.split(u8::is_ascii_whitespace).filter(|word| !word.is_empty()).collect();
    let &[b"CRYPT", b"des", b"1", name] = words.as_slice() else { return Ok(()) };
    let Some(title) = shared.titles.get(name).filter(|title| title.services.chat).cloned() else { return Ok(()) };
    let [from_client, to_client] = [random::hex(&random::bytes::<8>()), random::hex(&random::bytes::<8>())];
    net::write_all(&mut stream, format!(":s 705 * {from_client} {to_client}\r\n").as_bytes(), 30).await?;

    let out = Outbox::new(ChatStream::new(to_client.as_bytes(), &title.key), Arc::clone(&shared.metrics));
    let cipher = ChatStream::new(from_client.as_bytes(), &title.key);
    let (reader, writer) = stream.into_split();
    let writing = tokio::spawn(out.clone().run(writer));
    let (id, lobby) = (shared.hub.connect(), title.lobby());
    let session = Session {
        shared: Arc::clone(shared),
        lobby: lobby.clone(),
        title,
        ip,
        id,
        out: out.clone(),
        account: 0,
        version: Some(Version::default()),
        name: None,
        nick: None,
        reader,
        cipher,
        buffer: Vec::new(),
    };
    // In a task of its own, so the player also leaves its rooms when the session fails.
    let ended = tokio::spawn(session.run(rest)).await;
    if ended.is_err() {
        log::error!("a chat session failed");
    }
    leave(shared, id, &lobby).await;
    out.close();
    if let (Ok(reader), Ok(writer)) = (ended, writing.await)
        && let Ok(stream) = reader.reunite(writer)
    {
        net::finish(stream).await;
    }
    Ok(())
}

/// Ends what a connection had: its rooms and its presence.
async fn leave(shared: &Arc<Shared>, id: ConnectionId, lobby: &str) {
    let account = shared.hub.account_of(id);
    for room in shared.hub.rooms_of(id) {
        if shared.hub.part(id, &room) && room != lobby {
            left(shared, &room, account).await;
        }
    }
    if let Some(account) = shared.hub.leave(id) {
        let hub = Arc::clone(&shared.hub);
        let _ = shared.db.call(move |store| friends::moved(store, &hub, &[account])).await;
    }
}

/// A player left a staging room or was removed from it.
async fn left(shared: &Arc<Shared>, room: &str, account: i64) {
    if account == 0 && shared.hub.accounts_in(room).is_empty() {
        return;
    }
    let (hub, room) = (Arc::clone(&shared.hub), room.to_owned());
    let _ = shared.db.call(move |store| friends::left_room(store, &hub, &room, account)).await;
}

struct Session {
    shared: Arc<Shared>,
    title: Arc<Title>,
    lobby: String,
    ip: Ipv4Addr,
    id: ConnectionId,
    out: Outbox,
    /// 0 before a sign-in and for guests.
    account: i64,
    /// The game's version: of its sign-in, or what a guest said (0 when it said none); `None` when it is not asked for.
    version: Option<Version>,
    /// The name this connection may take.
    name: Option<String>,
    nick: Option<String>,
    reader: OwnedReadHalf,
    cipher: ChatStream,
    buffer: Vec<u8>,
}

/// Whether the connection goes on.
#[derive(PartialEq, Eq)]
enum Next {
    Go,
    End,
}

impl Session {
    /// Reads lines until the connection ends; the socket's half back.
    async fn run(mut self, mut rest: Vec<u8>) -> OwnedReadHalf {
        self.cipher.apply(&mut rest);
        self.buffer = rest;
        let limits = &self.shared.limits;
        let mut lines = Bucket::new(limits.chat_lines, limits.chat_lines * 2);
        while let Some(line) = self.line().await {
            self.shared.metrics.chat_lines.one();
            if !lines.take(1.0) {
                logging::refused(self.ip.into(), "chat connection", "line rate");
                break;
            }
            let Ok(line) = String::from_utf8(line) else { break };
            let (command, arguments) = line.split_once(' ').unwrap_or((&line, ""));
            if arguments.chars().any(|c| c < ' ') {
                break;
            }
            match self.command(command, arguments).await {
                Ok(Next::Go) => {}
                Ok(Next::End) | Err(_) => break,
            }
        }
        self.reader
    }

    async fn line(&mut self) -> Option<Vec<u8>> {
        let mut searched = 0;
        loop {
            if let Some(at) = self.buffer[searched..].windows(2).position(|pair| pair == b"\r\n") {
                let mut line: Vec<u8> = self.buffer.drain(..searched + at + 2).collect();
                line.truncate(line.len() - 2);
                return Some(line);
            }
            searched = self.buffer.len().saturating_sub(1);
            if self.buffer.len() > MAX_LINE {
                return None;
            }
            let quiet = Duration::from_secs(if self.nick.is_some() { 600 } else { 60 });
            let mut chunk = [0; 2048];
            let size = tokio::select! {
                read = timeout(quiet, self.reader.read(&mut chunk)) => read.ok()?.ok()?,
                () = self.out.closed() => return None,
            };
            if size == 0 {
                return None;
            }
            self.cipher.apply(&mut chunk[..size]);
            self.buffer.extend_from_slice(&chunk[..size]);
        }
    }

    async fn command(&mut self, command: &str, arguments: &str) -> Result<Next> {
        match command {
            "QUIT" => return Ok(Next::End),
            "LOGIN" if self.name.is_none() => return self.login(arguments).await,
            "USRIP" => {
                self.out.send(&format!(":s 302 * :u@{}", self.ip));
                return Ok(Next::Go);
            }
            "VERSION" if self.account == 0 && self.nick.is_none() => {
                self.version = Some(Version::parse(arguments).unwrap_or_default());
                return Ok(Next::Go);
            }
            "NICK" if self.nick.is_none() => return self.take_name(arguments).await,
            _ => {}
        }
        let Some(nick) = self.nick.clone() else { return Ok(Next::Go) };
        let hub = &self.shared.hub;
        match command {
            "JOIN" => return self.join(&nick, arguments).await,
            "MODE" => {
                let (room, mode) = arguments.split_once(' ').unwrap_or((arguments, ""));
                if let Some(password) = mode.strip_prefix("+k ") {
                    if (1..=MAX_PASSWORD).contains(&password.chars().count()) && !password.contains(' ') {
                        hub.set_password(self.id, room, Some(password));
                    }
                } else if mode.starts_with("-k ") {
                    hub.set_password(self.id, room, None);
                }
            }
            "SETCKEY" => {
                let mut parts = arguments.splitn(3, ' ');
                let (Some(room), Some(member), Some(value)) = (parts.next(), parts.next(), parts.next()) else {
                    return Ok(Next::End);
                };
                let flags = value.strip_prefix(":\\b_flags\\").unwrap_or(value);
                if is_flags(flags) {
                    hub.set_flags(self.id, room, member, flags);
                }
            }
            "KICK" => {
                let (room, member) = arguments.split_once(' ').unwrap_or((arguments, ""));
                if let Some(account) = hub.kick(self.id, room, member) {
                    let (hub, name) = (Arc::clone(&self.shared.hub), room.to_owned());
                    let ended = move |store: &mut Store| friends::removed(store, &hub, &name, account);
                    self.shared.db.call(ended).await?;
                    left(&self.shared, room, account).await;
                }
            }
            "PART" => {
                let Some(room) = arguments.split_whitespace().next() else { return Ok(Next::End) };
                if hub.part(self.id, room) && room != self.lobby {
                    left(&self.shared, room, self.account).await;
                }
            }
            "PRIVMSG" => {
                let (room, text) = arguments.split_once(" :").unwrap_or((arguments, ""));
                if text.chars().count() <= MAX_MESSAGE {
                    hub.message(self.id, room, text);
                }
            }
            "FRIENDS" | "FRIEND" | "INVITE" | "UNINVITE" | "ANSWER" | "PRESENCE" => {
                self.friends(&nick, command, arguments).await?;
            }
            _ => {}
        }
        Ok(Next::Go)
    }

    fn refuse_login(&self) -> Result<Next> {
        self.out.send(":s 464 * :Login failed");
        Ok(Next::End)
    }

    /// `LOGIN 1 * <ticket or digest> :<nick>@<title>`
    async fn login(&mut self, arguments: &str) -> Result<Next> {
        let parts: Vec<&str> = arguments.splitn(4, ' ').collect();
        let &[_, _, digest, identity] = parts.as_slice() else { return Ok(Next::End) };
        let mut identity = identity.chars();
        identity.next();
        let nick = identity.as_str().split('@').next().unwrap_or_default();
        if !rules::is_game_nick(nick) || !digest.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f')) {
            return Ok(Next::End);
        }
        let pass = match digest.len() {
            64 => {
                // A ticket from the encrypted account channel.
                let token = random::unhex(digest).and_then(|token| token.try_into().ok()).unwrap_or([0; 32]);
                match self.shared.signin.redeem(&token, &self.title) {
                    Some(pass) if pass.nick.eq_ignore_ascii_case(nick) => pass,
                    _ => return self.refuse_login(),
                }
            }
            32 => {
                // The original password digest is as good as the password: on a LAN only.
                if self.shared.internet {
                    logging::refused(self.ip.into(), "clear-text login", "only on a LAN");
                    return self.refuse_login();
                }
                let checked = self.shared.signin.check_digest(self.ip.into(), &self.title.realm, nick, digest).await?;
                match checked {
                    Ok(Account { id, nick, password_changed, .. }) => {
                        Pass { account: id, nick, password_changed, device: None, version: None }
                    }
                    Err(_) => return self.refuse_login(),
                }
            }
            _ => return Ok(Next::End),
        };
        // First known to the hub, then looked up: whoever ends the key or disables the account now reaches this
        // connection one way or the other.
        let (account, device) = (pass.account, pass.device);
        self.shared.hub.sign_in(self.id, account, device, self.out.clone());
        let valid = move |store: &mut Store| {
            let found = store.account(account)?;
            let same = found.is_some_and(|found| !found.disabled && found.password_changed == pass.password_changed);
            Ok(same && device.map_or(Ok(true), |device| store.has_device(&device))?)
        };
        if !self.shared.db.call(valid).await? {
            return self.refuse_login();
        }
        self.account = account;
        self.version = pass.version;
        self.name = Some(pass.nick);
        self.out.send(&format!(":s 707 * {account} {account}"));
        Ok(Next::Go)
    }

    /// The versions for a game that is too old by now: the newest and the oldest that may play. Whoever signed in
    /// before the deadline stays, and so do the rooms and games that are there.
    fn outdated(&self, what: &str) -> Option<String> {
        let (gate, now, version) = (&self.title.gate, clock::unix(), self.version?);
        let refused = gate.judge_version(Some(version), now).verdict == Verdict::Refused;
        refused.then(|| {
            let needed = gate.needed(now);
            log::info!("{what} refused for game version {version}: minimum {needed}");
            format!("{} {needed} :Update required", gate.latest().unwrap_or(needed).max(needed))
        })
    }

    async fn take_name(&mut self, nick: &str) -> Result<Next> {
        if !rules::is_game_nick(nick) {
            return Ok(Next::End);
        }
        if self.name.is_none() && self.title.guests.as_ref().is_some_and(|prefix| rules::is_guest(nick, prefix)) {
            if let Some(versions) = self.outdated("guest") {
                self.out.send(&format!(":s 465 * {versions}"));
                return Ok(Next::End);
            }
            let (realm, wanted) = (self.title.realm.clone(), nick.to_owned());
            if self.shared.db.call(move |store| store.find(&realm, &wanted)).await?.is_none() {
                self.name = Some(nick.into());
            }
        }
        if self.name.as_deref() != Some(nick) || !self.enter(nick).await {
            self.out.send(":s 433 * :Nickname in use");
            return Ok(Next::End);
        }
        self.nick = Some(nick.into());
        self.out.send(&format!(":s 001 {nick} :Welcome"));
        if self.account != 0
            && let Some(places) = self.title.party_places()
        {
            self.out.send(&format!(":s 005 {nick} PARTY={places} :Supported"));
        }
        if self.account != 0 {
            let (hub, account) = (Arc::clone(&self.shared.hub), self.account);
            self.shared.db.call(move |store| friends::moved(store, &hub, &[account])).await?;
        }
        Ok(Next::Go)
    }

    /// Takes the name in the hub. This device's own older connection makes room.
    async fn enter(&self, nick: &str) -> bool {
        let hub = &self.shared.hub;
        let mut tries = if hub.replace(self.id, &self.title.name) { 60 } else { 0 };
        loop {
            if hub.enter(self.id, &self.title, nick, self.account, self.version, self.out.clone()) {
                return true;
            }
            if tries == 0 {
                return false;
            }
            tries -= 1;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn join(&self, nick: &str, arguments: &str) -> Result<Next> {
        let (room, password) = arguments.split_once(' ').unwrap_or((arguments, ""));
        let staging = room != self.lobby;
        let known = !staging || room.strip_prefix(&self.lobby).is_some_and(|rest| self.title.module.room(rest));
        if !known || password.chars().count() > MAX_PASSWORD || password.contains(' ') {
            return Ok(Next::End);
        }
        if staging
            && !self.shared.hub.rooms_of(self.id).iter().any(|joined| joined == room)
            && let Some(versions) = self.outdated("room")
        {
            self.out.send(&format!(":s 465 {nick} {versions}"));
            return Ok(Next::Go);
        }
        let token = password.strip_prefix('~');
        if let Some(token) = token
            && !self.admitted(room, token).await?
        {
            self.out.send(&format!(":s 475 {nick} {room} :Invite expired"));
            return Ok(Next::Go);
        }
        let joined = self.shared.hub.join(self.id, room, password, token.is_some(), self.shared.limits.rooms);
        match joined {
            Err(JoinRefusal::InviteExpired) => self.out.send(&format!(":s 475 {nick} {room} :Invite expired")),
            Err(JoinRefusal::Uninvited) => self.out.send(&format!(":s 475 {nick} {room} :By invitation only")),
            Err(JoinRefusal::Full) => self.out.send(&format!(":s 471 {nick} {room} :Room full")),
            Err(JoinRefusal::WrongPassword) => {
                self.out.send(&format!(":s 475 {nick} {room} :Incorrect room password"));
            }
            Ok(()) if staging && (self.account != 0 || !self.shared.hub.accounts_in(room).is_empty()) => {
                let (hub, room, account) = (Arc::clone(&self.shared.hub), room.to_owned(), self.account);
                self.shared.db.call(move |store| friends::room_changed(store, &hub, &room, account)).await?;
            }
            Ok(()) => {}
        }
        Ok(Next::Go)
    }

    /// Whether an invite's token lets this account into the room.
    async fn admitted(&self, room: &str, token: &str) -> Result<bool> {
        let Some(token) = random::unhex(token).filter(|token| token.len() == 12) else { return Ok(false) };
        if self.account == 0 || !self.shared.hub.has_room(room) {
            return Ok(false);
        }
        let (account, room) = (self.account, room.to_owned());
        self.shared.db.call(move |store| store.invite_admits(&token, account, &room)).await
    }

    async fn friends(&self, nick: &str, command: &str, arguments: &str) -> Result<()> {
        let refuse = |status: FriendStatus| self.out.send(&format!(":s 822 {nick} {command} {} 0", status as u8));
        if self.account == 0 || !self.title.services.friends {
            refuse(FriendStatus::Denied); // guests have no friends list
            return Ok(());
        }
        let (hub, account) = (Arc::clone(&self.shared.hub), self.account);
        if command == "FRIENDS" {
            return self.shared.db.call(move |store| friends::push(store, &hub, account, friends::Send::Always)).await;
        }
        if !lock(&self.shared.friend_ops).take(account, 1.0) {
            refuse(FriendStatus::Limited);
            return Ok(());
        }
        let (connection, title, out) = (self.id, Arc::clone(&self.title), self.out.clone());
        let (nick, command, arguments) = (nick.to_owned(), command.to_owned(), arguments.to_owned());
        let seconds = self.shared.limits.invite_seconds;
        let job = move |store: &mut Store| {
            let caller = Caller { connection, title: &title, account };
            // The reply goes out here, right after the lists the command changed.
            if let Some(Reply { op, status, id }) =
                friends::command(store, &hub, &caller, &command, &arguments, seconds)?
            {
                out.send(&format!(":s 822 {nick} {op} {} {id}", status as u8));
            }
            Ok(())
        };
        self.shared.db.call(job).await
    }
}

/// `s` in the staging room, `r` ready, `v` in VR, `h` host, in this order.
fn is_flags(text: &str) -> bool {
    let Some(rest) = text.strip_prefix('s') else { return false };
    let rest = rest.strip_prefix('r').unwrap_or(rest);
    let rest = rest.strip_prefix('v').unwrap_or(rest);
    rest.is_empty() || rest == "h"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags() {
        assert!(["s", "sr", "sv", "srv", "srvh", "sh"].iter().all(|text| is_flags(text)));
        assert!(!["", "r", "shr", "svr", "ss", "shh"].iter().any(|text| is_flags(text)));
    }
}
