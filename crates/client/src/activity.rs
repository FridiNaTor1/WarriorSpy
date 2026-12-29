// SPDX-License-Identifier: MIT
//! What a player does, plays and has earned, from the game's side: requests of the account channel. Each takes a
//! connection of its own ([`Channel::connect`]).

use crate::{Channel, Reply};
use std::io;
use warriorspy_proto::channel::{Status, op};

/// How a game signs in: a name and password, or a device key.
#[derive(Clone, Copy)]
pub enum Secret<'a> {
    Password(&'a str, &'a [u8]),
    Key(&'a [u8; 32]),
}

impl Secret<'_> {
    fn fields(&self) -> [&[u8]; 2] {
        match self {
            Self::Password(name, password) => [name.as_bytes(), password],
            Self::Key(key) => [b"", &key[..]],
        }
    }
}

/// What the player does now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Doing {
    /// The game ends.
    Stopped = 0,
    Menus = 1,
    Lobby = 2,
    Match = 3,
}

/// One achievement of a player.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub number: u8,
    /// Unix time, 0 when it is not earned yet.
    pub earned: i64,
    pub progress: u32,
}

impl Record {
    pub fn encode(self) -> [u8; 13] {
        let mut out = [0; 13];
        out[0] = self.number;
        out[1..9].copy_from_slice(&self.earned.to_be_bytes());
        out[9..].copy_from_slice(&self.progress.to_be_bytes());
        out
    }

    fn decode(bytes: &[u8; 13]) -> Self {
        let &[number, a, b, c, d, e, f, g, h, i, j, k, l] = bytes;
        Self {
            number,
            earned: i64::from_be_bytes([a, b, c, d, e, f, g, h]),
            progress: u32::from_be_bytes([i, j, k, l]),
        }
    }
}

/// A player as the server shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Card {
    pub account: i64,
    pub name: String,
    /// `offline`, `menus`, `lobby`, `match`, or `hidden`: then nothing follows.
    pub state: String,
    /// The title it plays now, and its name for people.
    pub title: String,
    pub label: String,
    pub mode: String,
    pub place: String,
    /// Seconds since that game began.
    pub since: u64,
    /// Seconds played in the asking title, and when last (Unix time).
    pub played: u64,
    pub last: i64,
    /// Achievements earned in the asking title.
    pub earned: u32,
}

/// The fields of a [`Card`].
pub const CARD: usize = 11;

fn card(fields: &[Vec<u8>]) -> Card {
    let text = |at: usize| fields.get(at).map(|field| String::from_utf8_lossy(field).into_owned()).unwrap_or_default();
    Card {
        account: text(0).parse().unwrap_or(0),
        name: text(1),
        state: text(2),
        title: text(3),
        label: text(4),
        mode: text(5),
        place: text(6),
        since: text(7).parse().unwrap_or(0),
        played: text(8).parse().unwrap_or(0),
        last: text(9).parse().unwrap_or(0),
        earned: text(10).parse().unwrap_or(0),
    }
}

fn records(fields: &[Vec<u8>]) -> Vec<Record> {
    fields.iter().flat_map(|field| field.as_chunks().0.iter().map(Record::decode)).collect()
}

/// The fields of a good answer; the server's status as an error otherwise.
fn good(reply: Reply) -> io::Result<Vec<Vec<u8>>> {
    if reply.status == Status::Ok as u8 {
        return Ok(reply.fields);
    }
    let kind = match reply.status {
        2 => io::ErrorKind::PermissionDenied,
        4 => io::ErrorKind::ResourceBusy,
        8 => io::ErrorKind::NotFound,
        _ => io::ErrorKind::Other,
    };
    Err(io::Error::new(kind, format!("the server refused with status {}", reply.status)))
}

impl Channel {
    fn ask(&mut self, op: u8, title: &str, secret: Secret<'_>, own: &[&[u8]]) -> io::Result<Vec<Vec<u8>>> {
        let [name, secret] = secret.fields();
        good(self.request(op, &[&[title.as_bytes(), name, secret], own].concat())?)
    }

    /// Says what the player does: at every change and then as often as the answer says (in seconds).
    pub fn playing(&mut self, title: &str, key: &[u8; 32], doing: Doing, mode: &str, place: &str) -> io::Result<u64> {
        let state = [b'0' + doing as u8];
        let answer = self.ask(op::PLAYING, title, Secret::Key(key), &[&state, mode.as_bytes(), place.as_bytes()])?;
        let seconds = answer.first().and_then(|field| std::str::from_utf8(field).ok()?.parse().ok());
        Ok(seconds.unwrap_or(60))
    }

    /// The player's achievements after adding a machine's (at most 19 at once; none: only reads).
    pub fn achievements(&mut self, title: &str, secret: Secret<'_>, add: &[Record]) -> io::Result<Vec<Record>> {
        let add: Vec<u8> = add.iter().flat_map(|record| record.encode()).collect();
        let own: &[&[u8]] = if add.is_empty() { &[] } else { &[&add] };
        Ok(records(&self.ask(op::ACHIEVEMENTS, title, secret, own)?))
    }

    /// One player and its achievements in the title; `None`: oneself.
    pub fn player(&mut self, title: &str, secret: Secret<'_>, account: Option<i64>) -> io::Result<(Card, Vec<Record>)> {
        let account = account.map(|account| account.to_string()).unwrap_or_default();
        let answer = self.ask(op::PLAYER, title, secret, &[account.as_bytes()])?;
        let (own, rest) = answer.split_at(answer.len().min(CARD));
        Ok((card(own), records(rest)))
    }

    /// Some friends, who plays now first, from the place `from` (0: the first) on, and how many there are in all.
    pub fn friends(&mut self, title: &str, secret: Secret<'_>, from: usize) -> io::Result<(usize, Vec<Card>)> {
        let answer = self.ask(op::FRIENDS, title, secret, &[from.to_string().as_bytes()])?;
        let Some((all, cards)) = answer.split_first() else { return Ok((0, Vec::new())) };
        let all = std::str::from_utf8(all).ok().and_then(|all| all.parse().ok()).unwrap_or(0);
        Ok((all, cards.as_chunks::<CARD>().0.iter().map(|own| card(own)).collect()))
    }

    /// Who may see what the player plays: `friends`, `everybody` or `nobody`. `None` only asks.
    pub fn privacy(&mut self, title: &str, secret: Secret<'_>, set: Option<&str>) -> io::Result<String> {
        let own = set.map(str::as_bytes);
        let answer = self.ask(op::PRIVACY, title, secret, own.as_slice())?;
        Ok(answer.first().map(|field| String::from_utf8_lossy(field).into_owned()).unwrap_or_default())
    }

    /// The number of the picture the player chose in this title (`None` only asks), and the accounts on the friends
    /// list that have another than 1.
    pub fn avatar(&mut self, title: &str, secret: Secret<'_>, set: Option<u8>) -> io::Result<(u8, Vec<(i64, u8)>)> {
        let own = set.map(|number| number.to_string());
        let own = own.as_ref().map(|number| number.as_bytes());
        let answer = self.ask(op::AVATAR, title, secret, own.as_slice())?;
        let Some((own, others)) = answer.split_first() else { return Ok((1, Vec::new())) };
        let own = std::str::from_utf8(own).ok().and_then(|own| own.parse().ok()).unwrap_or(1);
        let other =
            |&[a, b, c, d, e, f, g, h, avatar]: &[u8; 9]| (i64::from_be_bytes([a, b, c, d, e, f, g, h]), avatar);
        Ok((own, others.iter().flat_map(|field| field.as_chunks().0.iter().map(other)).collect()))
    }
}
