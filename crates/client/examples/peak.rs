// SPDX-License-Identifier: MIT
//! What the server needs at its worst: many sign-ins with a password in the same moment, and as many of the largest
//! saves as it takes at once. The server's limits per address and per hour must be raised for it.
//!
//! ```text
//! cargo run --release -p warriorspy-client --example peak -- 127.0.0.1 TITLE PID SIGN_INS SAVES BYTES
//! ```

#![allow(clippy::unwrap_used)] // a tool for tests
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use warriorspy_client::{Channel, Endpoints};
use warriorspy_proto::channel::op;

const PASSWORD: &[u8] = b"PEAK12345";

fn memory(pid: &str) -> String {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    status.lines().filter(|line| line.starts_with("VmRSS") || line.starts_with("VmHWM")).collect::<Vec<_>>().join(", ")
}

/// Bytes that cannot be packed.
fn noise(size: usize, mut state: u64) -> Vec<u8> {
    let next = |_| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state as u8
    };
    (0..size).map(next).collect()
}

fn save(server: &Endpoints, title: &str, number: usize, size: usize) -> io::Result<u8> {
    let nick = format!("Peak{number}");
    let data = noise(size, number as u64 + 1);
    let (size, sha) = (size.to_string(), Sha256::digest(&data));
    let mut channel = Channel::connect(server, None)?;
    let head: [&[u8]; 9] =
        [title.as_bytes(), nick.as_bytes(), PASSWORD, size.as_bytes(), &sha, b"Linux", b"9.0.0", b"Peak", b"5"];
    let status = channel.request(op::CLOUD_UPLOAD, &head)?.status;
    if status != 0 {
        return Ok(status);
    }
    for chunk in data.chunks(60_000) {
        channel.send(chunk)?;
    }
    Ok(channel.reply()?.status)
}

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [ip, title, pid, sign_ins, saves, bytes] = &words[..] else {
        eprintln!("peak SERVER_IP TITLE PID SIGN_INS SAVES BYTES");
        std::process::exit(2);
    };
    let number = |text: &String| text.parse::<usize>().unwrap();
    let ports = std::env::var("FSW_WARRIORSPY_PORTS").unwrap_or_default();
    let ports: Vec<u16> = ports.split(',').filter_map(|port| port.parse().ok()).collect();
    let server = Endpoints { timeout: Duration::from_secs(600), ..Endpoints::at(ip.parse().unwrap()) };
    let server = match ports[..] {
        [master, natneg, account, chat, list, ..] => Endpoints { master, natneg, account, chat, list, ..server },
        _ => server,
    };
    println!("before: {}", memory(pid));
    let results = Mutex::new(BTreeMap::<String, u64>::new());
    let count = |what: &str, result: io::Result<u8>| {
        let name = result.map_or_else(|error| format!("{what}: {error}"), |status| format!("{what}: status {status}"));
        *results.lock().unwrap().entry(name).or_default() += 1;
    };
    let from =
        |number: usize| Endpoints { local: [127, 77, (number / 200) as u8, (number % 200 + 1) as u8].into(), ..server };
    // A name that does not exist costs the server nothing.
    for n in 0..number(saves).max(1) {
        let nick = format!("Peak{n}");
        let fields: [&[u8]; 3] = [title.as_bytes(), nick.as_bytes(), PASSWORD];
        Channel::connect(&from(n), None).unwrap().request(op::CREATE, &fields).unwrap();
    }
    let begin = Instant::now();
    std::thread::scope(|scope| {
        let (count, from) = (&count, &from);
        for n in 0..number(saves) {
            scope.spawn(move || count("save", save(&from(n), title, n, number(bytes))));
        }
        for n in 0..number(sign_ins) {
            scope.spawn(move || {
                let nick = format!("Peak{}", n % number(saves).max(1));
                let ask = || {
                    Channel::connect(&from(n), None)?.request(op::LOGIN, &[title.as_bytes(), nick.as_bytes(), PASSWORD])
                };
                count("sign-in", ask().map(|reply| reply.status));
            });
        }
    });
    println!("after {:.0} s: {}", begin.elapsed().as_secs_f64(), memory(pid));
    for (what, times) in results.lock().unwrap().iter() {
        println!("  {times:5} {what}");
    }
}
