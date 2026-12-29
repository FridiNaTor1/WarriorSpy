// SPDX-License-Identifier: MIT
//! Players for a look at the website of a private server: some that play, and hosts of open games. It ends when
//! standard input does.
//!
//! ```text
//! cargo run -p warriorspy-client --example demo -- SERVER register|play HOSTS
//! ```
//! The ports are those of `FSW_WARRIORSPY_PORTS`; the titles' keys are below.

use std::io::{self, Read};
use std::net::UdpSocket;
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use warriorspy_client::activity::{Doing, Record, Secret};
use warriorspy_client::{Channel, Chat, Endpoints, host};
use warriorspy_proto::channel::op;

const PASSWORD: &str = "DEMO2026";
const RERUN: (&str, &str) = ("rerun", "RERUN1");
const WARRIOR: (&str, &str) = ("fswps2pal", "FSW1");
const HAMMERS: (&str, &str) = ("fswth", "FSW2");
const PEOPLE: [&str; 9] = ["Morgan", "Sunny", "Kestrel", "Pixel", "Juniper", "Otter", "Badger77", "Comet", "Grump"];

const MODES: [&str; 3] = ["race", "smacks", "flags"];
const ARENAS: [&str; 6] =
    ["dw_DS2_Arena", "cf_JG2_Arena", "dw_TR1_Arena", "dw_SP2_arena", "rh_ds4_arena", "cf_JG3_Arena"];

struct Demo {
    server: Endpoints,
    online: Vec<Chat>,
    hosts: Vec<(UdpSocket, [u8; 4])>,
}

fn racer(number: usize) -> String {
    format!("Racer{number:03}")
}

impl Demo {
    fn ask(&self, op: u8, title: &str, nick: &str, more: &[&str]) -> io::Result<Vec<Vec<u8>>> {
        let fields: Vec<&[u8]> =
            [&[title, nick, PASSWORD], more].concat().iter().map(|field| field.as_bytes()).collect();
        let reply = Channel::connect(&self.server, None)?.request(op, &fields)?;
        if reply.status != 0 {
            return Err(io::Error::other(format!("{nick}: status {} {}", reply.status, reply.text(0))));
        }
        Ok(reply.fields)
    }

    /// Signs a player in to a title, as a game does.
    fn plays(&mut self, (title, key): (&str, &str), nick: &str, then: &[&str]) -> io::Result<()> {
        let ticket = self.ask(op::LOGIN, title, nick, &[])?.swap_remove(2);
        let mut chat = Chat::connect(&self.server, title, key.as_bytes())?;
        chat.sign_in(nick, &ticket)?;
        for line in then {
            chat.send(line)?;
        }
        self.online.push(chat);
        Ok(())
    }

    fn reports(&self, nick: &str, doing: Doing, mode: &str, place: &str) -> io::Result<()> {
        let fields = self.ask(op::KEY, RERUN.0, nick, &["0.1.0", "linux", "Linux PC"])?;
        let key: [u8; 32] = fields[3][..].try_into().map_err(io::Error::other)?;
        Channel::connect(&self.server, None)?.playing(RERUN.0, &key, doing, mode, place).map(drop)
    }

    fn hosts(&mut self, (title, key): (&str, &str), values: &[(&str, &str)]) -> io::Result<()> {
        let socket = self.server.udp(self.server.master)?;
        let instance = (self.hosts.len() as u32 + 1).to_be_bytes();
        host(&socket, key.as_bytes(), instance, &[&[("gamename", title)], values].concat())?;
        self.hosts.push((socket, instance));
        Ok(())
    }

    fn earned(&self, nick: &str, most: u8) -> io::Result<()> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_secs().cast_signed();
        let mut records: Vec<Record> = (1..most)
            .map(|number| Record { number, earned: now - i64::from(number) * 400_000, progress: 1000 })
            .collect();
        records.push(Record { number: 0, earned: 0, progress: 17 });
        records.push(Record { number: 13, earned: 0, progress: 12 });
        let secret = Secret::Password(nick, PASSWORD.as_bytes());
        Channel::connect(&self.server, None)?.achievements(RERUN.0, secret, &records).map(drop)
    }

    fn play(&mut self, hosts: usize) -> io::Result<()> {
        self.earned("Morgan", 7)?;
        self.earned("Sunny", 10)?;
        for (nick, audience) in [("Sunny", "everybody"), ("Otter", "nobody")] {
            let secret = Secret::Password(nick, PASSWORD.as_bytes());
            Channel::connect(&self.server, None)?.privacy(RERUN.0, secret, Some(audience))?;
        }
        if hosts == 0 {
            return Ok(());
        }
        self.plays(RERUN, "Sunny", &["JOIN #GSP!rerun!room0 "])?;
        self.reports("Sunny", Doing::Match, "race", "dw_DS2_Arena")?;
        self.plays(RERUN, "Kestrel", &["JOIN #GSP!rerun!room1 "])?;
        self.reports("Kestrel", Doing::Lobby, "smacks", "dw_TR1_Arena")?;
        // The released games tell the level's checksum: Chapter1_1.
        self.plays(WARRIOR, "Pixel", &["JOIN #GSP!fswps2pal!M12345678M ", "PRESENCE 1 3019589611 0 1"])?;
        self.plays(HAMMERS, "Badger77", &["JOIN #GSP!fswth!M12345678M "])?;
        let level = "-1275377685,0,1,0,Pixel,pv=2,go=6,cv=9";
        self.hosts(WARRIOR, &[("hostname", "Pixel"), ("numplayers", "1"), ("maxplayers", "2"), ("mapname", level)])?;
        // Checksums of the levels: BR_bridge.
        self.hosts(HAMMERS, &[("hostname", "Badger77"), ("mapname", "-180353960,0,0,0,1f;ab12;3;8;21;Badger77")])?;
        for number in 0..hosts {
            let name = match number {
                0 => "Sunny".into(),
                1 => "Kestrel".into(),
                _ => racer(number),
            };
            if number > 1 {
                self.plays(RERUN, &name, &[&format!("JOIN #GSP!rerun!room{number} ")])?;
            }
            let flag = |set: bool| if set { "1" } else { "0" };
            let (players, places) = (1 + number * 7 % 9, [10, 16, 32, 64][number % 4]);
            let values = [
                ("hostname", &name[..]),
                ("version", "0.1.0+ab12cd34"),
                ("gametype", MODES[number % 3]),
                ("mapname", ARENAS[number % 6]),
                ("rules", ["", "", "overdrive", "xbox"][number % 4]),
                ("content", if number % 4 == 3 { "xbox" } else { "" }),
                ("numplayers", &players.to_string()),
                ("maxplayers", &places.to_string()),
                ("computers", "1"),
                ("bots", &7_usize.saturating_sub(players).to_string()),
                ("running", flag(number % 3 == 0)),
                ("password", flag(number % 5 == 4)),
                ("private", flag(number % 11 == 7)),
            ];
            self.hosts(RERUN, &values)?;
        }
        Ok(())
    }

    /// Keeps the games on the list until nobody looks any more.
    fn wait(&self, end: &Receiver<()>) -> io::Result<()> {
        while end.recv_timeout(Duration::from_secs(20)) == Err(RecvTimeoutError::Timeout) {
            for (socket, instance) in &self.hosts {
                socket.send(&[&[8], &instance[..]].concat())?;
            }
        }
        Ok(())
    }
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let [_, server, what, hosts] = &args[..] else { return Err(io::ErrorKind::InvalidInput.into()) };
    let mut server = Endpoints::at(server.parse().map_err(io::Error::other)?);
    let ports = std::env::var("FSW_WARRIORSPY_PORTS").map_err(io::Error::other)?;
    let ports: Vec<u16> = ports.split(',').filter_map(|port| port.parse().ok()).collect();
    [server.master, server.natneg, server.account, server.chat, server.list] =
        ports.try_into().map_err(|_| io::ErrorKind::InvalidInput)?;
    let hosts: usize = hosts.parse().map_err(io::Error::other)?;
    let mut demo = Demo { server, online: Vec::new(), hosts: Vec::new() };
    if what == "register" {
        for nick in PEOPLE.map(Into::into).into_iter().chain((2..hosts).map(racer)) {
            demo.ask(op::CREATE, RERUN.0, &nick, &[])?;
        }
        return Ok(());
    }
    demo.play(hosts)?;
    println!("ready");
    let (over, end) = channel();
    std::thread::spawn(move || {
        _ = io::stdin().read_to_end(&mut Vec::new());
        drop(over);
    });
    demo.wait(&end)
}
