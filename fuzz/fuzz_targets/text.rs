// SPDX-License-Identifier: MIT
//! The text parsers: web requests and forms, the configuration, versions, release lists, and what hosts say about
//! their games.
#![no_main]

use libfuzzer_sys::fuzz_target;
use warriorspy::core::ini::Ini;
use warriorspy::core::versions::Version;
use std::sync::OnceLock;
use warriorspy::titles::Titles;
use warriorspy::update::feed;
use warriorspy::web::http::{Head, escape, form, quote, unquote};

fn titles() -> &'static Titles {
    static TITLES: OnceLock<Titles> = OnceLock::new();
    let text = "[title:rerun]\nkey=x\n[title:fswps2pal]\nkey=x\n[title:fswth]\nkey=x\n[title:other]\nkey=x";
    TITLES.get_or_init(|| Titles::read(&Ini::parse(text).unwrap()).unwrap())
}

fuzz_target!(|data: &[u8]| {
    let _ = Head::parse(data).map(|head| {
        let _ = head.cookie("session");
        let _ = head.client("127.0.0.1".parse().unwrap(), true);
    });
    let _ = feed::releases(data);
    // A host's report: names and values. Only the host's name reaches the page as it is.
    let mut words = data.split(|&c| c == 0);
    let info = std::iter::from_fn(|| Some((words.next()?.to_vec(), words.next()?.to_vec()))).collect();
    for title in titles().iter() {
        let game = title.module.open_game(&info);
        assert!(!game.version.contains(|c: char| !c.is_ascii_digit() && c != '.'));
        assert!(![game.mode, game.place].concat().contains(['<', '&', '"']));
    }
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = form(text);
    if let Some(back) = form(&format!("name={}", quote(text))) {
        assert_eq!(back.get("name").map_or("", String::as_str), text);
    }
    assert_eq!(unquote(&quote(text)), text);
    let safe = escape(text);
    assert!(!safe.contains(['<', '>', '"', '\'']));
    if let Some(version) = Version::parse(text) {
        assert_eq!(Version::parse(&version.to_string()), Some(version));
    }
    if let Ok(ini) = Ini::parse(text) {
        for section in ini.sections() {
            let _ = section.number("a", 1);
            let _ = section.boolean("a", true);
            let _ = section.decimal("a", 0.5);
        }
    }
});
