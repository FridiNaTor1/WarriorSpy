// SPDX-License-Identifier: MIT
//! The layout every page shares and the start page.

use super::http::{Request, Response, escape, quote, reason};
use super::{Page, STATIC, Session, Site};
use sha2::{Digest, Sha256};
use std::fmt::Write;
use std::sync::OnceLock;

/// Where the service itself lives.
const SOURCE: &str = "https://github.com/FridiNaTor1/WarriorSpy";

/// A page: its title, whose it is and what else its head says.
pub struct Layout<'a> {
    title: &'a str,
    session: Option<&'a Session>,
    /// The address of the navigation's entry that the page belongs to.
    place: &'a str,
    status: u16,
    /// Seconds after which it loads again.
    again: Option<u32>,
    script: Option<&'static str>,
    /// Whether the page knows who asked: an error page does not.
    known: bool,
}

impl<'a> Layout<'a> {
    pub fn new(title: &'a str, session: Option<&'a Session>) -> Self {
        Self { title, session, place: "", status: 200, again: None, script: None, known: true }
    }

    pub fn at(self, place: &'a str) -> Self {
        Self { place, ..self }
    }

    pub fn status(self, status: u16) -> Self {
        Self { status, ..self }
    }

    pub fn again(self, seconds: u32) -> Self {
        Self { again: Some(seconds), ..self }
    }

    /// Lets the page load one of the site's own scripts.
    pub fn script(self, name: &'static str) -> Self {
        Self { script: Some(name), ..self }
    }

    fn navigation(&self) -> String {
        let link = |to: &str, text: &str| {
            let here = if to == self.place { r#" aria-current="page""# } else { "" };
            format!(r#"<a href="{to}"{here}>{}</a>"#, escape(text))
        };
        let mut out = link("/games", "Games");
        let Some(session) = self.session else {
            if self.known {
                out += &link("/login", "Sign in");
            }
            return out;
        };
        let account = &session.of.account;
        out += &link("/friends", "Friends");
        out += &link(&own_page(session), &account.nick);
        out += &link("/account", "Account");
        if account.admin {
            out += &link("/admin", "Admin");
        }
        let _ = write!(
            out,
            r#"<form method="post" action="/logout" class="inline">{}<button class="link">Sign out</button></form>"#,
            csrf_field(session)
        );
        out
    }

    pub fn html(self, body: &str) -> Response {
        let (version, mut head) = (version(), String::new());
        if let Some(name) = self.script {
            let _ = writeln!(head, r#"<script src="/static/{name}?v={version}" defer></script>"#);
        }
        if let Some(seconds) = self.again {
            let _ = writeln!(head, r#"<meta http-equiv="refresh" content="{seconds}">"#);
        }
        let html = format!(
            r##"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>{} - WarriorSpy</title>
<link rel="icon" href="/static/icon.png?v={version}">
<link rel="stylesheet" href="/static/site.css?v={version}">
{head}</head>
<body>
<a class="skip" href="#main">Skip to the page</a>
<header><a href="/" class="home"><img src="/static/icon.png?v={version}" alt="" width="32" height="32">WarriorSpy</a>
<nav aria-label="Site">{}</nav></header>
<main id="main">
{body}
</main>
<footer>WarriorSpy is free and open source. <a href="{SOURCE}" rel="noopener">Source code</a></footer>
</body>
</html>
"##,
            escape(self.title),
            self.navigation(),
        );
        Response { script: self.script.is_some(), ..Response::html(self.status, html) }
    }
}

/// Changes with the site's files, so that no browser keeps an old one.
fn version() -> &'static str {
    static VERSION: OnceLock<String> = OnceLock::new();
    VERSION.get_or_init(|| {
        let all = STATIC.iter().fold(Sha256::new(), |all, (_, _, file)| all.chain_update(file));
        crate::core::random::hex(&all.finalize()[..4])
    })
}

pub fn error(status: u16, text: &str) -> Response {
    let title = reason(status);
    let body = format!(r#"<h1>{title}</h1>{}<p><a href="/">Back to the start page</a></p>"#, problem(text));
    Layout { known: false, ..Layout::new(title, None) }.status(status).html(&body)
}

/// The page of the player who is signed in.
pub fn own_page(session: &Session) -> String {
    format!("/player/{}", quote(&session.of.account.nick))
}

pub fn player_link(nick: &str) -> String {
    format!(r#"<a href="/player/{}">{}</a>"#, quote(nick), escape(nick))
}

pub fn csrf_field(session: &Session) -> String {
    format!(r#"<input type="hidden" name="csrf" value="{}">"#, session.csrf())
}

/// What went wrong, or nothing.
pub fn problem(text: &str) -> String {
    notice(text, "error", "alert")
}

/// What was done, or nothing.
pub fn done(text: &str) -> String {
    notice(text, "done", "status")
}

fn notice(text: &str, kind: &str, role: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    format!(r#"<p class="notice {kind}" role="{role}">{}</p>"#, escape(text))
}

impl Site {
    pub(super) async fn home(&self, request: &Request) -> Page {
        let session = self.session(request).await?;
        let start = match &session {
            Some(session) => format!(r#"<a class="button" href="{}">Your page</a>"#, own_page(session)),
            None => r#"<a class="button" href="/login">Sign in</a>"#.into(),
        };
        let version = version();
        let games: String = self.titles().map(|title| self.game_card(title, 3)).collect();
        let body = format!(
            r#"<section class="hero">
<h1><img src="/static/logo.png?v={version}" alt="WarriorSpy" width="720" height="443"></h1>
<p class="lead">The online service for open-source game ports. One account for your games, friends, matches and
achievements.</p>
<p class="buttons">{start} <a class="button second" href="/games">Games</a></p>
</section>
<section>
<h2>Games</h2>
<ul class="games">
{games}</ul>
</section>
<section>
<h2>How to start</h2>
<ol>
<li>Open the online menu of a game and choose <b>Create Account</b>. Your password is encrypted on the way here and
never stored in readable form.</li>
<li>Sign in to the game. Open a game for others or join one from the list.</li>
<li>Sign in here with the same username and password to see your friends, your play time and your achievements.</li>
</ol>
</section>
<section>
<h2>Good to know</h2>
<ul>
<li>You choose who sees what you play: your friends, everybody or nobody. At first it is your friends.</li>
<li>If two players cannot connect directly, the game goes through the server's relay by itself.</li>
<li>After several wrong passwords, signing in is paused for ten minutes, in the games and here.</li>
</ul>
</section>"#
        );
        Ok(Layout::new("Home", session.as_ref()).at("/").html(&body))
    }
}
