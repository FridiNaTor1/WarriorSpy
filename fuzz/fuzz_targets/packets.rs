// SPDX-License-Identifier: MIT
//! Every parser of the wire formats: any bytes, no panic, and what was read can be written again.
#![no_main]

use libfuzzer_sys::fuzz_target;
use warriorspy_proto::{channel, gamespy, natneg, qr2};

fuzz_target!(|data: &[u8]| {
    let _ = natneg::parse(data);
    let _ = natneg::kind(data);
    let _ = natneg::relay_frame_valid(&[7; 32], data);
    let _ = qr2::parse(data);
    let _ = qr2::parse_list_request(data);
    let _ = qr2::parse_ping(data);
    if let Some(message) = data.first_chunk() {
        let _ = qr2::parse_cookie_message(message);
    }
    if let Some((first, fields)) = channel::parse_message(data) {
        assert_eq!(channel::message(first, &fields), data);
    }
    if let Some((key, rest)) = data.split_first_chunk::<32>() {
        if let Some((_, mut keys)) = channel::accept(&[9; 32], &[5; 32], key) {
            let _ = keys.inbound.open(rest);
        }
        let _ = channel::connect(&[3; 32], &std::array::from_fn(|at| rest.get(at).copied().unwrap_or(0)), Some(key));
    }
    // The ciphers with any challenge, key and salt; the list cipher must come back to the same bytes.
    if let Some((seed, rest)) = data.split_first_chunk::<8>() {
        let (salt, rest) = rest.split_at(rest.len().min(20));
        let mut text = rest.to_vec();
        gamespy::ListCipher::new(seed, b"KEY", salt).encrypt(&mut text);
        gamespy::ListCipher::new(seed, b"KEY", salt).decrypt(&mut text);
        assert_eq!(text, rest);
        if !salt.is_empty() {
            gamespy::ChatStream::new(salt, b"KEY").apply(&mut text);
            let _ = gamespy::qr2_response(salt, b"KEY");
        }
    }
});
