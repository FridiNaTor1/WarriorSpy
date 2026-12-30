// SPDX-License-Identifier: MIT
//! The content server: its formats, and two players of one room who send it whatever they like after a good ticket.
//! The input is a list of `player and shape, length, bytes`; the shapes give the fuzzer right hashes, tickets and
//! pieces for free. Everything goes over a real connection, because the server's loops are what is tested.
#![no_main]

use libfuzzer_sys::fuzz_target;
use std::net::Ipv4Addr;
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::runtime::Runtime;
use tokio::sync::watch;
use warriorspy::core::clock;
use warriorspy::core::ini::Ini;
use warriorspy_content::server::Shared;
use warriorspy_content::settings::Settings;
use warriorspy_content::{depot, link};
use warriorspy_proto::channel::{self, HELLO, Keys};
use warriorspy_proto::content::{self, Description, File, PART, PIECE, Reader, Ticket, TicketKey, kind};

const MAIN: [u8; 32] = [7; 32];
const SIZES: [usize; 3] = [PIECE + 5, 1, 0];

struct Fixed {
    runtime: Runtime,
    shared: Arc<Shared>,
    key: [u8; 32],
    listener: TcpListener,
    files: Vec<Vec<u8>>,
    pack: Vec<u8>,
    _folder: tempfile::TempDir,
}

fn fixed() -> &'static Fixed {
    static FIXED: OnceLock<Fixed> = OnceLock::new();
    FIXED.get_or_init(|| {
        let folder = tempfile::tempdir().unwrap();
        let at = |name: &str| folder.path().join(name).display().to_string();
        let tickets: String = TicketKey::new(&MAIN).public().iter().map(|byte| format!("{byte:02x}")).collect();
        let ini = format!(
            "[server]\nkey={}\ndata={}\n[tickets]\nkey={tickets}\n[limits]\nhandshakes_per_ip=1000000000\ndisk_free=1\n\
             day_up=1000000000000000\nday_down=1000000000000000\naccount_up=0\naccount_down=0\ntotal_up=0\ntotal_down=0\n",
            at("content.key"),
            at("data")
        );
        let settings = Settings::read(&Ini::parse(&ini).unwrap()).unwrap();
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let shared = Arc::new(Shared::new(settings).unwrap());
        let files: Vec<Vec<u8>> = SIZES.iter().map(|&size| (0..size).map(|at| (at / 1000) as u8).collect()).collect();
        let pack = Description {
            files: files
                .iter()
                .enumerate()
                .map(|(at, bytes)| File { name: format!("a/{at}"), size: bytes.len() as u64, hash: content::hash(bytes) })
                .collect(),
            pieces: files.iter().flat_map(|bytes| bytes.chunks(PIECE)).map(content::hash).collect(),
        };
        let listener = runtime.block_on(TcpListener::bind((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let key = warriorspy_proto::seal::public_key(&shared.secret);
        Fixed { runtime, shared, key, listener, files, pack: pack.encode(), _folder: folder }
    })
}

fn ticket(account: u64, room: u8, flags: u8) -> Vec<u8> {
    let now = clock::unix().unsigned_abs();
    TicketKey::new(&MAIN).sign(&Ticket {
        server: content::server_name(&fixed().key),
        issued: now,
        expires: now + 900,
        account,
        room: [room; 16],
        offers: flags & 1 == 0,
        hosts: flags & 2 != 0,
        pack_bytes: 1 << 30,
        day_up: u64::MAX,
        day_down: u64::MAX,
        title: "game".into(),
    })
}

/// A description and the server's answers to it are of no size that was not in it.
fn formats(data: &[u8]) {
    if let Some(pack) = Description::decode(data) {
        assert_eq!(pack.encode(), data);
        let sizes = pack.sizes();
        assert_eq!((sizes.len(), sizes.iter().map(|&size| u64::from(size)).sum()), (pack.pieces.len(), pack.bytes()));
        assert_eq!(pack.pieces_in(pack.files.len() - 1).end, pack.pieces.len());
        assert!(sizes.iter().all(|&size| (1..=PIECE as u32).contains(&size)));
    }
    let _ = Ticket::open(data, &[TicketKey::new(&MAIN).public(), [0; 32], [0xff; 32]]);
}

/// The messages of one step; `true`: the server's next answers are waited for.
fn step(shape: u8, bytes: &[u8]) -> (Vec<Vec<u8>>, bool) {
    let fixed = fixed();
    let mut read = Reader(bytes);
    let number = u32::from(read.u8().unwrap_or(1) % 4).to_be_bytes();
    let at = u32::from(read.u8().unwrap_or(0));
    let announce = |text: &[u8]| {
        let size = (text.len() as u32).to_be_bytes();
        let mut out = vec![content::message(kind::OFFER, &[&number, &content::hash(text), &size])];
        out.extend(text.chunks(PART).map(|part| content::message(kind::TEXT, &[&number, part])));
        out
    };
    match shape % 9 {
        0 => (vec![content::message(bytes.first().copied().unwrap_or(0), &[bytes.get(1..).unwrap_or(&[])])], false),
        1 => (announce(&fixed.pack), true),
        2 => (announce(read.0), true),
        3 => (vec![content::message(kind::NEED, &[&number, &content::hash(&fixed.pack)])], true),
        4 => {
            let pieces = fixed.files.iter().flat_map(|bytes| bytes.chunks(PIECE));
            let mut piece = pieces.clone().nth(at as usize % 3).unwrap_or(&[]).to_vec();
            if let (Some(wrong), Some(byte)) = (read.u8(), piece.first_mut()) {
                *byte ^= wrong;
            }
            let part = |(index, part): (usize, &[u8])| {
                let place = (index * PART) as u32;
                content::message(kind::PIECE, &[&number, &(at % 3).to_be_bytes(), &place.to_be_bytes(), part])
            };
            (piece.chunks(PART).enumerate().map(part).collect(), false)
        }
        5 => (vec![content::message(kind::ASK, &[&number, &at.to_be_bytes(), &(at / 2).to_be_bytes()])], true),
        6 => (
            vec![content::message(kind::TICKET, &[&ticket(1 + u64::from(at & 1), 1 + (at as u8 >> 7), at as u8 >> 1)])],
            false,
        ),
        7 => (vec![content::message(kind::WITHDRAW, &[&number, &content::hash(&fixed.pack)])], true),
        _ => (
            vec![content::message(kind::DONE, &[&number]), content::message(kind::SPEED, &[&0u64.to_be_bytes()])],
            false,
        ),
    }
}

/// Plays one player's steps; returns when the server has answered all of it or has ended the connection.
async fn play(account: u64, stream: TcpStream, steps: &[(u8, &[u8])]) {
    let (mut reader, mut writer) = stream.into_split();
    let secret = [account as u8; 32];
    writer.write_all(&[&channel::MAGIC[..], &warriorspy_proto::seal::public_key(&secret)].concat()).await.unwrap();
    let mut hello = [0; HELLO];
    reader.read_exact(&mut hello).await.unwrap();
    let Ok((_, Keys { mut inbound, mut outbound })) = channel::connect(&secret, &hello, Some(&fixed().key)) else {
        panic!("no channel")
    };
    let (pongs, mut heard) = watch::channel(0u32);
    let reading = async move {
        let mut size = [0; 2];
        while reader.read_exact(&mut size).await.is_ok() {
            let mut sealed = vec![0; u16::from_be_bytes(size).into()];
            if reader.read_exact(&mut sealed).await.is_err() {
                break;
            }
            let plain = inbound.open(&sealed).expect("the server's records are whole and in order");
            assert!(plain[0] & 0x80 != 0 || matches!(plain[0], kind::TEXT | kind::PIECE), "{plain:?}");
            if plain[0] == kind::PONG {
                pongs.send_modify(|count| *count += 1);
            }
        }
        drop(pongs);
    };
    let writing = async move {
        let mut asked = 0;
        let hello = content::message(kind::HELLO, &[&[content::VERSION], &ticket(account, 1, account as u8 - 1)]);
        let mut send = async |message: &[u8]| {
            message.len() <= content::MAX_MESSAGE && writer.write_all(&outbound.seal(message)).await.is_ok()
        };
        send(&hello).await;
        let last: (Vec<Vec<u8>>, bool) = (Vec::new(), true);
        for (messages, wait) in steps.iter().map(|(shape, bytes)| step(*shape, bytes)).chain([last]) {
            for message in messages {
                if !send(&message).await {
                    return;
                }
            }
            if wait {
                asked += 1;
                if !send(&content::message(kind::PING, &[b"?"])).await
                    || heard.wait_for(|&pongs| pongs >= asked).await.is_err()
                {
                    return;
                }
            }
        }
    };
    // The writer's end closes that half of the connection; the server then closes the other.
    tokio::join!(reading, writing);
}

fuzz_target!(|data: &[u8]| {
    formats(data);
    let (mut rest, mut steps) = (Reader(data), [Vec::new(), Vec::new()]);
    while let (Some(first), Some(length)) = (rest.u8(), rest.u8()) {
        let bytes = rest.take(length.into()).unwrap_or(rest.0);
        steps[usize::from(first >> 7)].push((first & 0x7f, bytes));
        if steps[0].len() + steps[1].len() > 24 {
            break;
        }
    }
    if steps[0].is_empty() && steps[1].is_empty() {
        return;
    }
    let fixed = fixed();
    fixed.runtime.block_on(async {
        let mut servers = Vec::new();
        let mut players = Vec::new();
        for _ in 0..2 {
            let address = fixed.listener.local_addr().unwrap();
            let (stream, accepted) = tokio::join!(TcpStream::connect(address), fixed.listener.accept());
            let (stream, (accepted, from)) = (stream.unwrap(), accepted.unwrap());
            for end in [&stream, &accepted] {
                end.set_nodelay(true).unwrap(); // as the server does; otherwise each step waits 40 ms
            }
            players.push(stream);
            servers.push(tokio::spawn(async move {
                let _ = link::serve(&fixed.shared, accepted, from.ip()).await;
            }));
        }
        let (guest, host) = (players.pop().unwrap(), players.pop().unwrap());
        let both = async {
            tokio::join!(play(1, host, &steps[0]), play(2, guest, &steps[1]));
            for server in servers {
                server.await.expect("the server does not crash");
            }
        };
        tokio::time::timeout(Duration::from_secs(20), both).await.expect("the server answers");
    });
    // As if everybody had left long ago: the next input finds an empty server.
    let depot: &depot::Depot = &fixed.shared.depot;
    depot.forget_account(1, clock::unix());
    depot.forget_account(2, clock::unix());
    assert_eq!(depot.counts().packs, 0);
});
