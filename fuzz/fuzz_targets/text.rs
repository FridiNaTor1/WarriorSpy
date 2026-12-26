// SPDX-License-Identifier: MIT
//! The text parsers: web requests and forms, the configuration, versions and release lists.
#![no_main]

use libfuzzer_sys::fuzz_target;
use warriorspy::core::ini::Ini;
use warriorspy::core::versions::Version;
use warriorspy::update::feed;
use warriorspy::web::http::{Head, escape, form, quote};

fuzz_target!(|data: &[u8]| {
    let _ = Head::parse(data).map(|head| {
        let _ = head.cookie("session");
        let _ = head.client("127.0.0.1".parse().unwrap(), true);
    });
    let _ = feed::releases(data);
    let Ok(text) = std::str::from_utf8(data) else { return };
    let _ = form(text);
    if let Some(back) = form(&format!("name={}", quote(text))) {
        assert_eq!(back.get("name").map_or("", String::as_str), text);
    }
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
