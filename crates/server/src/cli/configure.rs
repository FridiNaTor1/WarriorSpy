// SPDX-License-Identifier: MIT
//! `warriorspy configure`: a new configuration for a LAN or an internet server.

use super::Arguments;
use crate::core::ini::Ini;
use crate::titles::{Titles, fsw};
use crate::{Error, Result};
use std::fmt::Write as _;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;

/// The public protocol constant of the Full Spectrum Warrior port.
const FSW_KEY: &str = "WSFSW1";

pub fn run(arguments: &Arguments) -> Result<()> {
    let [output] = arguments.exactly()?;
    let internet = arguments.has("internet");
    let text = |name: &str, default: &'static str| arguments.get(name).unwrap_or(default).to_owned();
    let bind = text("bind", if internet { "0.0.0.0" } else { "127.0.0.1" });
    let (database, key) = (text("database", "accounts.sqlite3"), text("key", "account.key"));
    let port: u16 = arguments.number("web-port", 8090)?;
    let mut out = format!("[server]\nbind={bind}\ndatabase={database}\nkey={key}\n");
    if internet {
        out.push_str("allow=any\n");
    }
    if let Some(log) = arguments.get("log") {
        let _ = write!(out, "log={log}\nlog_bytes=10485760\nlog_files=5\n");
    }
    let _ = write!(out, "\n[games]\n{}={FSW_KEY}\n", fsw::PAL);
    if port != 0 && internet {
        let _ = write!(
            out,
            "\n[web]\nbind=127.0.0.1\nport={port}\nsecure=1\nproxy=1\n# origin=https://warriorspy.example.org\n"
        );
    } else if port != 0 {
        let _ = write!(out, "\n[web]\nbind={bind}\nport={port}\nsecure=0\n");
    }
    if internet {
        out.push_str("\n[limits]\n# DEPLOY.md lists them with their defaults\n");
    }
    Titles::read(&Ini::parse(&out)?)?;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(output);
    let mut file = file.map_err(|error| Error::Config(format!("Cannot write {output}: {error}")))?;
    file.write_all(out.as_bytes())?;
    Ok(())
}
