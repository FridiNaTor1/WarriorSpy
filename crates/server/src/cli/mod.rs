// SPDX-License-Identifier: MIT
//! The command line. One program holds the server and everything around it.

mod accounts;
pub mod check;
mod configure;
mod database;
mod health;

use crate::core::ini::Ini;
use crate::core::{keyfile, random};
use crate::titles::Titles;
use crate::update::{release, run};
use crate::{Error, Result, VERSION, server};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use warriorspy_proto::content::TicketKey;

const HELP: &str = "\
WarriorSpy: accounts, friends, lobbies, game lists, NAT negotiation, relay and cross-save for game ports

  warriorspy run CONFIG                      run the server
  warriorspy public-key CONFIG [--tickets]   print the account key the clients pin; --tickets: the key by which a content
                                             server knows this server's tickets
  warriorspy configure FILE [options]        write a new configuration
      --bind IP          listen here (default 127.0.0.1; with --internet 0.0.0.0)
      --internet         accept players from any address (default: loopback and private networks)
      --database FILE    default accounts.sqlite3
      --key FILE         default account.key, made at the first start
      --log FILE         a log file, rotated at 10 MiB, five kept
      --web-port PORT    default 8090; 0: no website
  warriorspy admin CONFIG create NICK        a new account; the password is asked for (or one line of stdin)
  warriorspy admin CONFIG password NICK      a new password, asked for the same way
  warriorspy admin CONFIG grant|revoke NICK  give or take the admin flag
  warriorspy admin CONFIG list               the admins
  warriorspy admin CONFIG news [--set]       print the news message, or set it from one line of stdin
      --title NAME       the accounts or the news of this title (default: the website's)
  warriorspy healthcheck [HOST] [options]    whether every service answers (exit status 0)
      --config CONFIG    ask for what this configuration serves, where it serves it
      --game NAME        the title to ask for without one (default fswps2pal)
      --timeout SECONDS  default 3
      --web URL          also the website, for example http://127.0.0.1:8090/
      --key HEX          the account key the server must show
      --quiet            print only what fails
  warriorspy check CONFIG                    whether the configuration can be used, and lines that should go
  warriorspy db check CONFIG|FILE            the same, then read the whole database and report; changes nothing
  warriorspy db migrate CONFIG|FILE [--dry-run]
                                             bring a database of the first server up to date; the dry run does it
                                             to a copy and compares every row
  warriorspy db downgrade CONFIG|FILE [--dry-run] [--force]
                                             remove what only this server uses, for going back
  warriorspy db backup CONFIG|FILE COPY      a consistent copy, also while the server runs
  warriorspy update CONFIG [--now] [--check-only]
                                             one pass of the self-update; --now waits for nobody, and tells a pass
                                             that waits already to go on
  warriorspy update CONFIG --restart [--now] a planned restart: waits for the games as an update does
  warriorspy update CONFIG --skip FOLDER     never install the release in FOLDER again
  warriorspy release build VERSION OUTDIR --bin ARCH=FILE --bin content-ARCH=FILE ...
                                             [--sources DIR] [--commit SHA]
      --urgent           servers install it without waiting for games over the relay
  warriorspy release sign ARCHIVE            with WARRIORSPY_SIGNING_KEY or WARRIORSPY_SIGNING_KEY_FILE
  warriorspy release verify ARCHIVE [--key HEX]
  warriorspy release keygen FILE
  warriorspy version
";

/// The arguments: words in order, and `--name` options with or without a value.
pub struct Arguments {
    pub words: Vec<String>,
    options: Vec<(String, String)>,
}

impl Arguments {
    /// `with_value`: the options that take a value; `flags`: those that take none.
    pub fn parse(arguments: &[String], with_value: &[&str], flags: &[&str]) -> Result<Self> {
        let mut out = Self { words: Vec::new(), options: Vec::new() };
        let mut rest = arguments.iter();
        while let Some(argument) = rest.next() {
            let Some(option) = argument.strip_prefix("--") else {
                out.words.push(argument.clone());
                continue;
            };
            let (name, value) = option.split_once('=').map_or((option, None), |(name, value)| (name, Some(value)));
            let value = if flags.contains(&name) && value.is_none() {
                String::new()
            } else if with_value.contains(&name) {
                let next = value.map(Into::into).or_else(|| rest.next().cloned());
                next.ok_or_else(|| Error::Config(format!("--{name} needs a value")))?
            } else {
                return Err(Error::Config(format!("unknown option --{option}")));
            };
            out.options.push((name.into(), value));
        }
        Ok(out)
    }

    pub fn has(&self, name: &str) -> bool {
        self.options.iter().any(|(known, _)| known == name)
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.options.iter().rev().find(|(known, _)| known == name).map(|(_, value)| value.as_str())
    }

    pub fn number<T: std::str::FromStr>(&self, name: &str, default: T) -> Result<T> {
        let Some(text) = self.get(name) else { return Ok(default) };
        text.parse().map_err(|_| Error::Config(format!("--{name} {text}: not a number that fits")))
    }

    /// Exactly `N` words.
    pub fn exactly<const N: usize>(&self) -> Result<[&str; N]> {
        let words: Vec<&str> = self.words.iter().map(String::as_str).collect();
        words.try_into().map_err(|_| Error::Config("wrong number of arguments; see warriorspy help".into()))
    }
}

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

/// Runs a command; false when it ran but found something wrong.
fn run(arguments: &[String]) -> Result<bool> {
    let Some((command, rest)) = arguments.split_first() else {
        eprint!("{HELP}");
        return Ok(false);
    };
    let parse = |with_value: &[&str], flags: &[&str]| Arguments::parse(rest, with_value, flags);
    match command.as_str() {
        "run" => {
            let [config] = parse(&[], &[])?.exactly()?.map(PathBuf::from);
            server::run(&config).map(|()| true)
        }
        "public-key" => {
            let arguments = parse(&[], &["tickets"])?;
            let [config] = arguments.exactly()?.map(PathBuf::from);
            let ini = Ini::read(&config)?;
            let secret = keyfile::read(Path::new(ini.section_or_empty("server").text("key", "account.key")))?;
            let key = match arguments.has("tickets") {
                true => TicketKey::new(&secret).public(),
                false => warriorspy_proto::seal::public_key(&secret),
            };
            println!("{}", random::hex(&key));
            Ok(true)
        }
        "configure" => {
            configure::run(&parse(&["bind", "database", "key", "log", "web-port"], &["internet"])?).map(|()| true)
        }
        "admin" => accounts::run(&parse(&["title"], &["set"])?).map(|()| true),
        "healthcheck" => health::run(&parse(&["config", "game", "key", "timeout", "web"], &["quiet"])?),
        "check" => {
            let [config] = parse(&[], &[])?.exactly()?.map(PathBuf::from);
            let good = check_configuration(&Ini::read(&config)?)?;
            println!("{}: {}", config.display(), if good { "good" } else { "works, but see above" });
            Ok(good)
        }
        "db" => database::run(&parse(&[], &["dry-run", "force"])?),
        "update" => {
            let arguments = parse(&["skip"], &["now", "check-only", "restart"])?;
            let [config] = arguments.exactly()?.map(PathBuf::from);
            if let Some(folder) = arguments.get("skip") {
                return run::skip(&run::SERVER, &config, Path::new(folder)).map(|()| true);
            }
            rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o022));
            let options = run::Options {
                now: arguments.has("now"),
                restart: arguments.has("restart"),
                check_only: arguments.has("check-only"),
            };
            run::run(&run::SERVER, &config, options)
        }
        "release" => releases(&parse(&["bin", "sources", "commit", "key"], &["urgent"])?).map(|()| true),
        "version" | "--version" => {
            println!("warriorspy {VERSION}");
            Ok(true)
        }
        "help" | "--help" | "-h" => {
            print!("{HELP}");
            Ok(true)
        }
        other => Err(Error::Config(format!("unknown command {other}; see warriorspy help"))),
    }
}

/// Prints what is wrong with a configuration; whether nothing is.
fn check_configuration(ini: &Ini) -> Result<bool> {
    check::usable(ini)?;
    for title in Titles::read(ini)?.iter() {
        println!("{}: {}", title.name, title.gate);
    }
    let problems = check::problems(ini);
    for problem in &problems {
        println!("PROBLEM {problem}");
    }
    Ok(problems.is_empty())
}

fn releases(arguments: &Arguments) -> Result<()> {
    let words: Vec<&str> = arguments.words.iter().map(String::as_str).collect();
    match words[..] {
        ["build", version, folder] => {
            let version = version.strip_prefix('v').unwrap_or(version);
            let programs = arguments.options.iter().filter(|(name, _)| name == "bin").map(|(_, value)| {
                let (architecture, path) = value.split_once('=')?;
                let plain = architecture.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c));
                (plain && !architecture.is_empty()).then(|| (architecture.to_owned(), PathBuf::from(path)))
            });
            let programs = programs.collect::<Option<Vec<_>>>().filter(|programs| !programs.is_empty());
            let programs = programs.ok_or_else(|| Error::Config("Name the programs: --bin x86_64=FILE".into()))?;
            let archive = release::build(&release::Contents {
                version,
                commit: arguments.get("commit").unwrap_or_default(),
                urgent: arguments.has("urgent"),
                sources: Path::new(arguments.get("sources").unwrap_or(".")),
                programs: &programs,
            })?;
            std::fs::create_dir_all(folder)?;
            let path = Path::new(folder).join(release::archive_name(version));
            std::fs::write(&path, archive)?;
            println!("{}", path.display());
        }
        ["sign", archive] => println!("signed by {}", release::sign(Path::new(archive))?),
        ["verify", archive] => {
            release::verify(Path::new(archive), arguments.get("key"))?;
            println!("valid: checksum and signature");
        }
        ["keygen", file] => println!("{}", release::keygen(Path::new(file))?),
        _ => return Err(Error::Config("release build, sign, verify or keygen; see warriorspy help".into())),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments() {
        let words = |text: &str| text.split(' ').map(Into::into).collect::<Vec<String>>();
        let parse = |text: &str| Arguments::parse(&words(text), &["web", "bin"], &["quiet"]);
        let parsed = parse("a --quiet --web http://x --bin=a=b b").unwrap();
        assert_eq!(parsed.exactly::<2>().unwrap(), ["a", "b"]);
        assert!(parsed.has("quiet") && !parsed.has("now"));
        assert_eq!((parsed.get("web"), parsed.get("bin")), (Some("http://x"), Some("a=b")));
        for wrong in ["--web", "--now", "--quiet=1"] {
            assert!(parse(wrong).is_err(), "{wrong}");
        }
    }
}
