// SPDX-License-Identifier: MIT
//! `warriorspy healthcheck`: whether every service answers.

use super::Arguments;
use crate::core::ini::Ini;
use crate::core::random;
use crate::server::Ports;
use crate::titles::{Services, Titles};
use crate::{Error, Result, web};
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::Path;
use std::time::Duration;
use warriorspy_client::{Channel, Endpoints};
use warriorspy_proto::natneg;

fn ask(server: &Endpoints, port: u16, packet: &[u8]) -> io::Result<Vec<u8>> {
    let socket: UdpSocket = server.udp(port)?;
    socket.send(packet)?;
    let mut answer = [0; 2048];
    let size = socket.recv(&mut answer)?;
    Ok(answer[..size].to_vec())
}

fn availability(server: &Endpoints, game: &str) -> io::Result<bool> {
    let packet = [&[9, 0, 0, 0, 0], game.as_bytes(), &[0]].concat();
    Ok(ask(server, server.master, &packet)? == warriorspy_proto::qr2::availability(true))
}

/// An INIT for a made-up cookie: acknowledged, then forgotten after two minutes.
fn negotiation(server: &Endpoints, game: &str) -> io::Result<bool> {
    let init = natneg::init(random::bytes(), 2, 0, None, game.as_bytes());
    let answer = ask(server, server.natneg, &init)?;
    Ok(natneg::kind(&answer) == Some(natneg::INIT_ACK) && answer.get(8..12) == init.get(8..12))
}

fn tcp(server: &Endpoints, port: u16) -> io::Result<TcpStream> {
    let stream = TcpStream::connect_timeout(&(server.ip, port).into(), server.timeout)?;
    stream.set_read_timeout(Some(server.timeout))?;
    stream.set_write_timeout(Some(server.timeout))?;
    Ok(stream)
}

fn chat(server: &Endpoints, game: &str) -> io::Result<bool> {
    let mut stream = tcp(server, server.chat)?;
    stream.write_all(format!("CRYPT des 1 {game}\r\n").as_bytes())?;
    let mut answer = [0; 7];
    stream.read_exact(&mut answer)?;
    Ok(answer == *b":s 705 ")
}

/// The website over plain HTTP, as its proxy reaches it.
fn website(url: &str, timeout: Duration) -> io::Result<bool> {
    let wrong = || io::Error::new(io::ErrorKind::InvalidInput, "not an http:// address");
    let (host, path) =
        url.strip_prefix("http://").map(|rest| rest.split_once('/').unwrap_or((rest, ""))).ok_or_else(wrong)?;
    let address = if host.contains(':') { host.to_owned() } else { format!("{host}:80") };
    let address = address.to_socket_addrs()?.next().ok_or_else(wrong)?;
    let mut stream = TcpStream::connect_timeout(&address, timeout)?;
    stream.set_read_timeout(Some(timeout))?;
    stream.write_all(format!("GET /{path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n").as_bytes())?;
    let mut answer = Vec::new();
    stream.take(1 << 20).read_to_end(&mut answer)?;
    let answer = String::from_utf8_lossy(&answer);
    Ok(answer.starts_with("HTTP/1.1 200 ") && answer.contains("WarriorSpy"))
}

/// What to ask, and for which title.
struct Plan {
    host: String,
    ports: Ports,
    /// A title for each service that needs one; `None` when no title uses it.
    listed: Option<String>,
    negotiating: Option<String>,
    chatting: Option<String>,
    web: Option<String>,
}

impl Plan {
    /// A server elsewhere, or one whose configuration is not at hand.
    fn default(game: &str) -> Result<Self> {
        let game = Some(game.to_owned());
        Ok(Self {
            host: "127.0.0.1".into(),
            ports: Ports::read(&Ini::default())?,
            listed: game.clone(),
            negotiating: game.clone(),
            chatting: game,
            web: None,
        })
    }

    /// Everything a server with this configuration should answer.
    fn configured(ini: &Ini) -> Result<Self> {
        let titles = Titles::read(ini)?;
        let using = |service: fn(&Services) -> bool| {
            titles.iter().find(|title| service(&title.services)).map(|title| title.name.clone())
        };
        let server = ini.section_or_empty("server");
        let host = match server.text("bind", "127.0.0.1") {
            "0.0.0.0" | "localhost" => "127.0.0.1",
            bind => bind,
        };
        let web = web::Settings::read(ini, true)?.map(|web| {
            let ip = if web.ip.is_unspecified() { Ipv4Addr::LOCALHOST.into() } else { web.ip };
            format!("http://{}/", SocketAddr::new(ip, web.port))
        });
        Ok(Self {
            host: host.into(),
            ports: Ports::read(ini)?,
            listed: Some(titles.first().name.clone()),
            negotiating: using(|services| services.nat),
            chatting: using(|services| services.chat),
            web,
        })
    }
}

pub fn run(arguments: &Arguments) -> Result<bool> {
    let mut plan = match arguments.get("config") {
        Some(path) => Plan::configured(&Ini::read(Path::new(path))?)?,
        None => Plan::default(arguments.get("game").unwrap_or(crate::titles::fsw::PAL))?,
    };
    match &arguments.words[..] {
        [] => {}
        [host] => plan.host.clone_from(host),
        _ => return Err(Error::Config("one host only; see warriorspy help".into())),
    }
    if let Some(url) = arguments.get("web") {
        plan.web = Some(url.to_owned()).filter(|url| !url.is_empty());
    }
    let unknown = || Error::Config(format!("{}: no IPv4 address", plan.host));
    let ip = (plan.host.as_str(), 0).to_socket_addrs()?.find_map(|address| match address.ip() {
        IpAddr::V4(ip) => Some(ip),
        IpAddr::V6(_) => None,
    });
    let seconds: f64 = arguments.number("timeout", 3.0)?;
    let timeout = Duration::try_from_secs_f64(seconds).ok().filter(|timeout| !timeout.is_zero());
    let timeout = timeout.ok_or_else(|| Error::Config(format!("--timeout {seconds}: not a time")))?;
    let ports = plan.ports;
    let server = Endpoints {
        local: Ipv4Addr::UNSPECIFIED,
        ip: ip.ok_or_else(unknown)?,
        master: ports.master,
        natneg: ports.natneg,
        account: ports.account,
        chat: ports.chat,
        list: ports.list,
        timeout,
    };
    let key = arguments.get("key").map(|key| random::unhex(key).and_then(|key| <[u8; 32]>::try_from(key).ok()));
    let key = key.map(|key| key.ok_or_else(|| Error::Config("--key: 64 hexadecimal digits".into()))).transpose()?;
    let mut checks = vec![
        (format!("master list (TCP {})", ports.list), tcp(&server, ports.list).map(|_| true)),
        (format!("account channel (TCP {})", ports.account), Channel::connect(&server, key.as_ref()).map(|_| true)),
    ];
    if let Some(game) = &plan.listed {
        checks.push((format!("availability (UDP {})", ports.master), availability(&server, game)));
    }
    if let Some(game) = &plan.negotiating {
        checks.push((format!("NAT negotiation (UDP {})", ports.natneg), negotiation(&server, game)));
    }
    if let Some(game) = &plan.chatting {
        checks.push((format!("Peer chat (TCP {})", ports.chat), chat(&server, game)));
    }
    if let Some(url) = &plan.web {
        checks.push((format!("website ({url})"), website(url, timeout)));
    }
    let mut healthy = true;
    for (name, result) in checks {
        let good = matches!(result, Ok(true));
        healthy &= good;
        if !good || !arguments.has("quiet") {
            println!("{} {name}", if good { "ok  " } else { "FAIL" });
        }
    }
    Ok(healthy)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asks_only_for_what_is_configured() {
        let text = "[server]\nbind=0.0.0.0\n[ports]\nchat=7000\n\
                    [title:saves]\nservices=accounts, cloud\n[title:game]\nkey=K\nservices=chat\n";
        let plan = Plan::configured(&Ini::parse(text).unwrap()).unwrap();
        assert_eq!((plan.host.as_str(), plan.ports.chat, plan.web.as_deref()), ("127.0.0.1", 7000, None));
        assert_eq!(plan.listed.as_deref(), Some("saves"));
        assert_eq!((plan.negotiating.as_deref(), plan.chatting.as_deref()), (None, Some("game")));
        let text = "[server]\nbind=192.168.1.5\n[games]\nfswps2pal=K\n[web]\nbind=0.0.0.0\nport=81\n";
        let plan = Plan::configured(&Ini::parse(text).unwrap()).unwrap();
        assert_eq!((plan.host.as_str(), plan.web.as_deref()), ("192.168.1.5", Some("http://127.0.0.1:81/")));
        assert_eq!(plan.negotiating.as_deref(), Some("fswps2pal"));
    }
}
