// SPDX-License-Identifier: MIT
//! `[where]`: services that are on another computer or port than the games know. A game asks once and goes there
//! ([`warriorspy_proto::channel::op::WHERE`]). An empty section means that everything is where it always was.

use crate::core::ini::Ini;
use crate::core::random;
use crate::{Error, Result};

/// What can have a place of its own.
const SERVICES: [&str; 7] = ["account", "chat", "list", "reports", "nat", "website", "content"];

/// The places, each as a game gets it: `SERVICE HOST PORT`, and for the account channel `key=` with its account key.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Places(Vec<String>);

/// Whether a text is a host's name or IPv4 address.
pub fn is_host(text: &str) -> bool {
    let label = |label: &str| {
        (1..=63).contains(&label.len())
            && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            && !label.starts_with('-')
            && !label.ends_with('-')
    };
    text.len() <= 150 && text.split('.').all(label)
}

impl Places {
    pub fn read(ini: &Ini) -> Result<Self> {
        let section = ini.section_or_empty("where");
        let place = |(service, value): (&str, &str)| {
            let wrong = |why: &str| Error::Config(format!("[where] {service}={value}: {why}"));
            if !SERVICES.contains(&service) {
                return Err(wrong(&format!("the services are {}", SERVICES.join(", "))));
            }
            let mut words = value.split_whitespace();
            let at = words.next().and_then(|word| word.rsplit_once(':'));
            let at = at.and_then(|(host, port)| Some((host, port.parse::<u16>().ok().filter(|&port| port > 0)?)));
            let Some((host, port)) = at.filter(|(host, _)| is_host(host)) else {
                return Err(wrong("expected HOST:PORT"));
            };
            let mut line = format!("{service} {} {port}", host.to_ascii_lowercase());
            if let Some(word) = words.next() {
                let key = word.strip_prefix("key=").and_then(random::unhex).filter(|key| key.len() == 32);
                if service != "account" || key.is_none() || words.next().is_some() {
                    return Err(wrong("only the account channel takes one more word, key= and 64 hexadecimal digits"));
                }
                line = format!("{line} {}", word.to_ascii_lowercase());
            }
            Ok(line)
        };
        Ok(Self(section.entries().map(place).collect::<Result<_>>()?))
    }

    pub fn lines(&self) -> impl Iterator<Item = &[u8]> {
        self.0.iter().map(String::as_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Result<Places> {
        Places::read(&Ini::parse(text).unwrap())
    }

    #[test]
    fn places() {
        assert_eq!(read("[server]\n").unwrap(), Places::default());
        let key = "Ab".repeat(32);
        let places =
            read(&format!("[where]\nchat=Chat.example.org:6667\naccount = a.example.org:1 key={key}\n")).unwrap();
        let expected =
            ["chat chat.example.org 6667".to_owned(), format!("account a.example.org 1 key={}", key.to_lowercase())];
        assert_eq!(places.0, expected);
    }

    #[test]
    fn mistakes_stop_the_start() {
        for line in [
            "chta=a.org:1",
            "chat=a.org",
            "chat=a.org:0",
            "chat=a.org:70000",
            "chat=:1",
            "chat=a..org:1",
            "chat=a b:1",
            "chat=-a.org:1",
            "chat=a.org:1 key=00",
            "account=a.org:1 key=zz",
            "account=a.org:1 other",
        ] {
            assert!(matches!(read(&format!("[where]\n{line}\n")), Err(Error::Config(_))), "{line}");
        }
    }
}
