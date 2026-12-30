// SPDX-License-Identifier: MIT
//! Tickets for the content server (operation 19): the way from the accounts to a program that knows none.
//!
//! The content server passes maps and mods between the players of a room and may be on another machine. This server
//! says who is in which room: it signs a ticket that counts for some minutes, and the content server checks it with
//! the public key in its configuration. No secret is shared and neither asks the other anything.

use crate::core::clock;
use crate::core::ini::Ini;
use crate::core::places::is_host;
use crate::core::random;
use crate::lock;
use crate::server::Shared;
use crate::services::account_channel::{Refused, proof, title};
use crate::{Error, Result};
use std::net::Ipv4Addr;
use std::sync::Arc;
use warriorspy_proto::channel::Status;
use warriorspy_proto::content::{Ticket, TicketKey, grant, server_name};

/// Who of a title's room may offer packs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Offers {
    /// The room's host.
    Host,
    /// Everybody in the room.
    Members,
}

impl Offers {
    /// `content =` of a title: none unless it says so.
    pub fn parse(text: &str) -> Option<Option<Self>> {
        Some(match text {
            "" | "0" | "no" | "off" => None,
            "host" => Some(Self::Host),
            "members" => Some(Self::Members),
            _ => return None,
        })
    }
}

/// `[content]`: where the content server is and what a ticket allows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub host: String,
    pub port: u16,
    /// The content server's public key.
    pub key: [u8; 32],
    pub ticket_seconds: u64,
    pub pack_bytes: u64,
    pub day_up: u64,
    pub day_down: u64,
}

impl Settings {
    pub fn read(ini: &Ini) -> Result<Option<Self>> {
        let Some(section) = ini.section("content") else { return Ok(None) };
        let server = section.text("server", "");
        if server.is_empty() {
            return Ok(None);
        }
        let wrong = |what: &str| Error::Config(format!("[content] {what}"));
        let place = server.rsplit_once(':').and_then(|(host, port)| Some((host, port.parse().ok()?)));
        let (host, port) = place
            .filter(|(host, port)| is_host(host) && *port > 0)
            .ok_or_else(|| wrong(&format!("server={server}: expected HOST:PORT")))?;
        let key = random::unhex(section.text("key", "")).and_then(|key| key.try_into().ok());
        let key =
            key.ok_or_else(|| wrong("key: the 64 hexadecimal digits that warriorspy-content public-key prints"))?;
        let number = |name: &str, usual: i64| {
            let value = section.number(name, usual)?;
            u64::try_from(value).map_err(|_| wrong(&format!("{name}={value}: not below 0")))
        };
        Ok(Some(Self {
            host: host.to_ascii_lowercase(),
            port,
            key,
            ticket_seconds: number("ticket_seconds", 900)?.clamp(60, 86_400),
            pack_bytes: number("pack_bytes", 2 << 30)?,
            day_up: number("day_up", 8 << 30)?,
            day_down: number("day_down", 32 << 30)?,
        }))
    }
}

/// Answers `title, name, password, room`; `room` with or without the title in front.
pub async fn answer(shared: &Arc<Shared>, ip: Ipv4Addr, fields: &[&[u8]]) -> std::result::Result<Vec<u8>, Refused> {
    let refuse = |status| Err(Ok(status));
    let &[name, nick, secret, room] = fields else { return refuse(Status::BadRequest) };
    let title = title(shared, name, |title| title.services.chat && title.content.is_some());
    let (Some(title), Some(settings)) = (title, &shared.content) else { return refuse(Status::Disabled) };
    let Some(offers) = title.content else { return refuse(Status::Disabled) };
    let Some(proof) = proof(nick, secret) else { return refuse(Status::BadRequest) };
    let Ok(room) = std::str::from_utf8(room) else { return refuse(Status::BadRequest) };
    let checked = shared.signin.prove(ip.into(), &title.realm, proof, false).await.map_err(Err)?;
    let account = checked.map_err(Ok)?.account.id;
    if !lock(&shared.activity_ops).take(account, 1.0) {
        return refuse(Status::Limited);
    }
    let room = if room.starts_with('#') { room.to_owned() } else { format!("{}!{room}", title.lobby()) };
    // The same answer for a room that is not there and one that the player is not in.
    let Some(place) = shared.hub.place_in(account, &title.name, &room) else { return refuse(Status::Empty) };
    let now = clock::unix().unsigned_abs();
    let ticket = Ticket {
        server: server_name(&settings.key),
        issued: now,
        expires: now + settings.ticket_seconds,
        account: account.unsigned_abs(),
        room: place.number,
        offers: place.host || offers == Offers::Members,
        hosts: place.host,
        pack_bytes: title.content_bytes.unwrap_or(settings.pack_bytes),
        day_up: settings.day_up,
        day_down: settings.day_down,
        title: title.name.clone(),
    };
    shared.metrics.content_tickets.one();
    let ticket = TicketKey::new(&shared.secret).sign(&ticket);
    Ok(grant(&settings.host, settings.port, &settings.key, &ticket, settings.ticket_seconds))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Option<Settings>> {
        Settings::read(&Ini::parse(text).unwrap())
    }

    #[test]
    fn settings() {
        assert_eq!(read("[server]\n").unwrap(), None);
        assert_eq!(read("[content]\n").unwrap(), None);
        let key = "0a".repeat(32);
        let good = read(&format!("[content]\nserver=Files.example.org:29911\nkey={key}\nday_up=5\n")).unwrap().unwrap();
        assert_eq!((good.host.as_str(), good.port, good.key), ("files.example.org", 29911, [10; 32]));
        assert_eq!((good.ticket_seconds, good.day_up, good.day_down), (900, 5, 32 << 30));
        for wrong in [
            "server=files.example.org\nkey=K",
            "server=files.example.org:0\nkey=K",
            "server=a b:1\nkey=K",
            "server=files.example.org:1",
            "server=files.example.org:1\nkey=00",
            "server=files.example.org:1\nkey=K\nday_up=-1",
        ] {
            assert!(read(&format!("[content]\n{}\n", wrong.replace('K', &key))).is_err(), "{wrong}");
        }
        assert_eq!(Offers::parse("host"), Some(Some(Offers::Host)));
        assert_eq!((Offers::parse("0"), Offers::parse("all")), (Some(None), None));
    }
}
