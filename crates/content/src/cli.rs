// SPDX-License-Identifier: MIT
//! The command line.

use crate::blocks::{self, Subject};
use crate::disk::Disk;
use crate::settings::Settings;
use std::io::Write;
use std::net::{IpAddr, Ipv4Addr};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;
use warriorspy::cli::Arguments;
use warriorspy::core::ini::Ini;
use warriorspy::core::random::{hex, unhex};
use warriorspy::core::{clock, keyfile};
use warriorspy::update::run::{self, Product};
use warriorspy::{Error, Result, VERSION};
use warriorspy_client::{Channel, Endpoints};
use warriorspy_proto::content::{Description, Refusal, VERSION as PROTOCOL, kind};
use warriorspy_proto::seal;

const HELP: &str = "\
WarriorSpy content: passes maps, mods and models between the players of a room (docs/CONTENT.md)

  warriorspy-content run CONFIG              run the server
  warriorspy-content public-key CONFIG       print the key that goes into [content] of the main server
  warriorspy-content configure FILE --tickets HEX [options]
                                             write a new configuration; HEX: what the main server's
                                             `warriorspy public-key CONFIG --tickets` prints
      --bind IP          default 0.0.0.0; :: also takes IPv6
      --port PORT        default 29911
      --data FOLDER      default data
      --key FILE         default content.key, made at the first start
      --log FILE         a log file, rotated at 10 MiB, five kept
  warriorspy-content check CONFIG            whether the configuration can be used
  warriorspy-content healthcheck [HOST] [--config CONFIG] [--key HEX] [--quiet]
                                             whether the server answers (exit status 0)
  warriorspy-content admin CONFIG list       the rooms' packs: who offered them, and their files
  warriorspy-content admin CONFIG block HASH|ACCOUNT [REASON]
                                             a pack, a file or a piece that nobody may pass on (what is there of it is
                                             removed), or an account that may offer nothing
  warriorspy-content admin CONFIG unblock HASH|ACCOUNT
  warriorspy-content admin CONFIG blocked    what is blocked
  warriorspy-content admin CONFIG delete HASH|ACCOUNT
                                             remove a pack, a file, a piece or everything that an account offered; it
                                             may be offered again
  warriorspy-content update CONFIG [--now] [--check-only] [--restart] [--skip FOLDER]
                                             one pass of the self-update, as `warriorspy update`
  warriorspy-content version
";

/// How this program updates itself.
pub const PRODUCT: Product = Product {
    installer: "install-content.sh",
    service: "warriorspy-content.service",
    prefix: "/opt/warriorspy-content",
    data: "/var/lib/warriorspy-content",
    state: "/var/lib/warriorspy-content-update",
    titles: false,
};

pub fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match run(&arguments) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run(arguments: &[String]) -> Result<bool> {
    let Some((command, rest)) = arguments.split_first() else {
        eprint!("{HELP}");
        return Ok(false);
    };
    let parse = |with_value: &[&str], flags: &[&str]| Arguments::parse(rest, with_value, flags);
    let config = || -> Result<PathBuf> { Ok(parse(&[], &[])?.exactly::<1>()?[0].into()) };
    match command.as_str() {
        "run" => crate::server::run(&config()?).map(|()| true),
        "public-key" => {
            let settings = Settings::read(&Ini::read(&config()?)?)?;
            // Never made here: root's file would be none that the service's own user can read.
            let secret = keyfile::read(&settings.key)?;
            println!("{}", hex(&seal::public_key(&secret)));
            Ok(true)
        }
        "configure" => configure(&parse(&["tickets", "bind", "port", "data", "key", "log"], &[])?).map(|()| true),
        "check" => {
            let (path, ini) = (config()?, Ini::read(&config()?)?);
            Settings::read(&ini)?;
            run::check(&PRODUCT, &ini)?;
            println!("{}: good", path.display());
            Ok(true)
        }
        "healthcheck" => healthcheck(&parse(&["config", "key", "timeout"], &["quiet"])?),
        "admin" => admin(&parse(&[], &[])?).map(|()| true),
        "update" => {
            let arguments = parse(&["skip"], &["now", "check-only", "restart"])?;
            let [config] = arguments.exactly()?.map(PathBuf::from);
            if let Some(folder) = arguments.get("skip") {
                return run::skip(&PRODUCT, &config, Path::new(folder)).map(|()| true);
            }
            rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
            let options = run::Options {
                now: arguments.has("now"),
                restart: arguments.has("restart"),
                check_only: arguments.has("check-only"),
            };
            run::run(&PRODUCT, &config, options)
        }
        "version" | "--version" => {
            println!("warriorspy-content {VERSION}");
            Ok(true)
        }
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(true)
        }
        other => Err(Error::Config(format!("unknown command {other}; see warriorspy-content help"))),
    }
}

fn configure(arguments: &Arguments) -> Result<()> {
    let [output] = arguments.exactly()?;
    let text = |name: &str, usual: &str| arguments.get(name).unwrap_or(usual).to_owned();
    let mut out = format!(
        "[server]\nbind={}\nport={}\nkey={}\ndata={}\n",
        text("bind", "0.0.0.0"),
        arguments.number("port", Settings::PORT)?,
        text("key", "content.key"),
        text("data", "data")
    );
    if let Some(log) = arguments.get("log") {
        out += &format!("log={log}\nlog_bytes=10485760\nlog_files=5\n");
    }
    out += &format!(
        "\n# The main server's key for tickets: warriorspy public-key CONFIG --tickets\n[tickets]\nkey={}\n",
        text("tickets", "")
    );
    out += "\n# CONTENT.md lists them with their defaults\n[limits]\n";
    Settings::read(&Ini::parse(&out)?)?;
    let file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(output);
    let mut file = file.map_err(|error| Error::Config(format!("Cannot write {output}: {error}")))?;
    file.write_all(out.as_bytes())?;
    Ok(())
}

/// The whole way to a ticket check: the handshake shows the server's key, and a ticket that is none is refused.
fn healthcheck(arguments: &Arguments) -> Result<bool> {
    let settings = arguments.get("config").map(|path| Settings::read(&Ini::read(Path::new(path))?)).transpose()?;
    let (bind, port) = settings.as_ref().map_or((Ipv4Addr::LOCALHOST.into(), Settings::PORT), |s| (s.bind, s.port));
    let host = match (&arguments.words[..], bind) {
        ([host], _) => host.clone(),
        ([], IpAddr::V4(ip)) if !ip.is_unspecified() => ip.to_string(),
        ([], _) => "127.0.0.1".into(),
        _ => return Err(Error::Config("one host only; see warriorspy-content help".into())),
    };
    let addresses = std::net::ToSocketAddrs::to_socket_addrs(&(host.as_str(), port))?;
    let ip = addresses.filter_map(|address| if let IpAddr::V4(ip) = address.ip() { Some(ip) } else { None }).next();
    let ip = ip.ok_or_else(|| Error::Config(format!("{host}: no IPv4 address")))?;
    let key = arguments.get("key").map(|key| unhex(key).and_then(|key| <[u8; 32]>::try_from(key).ok()));
    let key = key.map(|key| key.ok_or_else(|| Error::Config("--key: 64 hexadecimal digits".into()))).transpose()?;
    let timeout = Duration::from_secs(arguments.number("timeout", 3)?);
    let ask = || -> std::io::Result<bool> {
        let mut channel = Channel::connect(&Endpoints { account: port, timeout, ..Endpoints::at(ip) }, key.as_ref())?;
        channel.send(&[kind::HELLO, PROTOCOL])?;
        let answer = channel.receive()?;
        Ok(answer.first() == Some(&kind::REFUSED) && answer.get(5) == Some(&(Refusal::Ticket as u8)))
    };
    let good = match ask() {
        Ok(good) => good,
        Err(error) => {
            eprintln!("{host}:{port}: {error}");
            false
        }
    };
    if !good || !arguments.has("quiet") {
        println!("{} content server ({host}:{port})", if good { "ok  " } else { "FAIL" });
    }
    Ok(good)
}

fn admin(arguments: &Arguments) -> Result<()> {
    let words: Vec<&str> = arguments.words.iter().map(String::as_str).collect();
    let [config, command, rest @ ..] = &words[..] else {
        return Err(Error::Config("admin CONFIG COMMAND; see warriorspy-content help".into()));
    };
    let settings = Settings::read(&Ini::read(Path::new(config))?)?;
    let blocked = settings.data.join("blocked");
    match (*command, rest) {
        ("list", []) => list(&settings),
        ("blocked", []) => {
            print!("{}", blocks::text(&blocked)?);
            Ok(())
        }
        ("block", [subject, reason @ ..]) => {
            let new = blocks::change(&blocked, Subject::parse(subject)?, Some(&reason.join(" ")))?;
            println!("{}", if new { "blocked; a running server removes it now" } else { "was blocked already" });
            Ok(())
        }
        ("unblock", [subject]) => {
            let known = blocks::change(&blocked, Subject::parse(subject)?, None)?;
            println!("{}", if known { "allowed again" } else { "was not blocked" });
            Ok(())
        }
        ("delete", [subject]) => order(&settings, Subject::parse(subject)?),
        _ => Err(Error::Config(format!("admin {command}: see warriorspy-content help"))),
    }
}

fn list(settings: &Settings) -> Result<()> {
    // Read only: `Disk::open` would clear away what a running server is writing.
    let disk = Disk::look(&settings.data);
    for (room, used, packs) in disk.rooms()? {
        println!("room {}, last used {}", hex(&room), clock::stamp(used));
        for (id, account) in packs {
            let known = disk.read_pack(&id).ok().and_then(|text| Description::decode(&text));
            let Some(known) = known else { continue };
            println!("  pack {} by account {account}: {} bytes", hex(&id), known.bytes());
            for file in known.files {
                println!("    {} {:>12} {}", hex(&file.hash), file.size, file.name);
            }
        }
    }
    Ok(())
}

/// Leaves an order for the running server and waits until it is done.
fn order(settings: &Settings, subject: Subject) -> Result<()> {
    let path = settings.data.join("orders").join(format!("{}-{}", clock::unix_millis(), std::process::id()));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o644).open(&path)?;
    writeln!(file, "delete {}", subject.line())?;
    drop(file);
    for _ in 0..50 {
        if !path.exists() {
            println!("deleted");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    println!("the server does not run; it deletes it at the next start");
    Ok(())
}
