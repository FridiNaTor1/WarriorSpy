// SPDX-License-Identifier: MIT
//! The admin panel, for accounts with the admin flag (`warriorspy admin CONFIG grant NICK`): the news ticker,
//! the server's status and newest log lines, the accounts and the log of admin actions.
//!
//! On top of the site's rules an admin's session must be younger than `admin_hours`, actions are limited per admin
//! and written to the admin log, and nobody can disable themselves or give up their own flag. Everyone else gets a
//! 404 for every `/admin` page.

use super::http::{Request, Response, escape, quote};
use super::pages::{self, Layout, csrf_field, done, problem};
use super::{DAY, Page, Session, Site, Stop, token_matches};
use crate::core::store::{Account, AdminEntry, Contradiction, Kept, Mark, Missing, Store, is_deleted};
use crate::core::{clock, logging, random, rules};
use crate::titles::Titles;
use crate::{Result, VERSION, lock};
use std::fmt::Write;

/// Accounts or log entries on one page.
const PAGE: i64 = 50;
const NO_ACCOUNT: &str = "There is no such account.";

fn done_text(what: &str) -> &'static str {
    match what {
        "restart" => "The server restarts within a minute.",
        "news" => "The ticker message was saved. Players see it within a minute.",
        "older" => "Older versions of the game may play until you change it.",
        "newest" => "Older versions of the game are refused again when their time is up.",
        "rename" => "The account was renamed.",
        "disable" => "The account was disabled and signed out.",
        "enable" => "The account was enabled.",
        "signout" => "The account was signed out everywhere.",
        "grant" => "The account is now an admin.",
        "revoke" => "The account is no longer an admin.",
        "result" => "The result was removed.",
        "boards" => "The account was removed from the leaderboards.",
        "fine" => "Marked as fine: it stays on the board and is not disputed any more.",
        _ => "",
    }
}

fn duration(seconds: i64) -> String {
    let (days, rest) = (seconds / 86_400, seconds % 86_400);
    let days = if days > 0 { format!("{days} d ") } else { String::new() };
    format!("{days}{} h {} min", rest / 3600, rest % 3600 / 60)
}

/// A page number from the query.
fn number(text: &str) -> i64 {
    text.trim().parse().unwrap_or(0).clamp(0, i64::MAX / PAGE - 1)
}

fn rows(items: &[(&str, String)]) -> String {
    items.iter().map(|(name, value)| format!("<dt>{}</dt><dd>{}</dd>", escape(name), escape(value))).collect()
}

fn tags(account: &Account) -> String {
    let mut out = Vec::new();
    if account.admin {
        out.push(r#"<span class="tag admin">admin</span>"#);
    }
    if account.disabled {
        out.push(r#"<span class="tag off">disabled</span>"#);
    }
    out.join(" ")
}

fn admin_page(session: &Session, title: &str, body: &str, status: u16) -> Response {
    Layout::new(title, Some(session)).at("/admin").status(status).script("admin.js").html(body)
}

fn log_table(entries: &[AdminEntry]) -> String {
    if entries.is_empty() {
        return r#"<p class="hint">No admin actions yet.</p>"#.into();
    }
    let mut body = String::new();
    for entry in entries {
        let who = match (&entry.admin_nick, entry.admin) {
            (_, 0) => "command line".into(),
            (Some(nick), _) => escape(nick),
            (None, id) => id.to_string(),
        };
        let target = entry.target.map_or_else(String::new, |id| {
            let name = entry.target_nick.clone().unwrap_or_else(|| id.to_string());
            format!(r#"<a href="/admin/account?id={id}">{}</a>"#, escape(&name))
        });
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{who}</td><td>{}</td><td>{target}</td><td>{}</td></tr>",
            clock::stamp(entry.time),
            escape(&entry.action),
            escape(&entry.detail)
        );
    }
    format!(
        "<div class=\"wide\"><table><thead><tr><th>When</th><th>Admin</th><th>Action</th><th>Account</th><th>Detail</th></tr>\
         </thead><tbody>{body}</tbody></table></div>"
    )
}

/// What the newest log lines say, and the last of them.
fn log_card() -> String {
    let recent = logging::recent();
    let since = clock::unix() - 86_400;
    let count = |counts: &dyn Fn(&logging::Line) -> bool| {
        recent.iter().filter(|line| line.unix >= since && counts(line)).count().to_string()
    };
    let has = |text: &'static str| move |line: &logging::Line| line.message.contains(text);
    let summary = rows(&[
        ("Warnings", count(&|line| line.level == "WARNING")),
        ("Errors", count(&|line| line.level == "ERROR")),
        ("Accounts created", count(&has(" created from "))),
        ("Website sign-ins failed", count(&has("website sign-in failed"))),
        (
            "Relay sessions opened",
            count(&|line| line.message.starts_with("relay ") && line.message.contains(" opened ")),
        ),
        ("Refusals (limits, clear-text, rate)", count(&has("refused"))),
        ("Admin actions", count(&has("admin "))),
    ]);
    let mut tail = String::new();
    for line in &recent[recent.len().saturating_sub(30)..] {
        let message: String = line.message.chars().take(300).collect();
        let _ = write!(
            tail,
            r#"<li class="{}"><span>{}</span> {} {}</li>"#,
            line.level.to_lowercase(),
            clock::time_of_day(line.unix),
            line.level,
            escape(&message)
        );
    }
    if tail.is_empty() {
        tail.push_str("<li>(nothing logged yet)</li>");
    }
    format!(
        r#"<section class="card" id="log"><h2>Log, last 24 hours</h2><dl>{summary}</dl><h3>Newest lines</h3><ol class="logtail">{tail}</ol><p class="hint">The full log: journalctl -u warriorspy, or /var/log/warriorspy/server.log.</p></section>"#
    )
}

fn news_card(session: &Session, text: &str, error: &str) -> String {
    let shown = escape(text);
    format!(
        r#"<section class="card" id="ticker">
<h2>News ticker</h2>
<p class="hint">Scrolls at the top of the game's online menus (sign-in, WarriorSpy lobby, game list). Players see
a change within a minute. Leave it empty to hide the ticker.</p>
{}
<div class="ticker{}" aria-hidden="true"><span id="preview">{shown}</span></div>
<form method="post" action="/admin/news">
{}
<label for="news">Message</label>
<input id="news" name="news" value="{shown}" maxlength="200" autocomplete="off">
<p class="hint"><span id="count">{} / 200</span> characters. Letters, digits and common punctuation show in
the game; a character its font lacks shows as ?.</p>
<button>Save message</button>
</form>
</section>"#,
        problem(error),
        if text.is_empty() { " empty" } else { "" },
        csrf_field(session),
        text.chars().count()
    )
}

/// The version check of every title, with the switch for a release that turned out bad.
fn versions_card(session: &Session, titles: &Titles) -> String {
    let mut body = String::new();
    for title in titles.iter() {
        let gate = &title.gate;
        let newest = gate.newest();
        let demands = gate.newest_only.is_some() && !gate.is_fixed();
        let refuses = match gate.refuses_from() {
            _ if !demands => "no".into(),
            _ if gate.older_allowed() => r#"<span class="tag off">switched off</span>"#.into(),
            Some(from) if from <= clock::unix() => format!("since {}", clock::stamp(from)),
            Some(from) => format!("from {}", clock::stamp(from)),
            None => "not yet".into(),
        };
        let button = if !demands {
            String::new()
        } else {
            let (value, label) = if gate.older_allowed() {
                ("newest", "Only the newest version")
            } else {
                ("older", "Let older versions play")
            };
            format!(
                r#"<form method="post" action="/admin/versions" class="inline">{}<input type="hidden" name="title" value="{}"><button name="what" value="{value}">{label}</button></form>"#,
                csrf_field(session),
                escape(&title.name)
            )
        };
        let _ = write!(
            body,
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td>{refuses}</td><td>{button}</td></tr>",
            escape(&title.label),
            gate.latest().map_or("unknown".into(), |latest| latest.to_string()),
            newest.map_or("-".into(), |newest| clock::stamp(newest.since)),
            gate.minimum,
        );
    }
    format!(
        r#"<section class="card" id="versions"><h2>Game versions</h2>
<div class="wide"><table><thead><tr><th>Game</th><th>Newest</th><th>Seen</th><th>Minimum</th><th>Older ones refused</th><th></th></tr></thead><tbody>{body}</tbody></table></div>
<p class="hint">When a release turns out bad, let older versions play until a good one is out. The minimum of the
configuration counts all the same.</p></section>"#
    )
}

/// An account's scores on the boards with names, each with a button to take it away.
fn scores_table(session: &Session, id: i64, scores: &[(String, String, i64, i64)]) -> String {
    if scores.is_empty() {
        return String::new();
    }
    let csrf = csrf_field(session);
    let lines: String = scores
        .iter()
        .map(|(title, board, value, time)| {
            let (title, board) = (escape(title), escape(board));
            format!(
                r#"<tr><td>{title}, {board}</td><td>{value}</td><td>{}</td><td><form method="post" action="/admin/boards" class="inline">{csrf}<input type="hidden" name="id" value="{id}"><input type="hidden" name="title" value="{title}"><input type="hidden" name="result" value="score"><input type="hidden" name="board" value="{board}"><button>Remove</button></form></td></tr>"#,
                clock::stamp(*time)
            )
        })
        .collect();
    format!(
        "<div class=\"wide\"><table><thead><tr><th>Score board</th><th>Best</th><th>Since</th><th></th></tr></thead>\
         <tbody>{lines}</tbody></table></div>\n"
    )
}

/// Single results of the leaderboards, each with a button to take it back.
fn results_table(session: &Session, results: &[Kept]) -> String {
    let mut body = String::new();
    for kept in results {
        let columns: Vec<String> = kept
            .columns
            .iter()
            .filter(|(_, value)| *value != 0)
            .map(|(name, value)| format!("{} {value}", name.replace('_', " ")))
            .collect();
        let mark = match kept.mark {
            Mark::Alone => "",
            Mark::Confirmed => "confirmed",
            Mark::Disputed => r#"<span class="tag off">disputed</span>"#,
            Mark::Settled => "found to be fine",
        };
        let mut mark = mark.to_owned();
        for (at, by) in kept.contradicted.iter().enumerate() {
            let _ = write!(mark, "{}{}", if at == 0 { " by " } else { ", " }, account_link(by.account, &by.nick));
        }
        let fine =
            if kept.mark == Mark::Disputed { r#" <button name="what" value="fine">It is fine</button>"# } else { "" };
        let _ = write!(
            body,
            r#"<tr><td>{}</td><td><a href="/admin/account?id={1}">{2}</a></td><td>{3}, board {4}</td><td>{5}</td><td>{6}</td><td>{7}</td><td><form method="post" action="/admin/boards" class="inline">{8}<input type="hidden" name="id" value="{1}"><input type="hidden" name="title" value="{3}"><input type="hidden" name="result" value="{9}"><button>Remove</button>{10}</form></td></tr>"#,
            clock::stamp(kept.time),
            kept.account,
            escape(&kept.nick),
            escape(&kept.title),
            kept.board,
            escape(&columns.join(", ")),
            escape(&format!("{} s, {} {} {}", kept.seconds, kept.version, kept.platform, kept.content)),
            mark,
            csrf_field(session),
            random::hex(&kept.id),
            fine
        );
    }
    if body.is_empty() {
        return r#"<p class="hint">None.</p>"#.into();
    }
    format!(
        "<div class=\"wide\"><table><thead><tr><th>When</th><th>Account</th><th>Board</th><th>Result</th><th>Game</th><th></th><th></th></tr>\
         </thead><tbody>{body}</tbody></table></div>"
    )
}

fn account_link(id: i64, nick: &str) -> String {
    format!(r#"<a href="/admin/account?id={id}">{}</a>"#, escape(nick))
}

/// Whose machines contradict others, each with a button to let all of that go.
fn contradicting_table(session: &Session, all: &[Contradiction]) -> String {
    let mut body = String::new();
    for by in all {
        let _ = write!(
            body,
            r#"<tr><td>{}</td><td>{}</td><td>{}</td><td><form method="post" action="/admin/boards" class="inline">{}<input type="hidden" name="id" value="{}"><input type="hidden" name="result" value="against"><button>These are fine</button></form></td></tr>"#,
            account_link(by.account, &by.nick),
            by.times,
            by.alone,
            csrf_field(session),
            by.account
        );
    }
    if body.is_empty() {
        return String::new();
    }
    format!(
        "<div class=\"wide\"><table><thead><tr><th>Account</th><th>Contradicts results</th><th>Disputed by this account alone</th><th></th></tr>\
         </thead><tbody>{body}</tbody></table></div>"
    )
}

/// What games play and the configuration does not list.
fn missing_table(missing: &[Missing]) -> String {
    let mut body = String::new();
    for entry in missing {
        let _ = write!(
            body,
            "<tr><td>{}, board {}</td><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(&entry.title),
            entry.board,
            if entry.content.is_empty() { "(none)".into() } else { escape(&entry.content) },
            entry.times,
            clock::stamp(entry.first),
            clock::stamp(entry.last)
        );
    }
    if body.is_empty() {
        return r#"<p class="hint">None.</p>"#.into();
    }
    format!(
        "<div class=\"wide\"><table><thead><tr><th>Board</th><th>Content</th><th>Times</th><th>First</th><th>Last</th></tr></thead>\
         <tbody>{body}</tbody></table></div>"
    )
}

fn megabytes(bytes: i64) -> String {
    format!("about {}.{} MB", bytes / 1_000_000, bytes % 1_000_000 / 100_000)
}

/// The links to the pages before and after this one.
fn page_links(address: &str, page: i64, total: i64) -> String {
    let mut out = String::new();
    if page > 0 {
        let _ = write!(out, r#"<a href="{address}page={}">Newer</a> "#, page - 1);
    }
    if (page + 1) * PAGE < total {
        let _ = write!(out, r#"<a href="{address}page={}">Older</a>"#, page + 1);
    }
    out
}

impl Site {
    async fn admin_session(&self, request: &Request) -> std::result::Result<Session, Stop> {
        let session = self.session(request).await?.ok_or_else(|| Response::redirect("/login"))?;
        if !session.of.account.admin {
            return Err(super::no_page().into());
        }
        if clock::unix() - session.of.opened > self.settings.admin_age {
            // An old session (a stolen cookie, a shared computer): sign in again.
            self.shared.db.call(move |store| store.close_session(&session.token)).await?;
            let mut response = Response::redirect("/login");
            self.cookie(&mut response, &self.session_cookie, "", 0);
            return Err(response.into());
        }
        Ok(session)
    }

    /// The session of an admin's action.
    async fn admin_post(&self, request: &Request) -> std::result::Result<Session, Stop> {
        let session = self.admin_session(request).await?;
        if !token_matches(request, &session.csrf()) {
            return Err(pages::error(403, "The form expired. Open the page again.").into());
        }
        if !lock(&self.admin_actions).take(session.of.account.id, 1.0) {
            return Err(pages::error(429, "Too many admin actions. Wait a moment and try again.").into());
        }
        Ok(session)
    }

    /// A restart that waits, and the way to have it now.
    fn restart_card(&self, session: &Session, relays: usize) -> String {
        let Some(version) = self.shared.restart.ahead() else { return String::new() };
        let what = version.map_or("A planned restart".into(), |version| format!("The restart for version {version}"));
        format!(
            r#"<section class="card" id="restart"><h2>Restart ahead</h2>
<p>{what} is ahead. Games over the relay end with it, so it waits for them for some hours at most; {relays} run now.</p>
<form method="post" action="/admin/restart">{}<button>Restart now</button></form></section>"#,
            csrf_field(session)
        )
    }

    /// Tells the updater not to wait any longer.
    pub(super) async fn admin_restart(&self, request: &Request) -> Page {
        let session = self.admin_post(request).await?;
        if self.shared.restart.ahead().is_none() {
            return Ok(pages::error(400, "No restart is ahead."));
        }
        let admin = session.of.account.id;
        self.shared.restart.force().map_err(crate::Error::from)?;
        self.shared.db.call(move |store| store.log_admin(admin, "restart", None, "without waiting")).await?;
        log::info!("admin {admin}: restart without waiting");
        Ok(Response::redirect("/admin?done=restart"))
    }

    async fn status_card(&self, session: &Session) -> Result<String> {
        let status = self.shared.status().await?;
        let release = &self.shared.release;
        let items = rows(&[
            ("Up for", duration(clock::unix() - self.shared.started)),
            ("Started", clock::stamp(self.shared.started)),
            ("Release", format!("{} (code {}, WarriorSpy {VERSION})", release.name, release.code)),
            ("Connections", status.connections.to_string()),
            ("Signed in (accounts)", status.signed_in.to_string()),
            ("Online (Peer)", status.online.to_string()),
            ("Rooms", status.rooms.to_string()),
            ("Game listings", format!("{} ({} with a measured ping)", status.listings, status.measured)),
            ("NAT sessions", status.nat.to_string()),
            ("Relay sessions", status.relays.to_string()),
            ("Accounts", status.accounts.to_string()),
            ("Website sessions", status.sessions.to_string()),
        ]);
        let restart = self.restart_card(session, status.relays);
        Ok(format!(r#"{restart}<section class="card" id="status"><h2>Server status</h2><dl>{items}</dl></section>"#))
    }

    pub(super) async fn admin_home(&self, request: &Request) -> Page {
        let session = self.admin_session(request).await?;
        let look = |store: &mut Store| Ok((store.news(None)?, store.admin_log(15, 0)?, store.missing()?));
        let (news, entries, missing) = self.shared.db.call(look).await?;
        let missing = match missing.iter().filter(|entry| self.is_ours(&entry.title)).count() {
            0 => String::new(),
            many => format!(r#" <span class="tag off">{many} not counted at present</span>"#),
        };
        let body = format!(
            r#"<h1>Admin</h1>
{}
{}
{}
{}
<section class="card" id="find">
<h2>Accounts</h2>
<form method="get" action="/admin/accounts" class="row">
<label for="q">Name or account number</label>
<input id="q" name="q" maxlength="30" autocomplete="off">
<button>Search</button>
</form>
<p class="hint"><a href="/admin/accounts">List every account</a> &middot; <a href="/admin/boards">Leaderboards</a>{missing}</p>
</section>
<section class="card" id="actions">
<h2>Admin actions</h2>
{}
<p class="hint"><a href="/admin/log">The whole admin log</a></p>
</section>
{}"#,
            done(done_text(request.query("done"))),
            news_card(&session, &news, ""),
            self.status_card(&session).await?,
            versions_card(&session, &self.shared.titles),
            log_table(&entries),
            log_card()
        );
        Ok(admin_page(&session, "Admin", &body, 200))
    }

    pub(super) async fn admin_news(&self, request: &Request) -> Page {
        let session = self.admin_post(request).await?;
        let typed = request.field("news");
        let text = rules::tidy(typed);
        if let Some(problem) = rules::news_problem(&text) {
            let typed: String = typed.chars().take(rules::NEWS_LIMIT).collect();
            let body = format!("<h1>Admin</h1>{}", news_card(&session, &typed, &problem));
            return Ok(admin_page(&session, "Admin", &body, 400));
        }
        let admin = session.of.account.id;
        let change = move |store: &mut Store| {
            if store.news(None)? != text {
                store.set_news(None, &text)?;
                let detail = if text.is_empty() { "(empty: no ticker)" } else { &text };
                store.log_admin(admin, "news", None, detail)?;
                log::info!("admin {admin}: news ({} characters)", detail.chars().count());
            }
            Ok(())
        };
        self.shared.db.call(change).await?;
        Ok(Response::redirect("/admin?done=news"))
    }

    /// Lets versions play that a title's newest release would end, or no more.
    pub(super) async fn admin_versions(&self, request: &Request) -> Page {
        let session = self.admin_post(request).await?;
        let title = self.shared.titles.get(request.field("title").as_bytes()).cloned();
        let title = title.filter(|title| title.gate.newest_only.is_some());
        let (Some(title), what @ ("older" | "newest")) = (title, request.field("what")) else {
            return Ok(pages::error(400, "There is no such game."));
        };
        let (admin, older) = (session.of.account.id, what == "older");
        let action = if older { "older versions may play" } else { "only the newest version" };
        let name = title.name.clone();
        let change = move |store: &mut Store| {
            store.allow_older(&name, older)?;
            store.log_admin(admin, action, None, &name)
        };
        self.shared.db.call(change).await?;
        title.gate.allow_older(older);
        log::info!("admin {admin}: {action}: {}", title.name);
        Ok(Response::redirect(format!("/admin?done={what}")))
    }

    pub(super) async fn admin_accounts(&self, request: &Request) -> Page {
        let session = self.admin_session(request).await?;
        let query: String = request.query("q").trim().chars().take(30).collect();
        let page = number(request.query("page"));
        let (realm, wanted) = (self.realm.clone(), query.clone());
        let (accounts, total) =
            self.shared.db.call(move |store| store.search(&realm, &wanted, PAGE, page * PAGE)).await?;
        let lines: String = accounts
            .iter()
            .map(|account| {
                format!(
                    r#"<tr><td>{0}</td><td><a href="/admin/account?id={0}">{1}</a></td><td>{2}</td><td>{3}</td></tr>"#,
                    account.id,
                    escape(&account.nick),
                    clock::stamp(account.created),
                    tags(account)
                )
            })
            .collect();
        let body = format!(
            r#"<h1>Accounts</h1>
<section class="card">
<form method="get" action="/admin/accounts" class="row">
<label for="q">Name or account number</label>
<input id="q" name="q" value="{}" maxlength="30" autocomplete="off">
<button>Search</button>
</form>
<p class="hint">{total} account{}{}.</p>
<div class="wide"><table><thead><tr><th>Number</th><th>Username</th><th>Created</th><th></th></tr></thead><tbody>{lines}</tbody></table></div>
<p class="pages">{}</p>
</section>
<p><a href="/admin">Back to the admin page</a></p>"#,
            escape(&query),
            if total == 1 { "" } else { "s" },
            if query.is_empty() { "" } else { " matching" },
            page_links(&format!("/admin/accounts?q={}&amp;", quote(&query)), page, total)
        );
        Ok(admin_page(&session, "Accounts", &body, 200))
    }

    /// The account a page or form names.
    async fn target(&self, id: &str) -> std::result::Result<Account, Stop> {
        let Ok(id) = id.trim().parse::<i64>() else { return Err(pages::error(404, NO_ACCOUNT).into()) };
        let account = self.shared.db.call(move |store| store.account(id)).await?;
        let account = account.filter(|account| account.realm == self.realm.as_bytes());
        account.ok_or_else(|| pages::error(404, NO_ACCOUNT).into())
    }

    async fn account_body(&self, session: &Session, account: &Account, done_: &str, error: &str) -> Result<String> {
        let (id, csrf) = (account.id, csrf_field(session));
        let look = move |store: &mut Store| {
            let boards = (store.boards_of(id)?, store.kept_results(Some(id), 20, 0)?, store.scores_of(id)?);
            Ok((store.friend_count(id)?, store.former_names(id)?, boards))
        };
        let (friends, former, (boards, results, scores)) = self.shared.db.call(look).await?;
        let own = id == session.of.account.id;
        let action = |name: &str, label: &str| {
            format!(
                r#"<form method="post" action="/admin/account" class="inline">{csrf}<input type="hidden" name="id" value="{id}"><input type="hidden" name="do" value="{name}"><button>{label}</button></form>"#
            )
        };
        let mut buttons = action("signout", "Sign out everywhere");
        if !own {
            buttons += &if account.disabled { action("enable", "Enable") } else { action("disable", "Disable") };
            buttons += &if account.admin { action("revoke", "Revoke admin") } else { action("grant", "Make admin") };
        }
        let yes = |is: bool| if is { "yes".to_owned() } else { "no".to_owned() };
        let mut items = rows(&[
            ("Account number", id.to_string()),
            ("Created", clock::stamp(account.created)),
            ("Last name change", clock::stamp(account.nick_changed)),
            ("Password changed", clock::stamp(account.password_changed)),
            ("Admin", yes(account.admin)),
            ("Disabled", yes(account.disabled)),
            ("Game connections now", self.shared.hub.connections_of(id).to_string()),
            ("Friends and requests", friends.to_string()),
        ]);
        if !former.is_empty() {
            let kept: Vec<_> =
                former.iter().map(|(name, until)| format!("{name} (until {})", clock::long_date(*until))).collect();
            items += &rows(&[("Reserved former names", kept.join(", "))]);
        }
        let mut board_card = String::new();
        if !boards.is_empty() || !results.is_empty() || !scores.is_empty() {
            let lines: String = boards
                .iter()
                .map(|(title, board, games, rating)| {
                    format!("<tr><td>{}, board {board}</td><td>{games}</td><td>{rating}</td></tr>", escape(title))
                })
                .collect();
            let mut titles: Vec<&str> = boards.iter().map(|(title, ..)| title.as_str()).collect();
            titles.extend(scores.iter().map(|(title, ..)| title.as_str()));
            titles.sort_unstable();
            titles.dedup();
            let buttons: String = titles
                .iter()
                .map(|title| {
                    format!(
                        r#"<form method="post" action="/admin/boards" class="inline">{csrf}<input type="hidden" name="id" value="{id}"><input type="hidden" name="title" value="{0}"><input type="hidden" name="result" value="all"><button>Remove from every board of {0}</button></form>"#,
                        escape(title)
                    )
                })
                .collect();
            let scores = scores_table(session, id, &scores);
            board_card = format!(
                r#"<section class="card" id="boards"><h2>Leaderboards</h2>
<div class="wide"><table><thead><tr><th>Board</th><th>Games</th><th>Rating</th></tr></thead><tbody>{lines}</tbody></table></div>
{scores}<div class="actions">{buttons}</div>
<h3>Newest results</h3>{}
<p class="hint">Older results are not kept one by one; the totals have them. What is removed cannot be handed in again.</p></section>"#,
                results_table(session, &results)
            );
        }
        let note = if is_deleted(&account.nick) {
            r#"<p class="hint">The player deleted this account. Only its number is left.</p>"#
        } else if own {
            r#"<p class="hint">This is your account: you cannot disable it or revoke your own admin flag.</p>"#
        } else {
            ""
        };
        Ok(format!(
            r#"<h1>{} {}</h1>
{}
{}
<section class="card"><dl>{items}</dl></section>
<section class="card" id="manage"><h2>Manage</h2><div class="actions">{buttons}</div>{note}</section>
<section class="card" id="rename">
<h2>Rename</h2>
<form method="post" action="/admin/account">
{csrf}
<input type="hidden" name="id" value="{id}">
<input type="hidden" name="do" value="rename">
<label for="nick">New username</label>
<input id="nick" name="nick" maxlength="16" required pattern="[A-Za-z][A-Za-z0-9]{{2,15}}" autocomplete="off">
<button>Rename</button>
<p class="hint">3 to 16 letters and digits, starting with a letter. The player's own 30-day rename cooldown is not
changed. A signed-in player keeps the old name until they sign in again. The old name stays reserved for them for a
while ({} days).</p>
</form>
</section>
{board_card}
<p><a href="/admin/accounts">All accounts</a> &middot; <a href="/admin">Admin page</a></p>"#,
            escape(&account.nick),
            tags(account),
            done(done_text(done_)),
            problem(error),
            self.settings.names.keep / DAY
        ))
    }

    pub(super) async fn admin_account(&self, request: &Request) -> Page {
        let session = self.admin_session(request).await?;
        let account = self.target(request.query("id")).await?;
        let body = self.account_body(&session, &account, request.query("done"), "").await?;
        Ok(admin_page(&session, &account.nick, &body, 200))
    }

    pub(super) async fn admin_action(&self, request: &Request) -> Page {
        let session = self.admin_post(request).await?;
        let account = self.target(request.field("id")).await?;
        let (id, admin, what) = (account.id, session.of.account.id, request.field("do").to_owned());
        let mut problem = None;
        match what.as_str() {
            "disable" | "revoke" if id == admin => {
                problem = Some("You cannot do that to your own account.".to_owned());
            }
            "disable" | "signout" => {
                if what == "disable" {
                    self.shared.db.call(move |store| store.set_disabled(id, true)).await?;
                }
                let closed = self.shared.sign_out(id).await?;
                self.record(admin, &what, id, format!("{closed} game connection(s) closed")).await?;
            }
            "enable" => {
                self.shared.db.call(move |store| store.set_disabled(id, false)).await?;
                self.record(admin, &what, id, String::new()).await?;
            }
            "grant" | "revoke" => {
                let grant = what == "grant";
                self.shared.db.call(move |store| store.set_admin(id, grant)).await?;
                self.record(admin, &what, id, String::new()).await?;
            }
            "rename" => {
                let nick = request.field("nick").trim().to_owned();
                problem = self.nick_problem(&nick);
                if problem.is_none() && nick != account.nick {
                    let (new, detail) = (nick.clone(), format!("{} -> {nick}", account.nick));
                    problem = self.give_name(id, new, false).await?.err();
                    if problem.is_none() {
                        self.record(admin, &what, id, detail).await?;
                    }
                }
            }
            _ => return Ok(pages::error(400, "Unknown action.")),
        }
        if let Some(problem) = problem {
            let body = self.account_body(&session, &account, "", &problem).await?;
            return Ok(admin_page(&session, &account.nick, &body, 400));
        }
        Ok(Response::redirect(format!("/admin/account?id={id}&done={what}")))
    }

    async fn record(&self, admin: i64, action: &str, target: i64, detail: String) -> Result<()> {
        let shown = if detail.is_empty() { String::new() } else { format!(" ({detail})") };
        log::info!("admin {admin}: {action} account {target}{shown}");
        let action = action.to_owned();
        self.shared.db.call(move |store| store.log_admin(admin, &action, Some(target), &detail)).await
    }

    pub(super) async fn admin_log(&self, request: &Request) -> Page {
        let session = self.admin_session(request).await?;
        let page = number(request.query("page"));
        let read = move |store: &mut Store| Ok((store.admin_log(PAGE, page * PAGE)?, store.admin_log_count()?));
        let (entries, total) = self.shared.db.call(read).await?;
        let body = format!(
            r#"<h1>Admin log</h1><section class="card">{}<p class="pages">{}</p></section><p><a href="/admin">Back to the admin page</a></p>"#,
            log_table(&entries),
            page_links("/admin/log?", page, total)
        );
        Ok(admin_page(&session, "Admin log", &body, 200))
    }

    /// Whether a title of the database uses the site's accounts, or is not in the configuration any more.
    fn is_ours(&self, title: &str) -> bool {
        self.shared.titles.get(title.as_bytes()).is_none_or(|title| title.realm == self.realm)
    }

    /// The leaderboards of the titles that use the site's accounts: how much there is, and what is disputed.
    pub(super) async fn admin_boards(&self, request: &Request) -> Page {
        let session = self.admin_session(request).await?;
        let page = number(request.query("page"));
        let look = move |store: &mut Store| {
            Ok((
                store.board_sizes()?,
                store.kept_results(None, PAGE, page * PAGE)?,
                store.missing()?,
                store.contradicting(20)?,
            ))
        };
        let (size, disputed, missing, contradicting) = self.shared.db.call(look).await?;
        let items = rows(&[
            ("Places on boards", size.totals.to_string()),
            ("Scores on boards with names", size.scores.to_string()),
            ("Results kept", format!("{} (at most {} for an account)", size.results, self.shared.limits.board_kept)),
            ("Results counted ever", size.ids.to_string()),
            ("Size in the database", megabytes(size.bytes)),
            ("Disputed results", size.disputed.to_string()),
        ]);
        let ours = |title: &str| self.is_ours(title);
        let disputed: Vec<Kept> = disputed.into_iter().filter(|kept| ours(&kept.title)).collect();
        let missing: Vec<Missing> = missing.into_iter().filter(|entry| ours(&entry.title)).collect();
        let body = format!(
            r#"<h1>Leaderboards</h1>
{}
<section class="card" id="size"><dl>{items}</dl></section>
<section class="card" id="missing">
<h2>Not counted at present</h2>
<p class="hint">Results of contents or boards that the server's configuration does not list, and how often they came. If one
belongs to a version of the game, add it to <code>board_contents</code> or <code>boards</code>: the games keep these
results for a time and hand them in again.</p>
{}
</section>
<section class="card" id="disputed">
<h2>Disputed results</h2>
<p class="hint">Machines that played the same game reported different results. One of them is wrong or changed; the server
does not know which. They count until you remove them, or stay for good when you mark them as fine. An account that
contradicts many others is itself a sign: "These are fine" takes everything off this list that only its machine says.</p>
{}
{}
<p class="pages">{}</p>
</section>
<p><a href="/admin">Back to the admin page</a></p>"#,
            done(done_text(request.query("done"))),
            missing_table(&missing),
            contradicting_table(&session, &contradicting),
            results_table(&session, &disputed),
            page_links("/admin/boards?", page, size.disputed)
        );
        Ok(admin_page(&session, "Leaderboards", &body, 200))
    }

    /// Takes a result, or everything an account has on a title's boards, away; or says that a disputed one is fine, or
    /// all that only one account contradicts.
    pub(super) async fn admin_board_action(&self, request: &Request) -> Page {
        let session = self.admin_post(request).await?;
        let account = self.target(request.field("id")).await?;
        let (id, admin, name) = (account.id, session.of.account.id, request.field("title").to_owned());
        if request.field("result") == "all" {
            let from = name.clone();
            let boards = self.shared.db.call(move |store| store.remove_from_boards(&from, id)).await?;
            self.record(admin, "remove from boards", id, format!("{name}: {boards} board(s)")).await?;
            return Ok(Response::redirect(format!("/admin/account?id={id}&done=boards")));
        }
        if request.field("result") == "score" {
            let (from, board) = (name.clone(), request.field("board").to_owned());
            let shown: String = board.chars().take(32).collect();
            if !self.shared.db.call(move |store| store.remove_score(&from, &board, id)).await? {
                return Ok(pages::error(404, "There is no such score (any more)."));
            }
            self.record(admin, "remove score", id, format!("{name}: {shown}")).await?;
            return Ok(Response::redirect(format!("/admin/account?id={id}&done=result")));
        }
        if request.field("result") == "against" {
            let many = self.shared.db.call(move |store| store.settle_against(id)).await?;
            self.record(admin, "results are fine", id, format!("{many} that only this account contradicts")).await?;
            return Ok(Response::redirect("/admin/boards?done=fine"));
        }
        let title = self.shared.titles.get(name.as_bytes()).filter(|title| title.boards.is_some()).cloned();
        let (Some(title), Some(result)) = (title, random::unhex(request.field("result"))) else {
            return Ok(pages::error(400, "There is no such result."));
        };
        let shown = random::hex(&result);
        if request.field("what") == "fine" {
            if !self.shared.db.call(move |store| store.settle(&title.name, id, &result)).await? {
                return Ok(pages::error(404, "There is no such result (any more)."));
            }
            self.record(admin, "result is fine", id, format!("{name}: {shown}")).await?;
            return Ok(Response::redirect("/admin/boards?done=fine"));
        }
        let job = move |store: &mut Store| match &title.boards {
            Some(boards) => store.remove_result(&title.name, boards, id, &result),
            None => Ok(false),
        };
        if !self.shared.db.call(job).await? {
            return Ok(pages::error(404, "There is no such result (any more)."));
        }
        self.record(admin, "remove result", id, format!("{name}: {shown}")).await?;
        Ok(Response::redirect(format!("/admin/account?id={id}&done=result")))
    }
}
