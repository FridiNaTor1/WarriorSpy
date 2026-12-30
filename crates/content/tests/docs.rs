// SPDX-License-Identifier: MIT
//! CONTENT.md says what the code does.
#![allow(clippy::unwrap_used)]

use warriorspy::core::ini::Ini;
use warriorspy_content::settings::{Limits, Settings};
use warriorspy_proto::content::{MAX_ASKED, MAX_MESSAGE, PART, PIECE, Refusal, kind};

const TEXT: &str = include_str!("../../../docs/CONTENT.md");

#[test]
fn limits() {
    for (name, value) in Limits::DEFAULTS {
        assert!(TEXT.contains(&format!("| `{name}` | {value} |")), "`{name}` | {value}");
    }
}

#[test]
fn messages() {
    let kinds = [
        (kind::HELLO, "hello"),
        (kind::TICKET, "ticket"),
        (kind::OFFER, "offer"),
        (kind::WITHDRAW, "withdraw"),
        (kind::NEED, "need"),
        (kind::ASK, "ask"),
        (kind::DONE, "done"),
        (kind::SPEED, "speed"),
        (kind::PING, "ping"),
        (kind::FORGET, "forget"),
        (kind::TEXT, "text"),
        (kind::PIECE, "piece"),
        (kind::WELCOME, "welcome"),
        (kind::WANT, "want"),
        (kind::STORED, "stored"),
        (kind::PACK, "pack"),
        (kind::REFUSED, "refused"),
        (kind::PONG, "pong"),
    ];
    for (number, name) in kinds {
        assert!(TEXT.contains(&format!("| `{number:02x}` {name} |")), "{name}");
    }
    let reasons = [
        (Refusal::BadRequest, "bad request"),
        (Refusal::Ticket, "the ticket does not count"),
        (Refusal::NotAllowed, "the ticket does not allow it"),
        (Refusal::TooLarge, "too large"),
        (Refusal::Full, "full"),
        (Refusal::Limited, "today's allowance"),
        (Refusal::Blocked, "blocked"),
        (Refusal::Gone, "the pack was taken back"),
        (Refusal::Damaged, "what came does not have its hash"),
    ];
    for (why, name) in reasons {
        assert!(TEXT.contains(&format!("\n| {} | {name}", why as u8)), "{name}");
    }
    for number in [MAX_MESSAGE, PART, MAX_ASKED] {
        assert!(TEXT.contains(&number.to_string()), "{number}");
    }
    assert_eq!(PIECE, 256 * 1024);
}

#[test]
fn the_example_can_be_used() {
    let ini = Ini::parse(include_str!("../../../deploy/content.example.ini")).unwrap();
    assert_eq!(Settings::read(&ini).unwrap().port, Settings::PORT);
}
