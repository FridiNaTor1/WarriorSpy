// SPDX-License-Identifier: MIT
//! `warriorspy admin`: accounts and the admin flag, on the server's own machine. The running server sees the changes
//! at once, and the admin log shows them as "command line".

use super::Arguments;
use crate::core::ini::Ini;
use crate::core::password::{self, Letters, Verifier};
use crate::core::rules;
use crate::core::store::{Account, Store};
use crate::titles::Titles;
use crate::{Error, Result};
use std::io::{BufRead, IsTerminal};
use std::path::Path;
use zeroize::Zeroizing;

/// The admin log's number for the command line.
const COMMAND_LINE: i64 = 0;

fn refuse<T>(why: impl Into<String>) -> Result<T> {
    Err(Error::Config(why.into()))
}

fn line() -> Result<Zeroizing<String>> {
    let mut line = Zeroizing::new(String::new());
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(Zeroizing::new(line.trim_end_matches(['\r', '\n']).to_owned()))
}

/// A new password, kept as it is typed.
fn new_password(nick: &str) -> Result<Zeroizing<String>> {
    let typed = if std::io::stdin().is_terminal() {
        let first = Zeroizing::new(rpassword::prompt_password(format!("Password for {nick}: "))?);
        if *Zeroizing::new(rpassword::prompt_password("Again: ")?) != *first {
            return refuse("The passwords do not match.");
        }
        first
    } else {
        line()?
    };
    match rules::password_problem(&typed, nick) {
        Some(problem) => refuse(problem),
        None => {
            if Letters::of(typed.as_bytes()) == Letters::Small {
                println!("Small letters: games that type only capitals cannot sign in with this password.");
            }
            Ok(typed)
        }
    }
}

struct Tool {
    store: Store,
    titles: Titles,
    /// The title named with `--title`.
    title: Option<String>,
    realm: String,
    cost: u8,
}

impl Tool {
    fn open(config: &Path, title: Option<&str>) -> Result<Self> {
        let ini = Ini::read(config)?;
        let (server, titles) = (ini.section_or_empty("server"), Titles::read(&ini)?);
        // A relative path counts from the configuration's folder.
        let folder = std::fs::canonicalize(config)?;
        let database = folder.parent().unwrap_or(Path::new("/")).join(server.text("database", "accounts.sqlite3"));
        let web = ini.section_or_empty("web");
        let name = title.or_else(|| web.get("game")).unwrap_or(&titles.first().name);
        let Some(found) = titles.get(name.as_bytes()) else { return refuse(format!("There is no title {name}.")) };
        let cost = u8::try_from(server.number("password_cost", 16)?).unwrap_or(16);
        let realm = found.realm.clone();
        Ok(Self { store: Store::open(&database)?, title: title.map(Into::into), realm, titles, cost })
    }

    fn account(&self, nick: &str) -> Result<Account> {
        match self.store.find(&self.realm, nick)? {
            Some(account) => Ok(account),
            None => refuse(format!("No account named {nick}.")),
        }
    }

    fn verifier(&self, nick: &str) -> Result<(Verifier, Letters)> {
        let password = new_password(nick)?;
        let verifier = Verifier::new(password.as_bytes(), password::scheme(self.cost))?;
        Ok((verifier, Letters::of(password.as_bytes())))
    }

    fn create(&mut self, nick: &str) -> Result<()> {
        let guests = self.titles.guest_prefixes(&self.realm);
        if let Some(problem) = rules::nick_problem(nick, guests.iter().map(String::as_str)) {
            return refuse(problem);
        }
        if self.store.name_taken(&self.realm, nick, None)? {
            return refuse("That username is taken.");
        }
        let (verifier, letters) = self.verifier(nick)?;
        let Some(id) = self.store.create(&self.realm, nick, &verifier, letters)? else {
            return refuse("That username is taken.");
        };
        self.store.log_admin(COMMAND_LINE, "create", Some(id), "")?;
        println!("Account {id} ({nick}) created.");
        Ok(())
    }

    fn password(&mut self, nick: &str) -> Result<()> {
        let Account { id, nick, .. } = self.account(nick)?;
        let (verifier, letters) = self.verifier(&nick)?;
        self.store.set_password(id, &verifier, letters)?;
        self.store.close_sessions(id)?;
        self.store.log_admin(COMMAND_LINE, "password", Some(id), "")?;
        println!("Password of account {id} ({nick}) changed; its website sessions were signed out.");
        Ok(())
    }

    fn set_admin(&mut self, nick: &str, admin: bool) -> Result<()> {
        let Account { id, nick, .. } = self.account(nick)?;
        self.store.set_admin(id, admin)?;
        self.store.log_admin(COMMAND_LINE, if admin { "grant" } else { "revoke" }, Some(id), "")?;
        println!("Account {id} ({nick}) is {} an admin.", if admin { "now" } else { "no longer" });
        Ok(())
    }

    fn news(&mut self, set: bool) -> Result<()> {
        let title = self.title.clone();
        if set {
            let text = rules::tidy(&line()?);
            if let Some(problem) = rules::news_problem(&text) {
                return refuse(problem);
            }
            self.store.set_news(title.as_deref(), &text)?;
            let shown = if text.is_empty() { "(empty: no ticker)" } else { &text };
            self.store.log_admin(COMMAND_LINE, "news", None, shown)?;
        }
        println!("{}", self.store.news(title.as_deref())?);
        Ok(())
    }
}

pub fn run(arguments: &Arguments) -> Result<()> {
    let words: Vec<&str> = arguments.words.iter().map(String::as_str).collect();
    let [config, command, rest @ ..] = &words[..] else {
        return refuse("warriorspy admin CONFIG COMMAND; see warriorspy help");
    };
    let mut tool = Tool::open(Path::new(config), arguments.get("title"))?;
    match (*command, rest) {
        ("create", [nick]) => tool.create(nick),
        ("password", [nick]) => tool.password(nick),
        ("grant", [nick]) => tool.set_admin(nick, true),
        ("revoke", [nick]) => tool.set_admin(nick, false),
        ("create" | "password" | "grant" | "revoke", _) => refuse(format!("{command} needs a username.")),
        ("list", []) => {
            for account in tool.store.admins()? {
                println!("{}\t{}\t{}", account.id, account.nick, if account.disabled { "(disabled)" } else { "" });
            }
            Ok(())
        }
        ("news", []) => tool.news(arguments.has("set")),
        _ => refuse(format!("unknown admin command {command}; see warriorspy help")),
    }
}
