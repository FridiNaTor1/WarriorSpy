// SPDX-License-Identifier: MIT
//! The documents say what the code does: the limits in DEPLOY.md, the numbers and the examples in PROTOCOL.md.
#![allow(clippy::unwrap_used)]

use warriorspy::core::limits::Limits;
use warriorspy::core::random::hex;
use warriorspy::services::boards::digest;
use warriorspy::services::cloud::MAX_DESCRIPTION;
use warriorspy_proto::channel::{self, op};
use warriorspy_proto::gamespy::{ChatStream, ListCipher, qr2_response};
use warriorspy_proto::{natneg, seal};

const PROTOCOL: &str = include_str!("../../../docs/PROTOCOL.md");
const DEPLOY: &str = include_str!("../../../docs/DEPLOY.md");

#[test]
fn limits_in_deploy() {
    for (name, value) in Limits::DEFAULTS {
        assert!(DEPLOY.contains(&format!("| `{name}` | {value} |")), "DEPLOY.md: `{name}` | {value}");
    }
}

/// The examples at the end of PROTOCOL.md, computed.
fn examples() -> Vec<(&'static str, String)> {
    let (server, ephemeral, client, host) = ([7; 32], [8; 32], [9; 32], [10; 32]);
    let sent = channel::client_hello(&client);
    let (hello, mut at_server) = channel::accept(&server, &ephemeral, sent[4..].try_into().unwrap()).unwrap();
    let (_, mut at_client) = channel::connect(&client, &hello, None).ok().unwrap();
    let request = channel::message(op::LOGIN, &[b"mygame", b"Ada", b"SECRET99", b"1.4.2", b"Linux"]);

    let mut chat = b"USRIP\r\n".to_vec();
    ChatStream::new(b"0123456789abcdef", b"MYGAME1").apply(&mut chat);
    let mut list = b"WarriorSpy".to_vec();
    ListCipher::new(&[1, 2, 3, 4, 5, 6, 7, 8], b"MYGAME1", &[0x55; 20]).encrypt(&mut list);

    // The players' part of a relay frame, as the document describes it.
    let token = [0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18];
    let shared = seal::x25519(&client, &seal::public_key(&host)).unwrap();
    let keys = seal::hkdf64(&shared, &token, &[b"WarriorSpy relay mygame".as_slice(), &[1, 2, 3, 4]].concat());
    let mut nonce = seal::record_nonce(1);
    nonce[0] = 0; // the guest
    let empty = natneg::relay_frame(token, 0, 1, &[0; 32], b"");
    let sealed = seal::seal(keys[32..].try_into().unwrap(), &nonce, b"hello", &empty[..natneg::RELAY_HEADER]);
    let relay = natneg::relay_frame(token, 0, 1, &[0x22; 32], &sealed);

    vec![
        ("@client_hello", hex(&sent)),
        ("@server_hello", hex(&hello)),
        ("@request", hex(&request)),
        ("@request_record", hex(&at_client.outbound.seal(&request))),
        ("@reply_record", hex(&at_server.outbound.seal(&[2]))),
        ("@chat", hex(&chat)),
        ("@response", String::from_utf8(qr2_response(b"1a2b3cC0A80102D903", b"MYGAME1")).unwrap()),
        ("@list", hex(&list)),
        ("@relay", hex(&relay)),
        ("@digest", hex(&digest(&[7; 16], b"12", b"850 1 0", b"1 0 3"))),
    ]
}

#[test]
fn examples_in_protocol() {
    // Long lines are folded in the document.
    let unfolded: String = PROTOCOL.split_whitespace().collect();
    let wrong: Vec<_> = examples().into_iter().filter(|(_, value)| !unfolded.contains(value.as_str())).collect();
    assert!(wrong.is_empty(), "PROTOCOL.md: {wrong:#?}");
}

#[test]
fn numbers_in_protocol() {
    use channel::Status::*;
    let statuses = [
        (Ok, "OK"),
        (BadRequest, "bad request"),
        (Denied, "denied"),
        (Taken, "taken"),
        (Limited, "limited"),
        (Full, "full"),
        (Disabled, "disabled"),
        (TooLarge, "too large"),
        (Empty, "empty"),
        (Suspended, "suspended"),
        (UpdateRequired, "update required"),
        (Implausible, "implausible"),
        (NotCounted, "not counted"),
        (Changed, "changed"),
    ];
    for (status, name) in statuses {
        assert!(PROTOCOL.contains(&format!("\n| {} | {name} |", status as u8)), "{name}");
    }
    let operations = [
        (op::CREATE, "create"),
        (op::LOGIN, "sign in"),
        (op::CLOUD_INFO, "info"),
        (op::CLOUD_UPLOAD, "upload"),
        (op::CLOUD_DOWNLOAD, "download"),
        (op::CLOUD_DELETE, "delete"),
        (op::NEWS, "news"),
        (op::KEY, "sign in and get a key"),
        (op::END_KEY, "give a key back"),
        (op::WHERE, "where"),
        (op::BOARD_RESULT, "hand in a result"),
        (op::BOARD_READ, "read a board"),
        (op::PLAYING, "playing"),
        (op::ACHIEVEMENTS, "achievements"),
        (op::PLAYER, "player"),
        (op::FRIENDS, "friends"),
        (op::PRIVACY, "privacy"),
        (op::AVATAR, "avatar"),
        (op::CONTENT, "ticket"),
        (op::CLOUD_LIST, "saves"),
        (op::SCORE, "hand in a score"),
        (op::SCORES, "read scores"),
    ];
    for (number, name) in operations {
        assert!(PROTOCOL.contains(&format!("\n| {number} {name} |")), "{name}");
    }
    assert!(PROTOCOL.contains(&format!("\nOperation {}, fields after the title: name, password, what", op::MANAGE)));
    assert!(PROTOCOL.contains(&format!("in up to {MAX_DESCRIPTION} bytes")));
    assert!(PROTOCOL.contains(&format!("at most {} bytes of plaintext", channel::MAX_REQUEST - seal::TAG)));
    assert!(PROTOCOL.contains(&format!("at most\n{} bytes each", channel::CLOUD_CHUNK)));
    assert!(PROTOCOL.contains(&format!("0 to {} bytes", natneg::RELAY_LIMIT)));
}
