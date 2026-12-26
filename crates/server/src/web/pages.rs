// SPDX-License-Identifier: MIT
//! The layout every page shares and the start page.

use super::http::{Request, Response, escape, reason};
use super::{Page, Session, Site};

/// Who a page is for.
#[derive(Clone, Copy)]
pub enum Viewer<'a> {
    Guest,
    SignedIn(&'a Session),
}

pub fn layout(title: &str, body: &str, viewer: Viewer<'_>, script: Option<&str>) -> String {
    let nav = match viewer {
        Viewer::Guest => r#"<a href="/login">Sign in</a>"#.to_owned(),
        Viewer::SignedIn(session) => format!(
            r#"{}<a href="/account">{}</a><form method="post" action="/logout" class="inline"><input type="hidden" name="csrf" value="{}"><button class="link">Sign out</button></form>"#,
            if session.of.account.admin { r#"<a href="/admin">Admin</a>"# } else { "" },
            escape(&session.of.account.nick),
            session.csrf()
        ),
    };
    let script = script.map(|path| format!(r#"<script src="{path}" defer></script>"#)).unwrap_or_default();
    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{} - WarriorSpy</title>
<link rel="icon" href="/static/icon.png">
<link rel="stylesheet" href="/static/site.css">
{script}
</head>
<body>
<header><a href="/" class="home"><img src="/static/icon.png" alt="" width="32" height="32">WarriorSpy</a>
<nav>{nav}</nav></header>
<main>
{body}
</main>
<footer>WarriorSpy is the online service of the Full Spectrum Warrior native port. It is not affiliated with
the game's publishers or with GameSpy.</footer>
</body>
</html>
"#,
        escape(title)
    )
}

pub fn error(status: u16, text: &str) -> Response {
    let title = reason(status);
    let body = format!(r#"<h1>{title}</h1>{}<p><a href="/">Back to the start page</a></p>"#, problem(text));
    Response::html(status, layout(title, &body, Viewer::Guest, None))
}

pub fn signed_in(session: &Session, title: &str, body: &str, status: u16) -> Response {
    Response::html(status, layout(title, body, Viewer::SignedIn(session), None))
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
        let start = if session.is_some() {
            r#"<p><a class="button" href="/account">Your account</a></p>"#
        } else {
            r#"<p><a class="button" href="/login">Sign in</a></p>"#
        };
        let body = format!(
            r#"<section class="hero">
<img src="/static/logo.png" alt="WarriorSpy" width="720" height="443">
<p class="lead">The online service for Full Spectrum Warrior's two-player co-op: accounts, the game list,
chat in the lobby and a relay for players whose routers cannot connect directly.</p>
{start}
</section>
<section>
<h2>How to play online</h2>
<ol>
<li>In the game, choose <b>Multiplayer</b>, then the online option. Pick <b>Create Account</b> and enter a
username and a password with the on-screen keyboard. Your password is encrypted on the way here and is
never stored in readable form.</li>
<li>Sign in. Host a mission for a friend or join one from the list. Both of you need the same mission
installed.</li>
<li>Come back here to change your username or your password. Your progress, friends and history stay with
your account when the name changes.</li>
</ol>
</section>
<section>
<h2>Good to know</h2>
<ul>
<li>Co-op is for two players. The lobby shows whether your partner is connected directly, through your
router (UPnP) or through the relay.</li>
<li>Usernames and passwords have letters and digits only, because the game's keyboard has no other characters.
In a password, capitals and small letters are different; in a username they only look different.</li>
<li>After several wrong passwords, signing in is paused for ten minutes, in the game and here.</li>
</ul>
</section>{}"#,
            self.games()
        );
        Ok(match session {
            Some(session) => signed_in(&session, "Home", &body, 200),
            None => Response::html(200, layout("Home", &body, Viewer::Guest, None)),
        })
    }

    /// With more than one title: which games these accounts are for.
    fn games(&self) -> String {
        let titles: Vec<_> = self.shared.titles.iter().filter(|title| title.realm == self.realm).collect();
        if titles.len() < 2 {
            return String::new();
        }
        let items: String = titles.iter().map(|title| format!("<li>{}</li>\n", escape(&title.label))).collect();
        format!("\n<section>\n<h2>One account, these games</h2>\n<ul>\n{items}</ul>\n</section>")
    }
}
