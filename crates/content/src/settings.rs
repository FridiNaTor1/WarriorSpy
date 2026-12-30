// SPDX-License-Identifier: MIT
//! The content server's configuration file.

use std::net::IpAddr;
use std::path::PathBuf;
use warriorspy::core::ini::{Ini, Section};
use warriorspy::core::random;
use warriorspy::{Error, Result};

macro_rules! limits {
    ($($(#[doc = $doc:literal])* $name:ident = $default:expr,)*) => {
        /// Every key of `[limits]`. Speeds are bytes per second, 0 means none is set.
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
    /// Bytes of pieces on the disk.
    disk_bytes = 21_474_836_480,
    /// Bytes of the disk that stay free, whatever else uses it.
    disk_free = 3_221_225_472,
    /// Days a piece stays that no room uses.
    keep_days = 14,
    /// Hours a room's packs stay for it after the last connection of one of its players.
    room_hours = 12,
    /// Bytes of a file.
    file_bytes = 1_073_741_824,
    /// Bytes of a pack.
    pack_bytes = 2_147_483_648,
    /// Files of a pack.
    pack_files = 4096,
    /// Packs of a room at the same time.
    room_packs = 64,
    /// Bytes of a room's packs together.
    room_bytes = 4_294_967_296,
    /// Bytes of the packs that an account has offered, in all rooms together.
    account_bytes = 8_589_934_592,
    /// Bytes an account sends in a day (UTC).
    day_up = 8_589_934_592,
    /// Bytes an account gets in a day (UTC).
    day_down = 34_359_738_368,
    /// Connections in all.
    connections = 2000,
    /// Connections from one address.
    connections_per_ip = 40,
    /// Connections of one account.
    connections_per_account = 4,
    /// Handshakes a second from one address (burst 5x).
    handshakes_per_ip = 10,
    /// Speed of one account, from it and to it.
    account_up = 25_000_000,
    account_down = 25_000_000,
    /// Speed of everybody together; the players take turns.
    total_up = 60_000_000,
    total_down = 100_000_000,
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub bind: IpAddr,
    pub port: u16,
    pub key: PathBuf,
    pub data: PathBuf,
    pub status_seconds: u64,
    /// Where the updater reads how busy the server is.
    pub status_file: Option<PathBuf>,
    /// The main servers whose tickets count.
    pub tickets: Vec<[u8; 32]>,
    pub limits: Limits,
    pub metrics: Option<(IpAddr, u16)>,
}

fn address(section: &Section, key: &str, usual: &str) -> Result<IpAddr> {
    let text = section.text(key, usual);
    text.parse().map_err(|_| Error::Config(format!("[{}] {key}={text}: not an IP address", section.name)))
}

fn port(section: &Section, usual: u16) -> Result<u16> {
    let value = section.number("port", usual.into())?;
    let port = u16::try_from(value).ok().filter(|&port| port > 0);
    port.ok_or_else(|| Error::Config(format!("[{}] port={value}: not a port", section.name)))
}

impl Settings {
    /// The port of a content server unless its configuration says otherwise.
    pub const PORT: u16 = 29_911;

    pub fn read(ini: &Ini) -> Result<Self> {
        let server = ini.section("server").ok_or_else(|| Error::Config("There is no [server] section.".into()))?;
        let keys = ini.section_or_empty("tickets").text("key", "").to_owned();
        let keys = keys.split_whitespace().map(|key| random::unhex(key).and_then(|key| key.try_into().ok()));
        let tickets = keys.collect::<Option<Vec<[u8; 32]>>>().filter(|keys| !keys.is_empty()).ok_or_else(|| {
            Error::Config("[tickets] key: the 64 digits that `warriorspy public-key CONFIG --tickets` prints".into())
        })?;
        let metrics = ini.section("metrics");
        let place = |section| Result::Ok((address(section, "bind", "127.0.0.1")?, port(section, 9106)?));
        let metrics = metrics.map(place).transpose()?;
        let private = |ip: &IpAddr| ip.is_loopback() || matches!(ip, IpAddr::V4(ip) if ip.is_private());
        if metrics.is_some_and(|(ip, _)| !private(&ip)) {
            return Err(Error::Config("[metrics] bind: use a loopback or private address".into()));
        }
        let status = ini.section_or_empty("update").text("status_file", "").to_owned();
        Ok(Self {
            bind: address(server, "bind", "0.0.0.0")?,
            port: port(server, Self::PORT)?,
            key: server.text("key", "content.key").into(),
            data: server.text("data", "data").into(),
            status_seconds: server.number("status_seconds", 600)?.max(1).unsigned_abs(),
            status_file: (!status.is_empty()).then(|| status.into()),
            tickets,
            limits: Limits::read(ini)?,
            metrics,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_configuration() {
        let read = |text: &str| Settings::read(&Ini::parse(text).unwrap());
        let key = "0b".repeat(32);
        let good = read(&format!("[server]\nbind=::\n[tickets]\nkey={key} {key}\n[limits]\nkeep_days=3\n")).unwrap();
        assert_eq!((good.port, good.tickets.len(), good.limits.keep_days), (29_911, 2, 3));
        assert_eq!((good.limits.room_hours, good.metrics), (12, None));
        for wrong in [
            "[tickets]\nkey=K",
            "[server]\n",
            "[server]\n[tickets]\nkey=K 00",
            "[server]\nport=0\n[tickets]\nkey=K",
            "[server]\nbind=x\n[tickets]\nkey=K",
            "[server]\n[tickets]\nkey=K\n[metrics]\nbind=0.0.0.0",
            "[server]\n[tickets]\nkey=K\n[limits]\nkeep_days=x",
        ] {
            assert!(read(&wrong.replace('K', &key)).is_err(), "{wrong}");
        }
    }
}
