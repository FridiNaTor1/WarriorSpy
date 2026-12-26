// SPDX-License-Identifier: MIT
//! The server's memory while one kind of request comes many times: `key` (sign in with a device key), `read` a board,
//! `give` a result, `hello` (a connection without a request). For a server whose limits are raised.
//!
//! ```text
//! cargo run --release -p warriorspy-client --example growth -- 127.0.0.1 TITLE PID KIND REQUESTS THREADS
//! ```

#![allow(clippy::unwrap_used)] // a tool for tests
use std::net::Ipv4Addr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Instant;
use warriorspy_client::{Channel, Endpoints, Reply};
use warriorspy_proto::channel::op;

fn memory(pid: &str) -> u64 {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let line = status.lines().find(|line| line.starts_with("VmRSS")).unwrap();
    line.split_whitespace().nth(1).unwrap().parse().unwrap()
}

fn main() {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [ip, title, pid, kind, requests, threads] = &words[..] else {
        eprintln!("growth SERVER_IP TITLE PID KIND REQUESTS THREADS");
        std::process::exit(2);
    };
    let (requests, threads): (usize, usize) = (requests.parse().unwrap(), threads.parse().unwrap());
    let mut server = Endpoints::at(ip.parse().unwrap());
    if let Some(port) =
        std::env::var("FSW_WARRIORSPY_PORTS").ok().and_then(|ports| ports.split(',').nth(2)?.parse().ok())
    {
        server.account = port;
    }
    let title = title.as_bytes();
    // From many of the computer's own addresses: one has 28 000 ports, and each rests a minute after a connection.
    let turns = AtomicU8::new(0);
    let connect = || {
        let local = Ipv4Addr::new(127, 77, 1, turns.fetch_add(1, Ordering::Relaxed) % 200 + 1);
        Channel::connect(&Endpoints { local, ..server }, None).unwrap()
    };
    let ask = |op: u8, fields: &[&[u8]]| -> Reply { connect().request(op, fields).unwrap() };
    // An account hands in fifty results at most, as many as the server's own limit lets it in an hour.
    let accounts = if kind == "give" { threads.max(requests / 50) } else { threads };
    let keys: Vec<Vec<u8>> = (0..accounts)
        .map(|number| {
            let nick = format!("G{}x{number}", std::process::id());
            ask(op::CREATE, &[title, nick.as_bytes(), b"GROW12345"]);
            ask(op::KEY, &[title, nick.as_bytes(), b"GROW12345", b"0.5.0", b"x", b"y"]).fields[3].clone()
        })
        .collect();
    let one = |thread: usize, turn: usize| {
        let key = keys[(turn * threads + thread) % keys.len()].as_slice();
        let mut id = [0; 16];
        id[..8].copy_from_slice(&(turn as u64).to_be_bytes());
        id[8..].copy_from_slice(&(std::process::id() as u64 * 1000 + thread as u64).to_be_bytes());
        let reply = match kind.as_str() {
            "hello" => return drop(connect()),
            "key" => ask(op::LOGIN, &[title, b"", key, b"0.5.0", b"x"]),
            "read" => ask(op::BOARD_READ, &[title, b"", key, b"0.5.0", b"12", b"rank", b"", b"100"]),
            _ => {
                let columns = format!("{} 1", turn * 7 % 1001);
                ask(
                    op::BOARD_RESULT,
                    &[title, b"", key, b"0.5.0", b"x", &id, b"12", columns.as_bytes(), b"1", b"60", b"m", &id, b""],
                )
            }
        };
        assert_eq!(reply.status, 0);
    };
    let start = Instant::now();
    print!("{kind}: {} kB", memory(pid));
    for part in 0..10 {
        std::thread::scope(|scope| {
            for thread in 0..threads {
                let each = requests / threads / 10;
                scope.spawn(move || (0..each).for_each(|turn| one(thread, part * each + turn)));
            }
        });
        print!(", {}", memory(pid));
    }
    println!("; {:.0} requests/s", requests as f64 / start.elapsed().as_secs_f64());
}
