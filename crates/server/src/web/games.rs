// SPDX-License-Identifier: MIT
//! The game list, a page for each game with its open games and achievements, and the achievements' pictures.

use super::http::{Request, Response, escape, quote};
use super::pages::{Layout, player_link};
use super::{Page, Site, no_page};
use crate::core::store::{Audience, Store};
use crate::services::activity;
use crate::titles::Title;
use crate::titles::about::{Achievement, Grade, OpenGame};
use crate::{Result, lock};
use std::collections::HashMap;
use std::fmt::Write;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Open games on one page.
const ROWS: usize = 50;
/// How long a list of open games is shown before it is made again: many visitors cost no more than one.
const LISTED: Duration = Duration::from_secs(5);
/// Seconds after which the page loads again by itself.
const REFRESH: u32 = 30;
/// Names of players that a game's page shows at most.
const NAMES: usize = 100;

/// A title's open games for the page.
pub struct Listed {
    made: Instant,
    /// Whose host is known first, then whoever can still come in, then the fuller ones.
    games: Vec<OpenGame>,
    private: usize,
    /// Matches that run, as far as the server knows.
    matches: usize,
}

/// Accounts with their names.
type Players = Arc<Vec<(i64, String)>>;
/// The players of each title who show it to everybody, and when that was asked.
pub type PublicPlayers = HashMap<String, (Instant, Players)>;

/// "1 player", "3 players".
pub fn count(number: usize, one: &str) -> String {
    format!("{number} {one}{}", if number == 1 { "" } else { "s" })
}

/// The text of a row's cell; what no row says gets no column.
struct Column {
    name: &'static str,
    /// As a page's text.
    cell: fn(&OpenGame) -> String,
}

const COLUMNS: [Column; 7] = [
    Column { name: "Host", cell: host },
    Column { name: "Players", cell: players },
    Column { name: "Mode", cell: |game| escape(&game.mode) },
    Column { name: "Map", cell: place },
    Column { name: "Rules", cell: |game| escape(&game.notes.join(", ")) },
    Column { name: "State", cell: |game| format!(r#"<span class="state {0}">{0}</span>"#, game.state()) },
    Column { name: "Version", cell: |game| escape(&game.version) },
];

fn host(game: &OpenGame) -> String {
    let lock = if game.locked { r#" <span class="tag">Password</span>"# } else { "" };
    let name = if game.host.is_empty() { "A player" } else { &game.host };
    format!("{}{lock}", escape(name))
}

fn players(game: &OpenGame) -> String {
    let computers = match game.computers {
        Some(0) => String::new(),
        Some(number) => format!(" + {}", count(number as usize, "computer")),
        None if game.with_computers => " + computers".into(),
        None => String::new(),
    };
    format!("{} / {}{computers}", game.players, game.places)
}

fn place(game: &OpenGame) -> String {
    [escape(&game.place).as_str(), if game.starred { "*" } else { "" }].join(" ").trim().to_owned()
}

impl Site {
    /// The titles that these accounts are for: those of the site.
    pub(super) fn titles(&self) -> impl Iterator<Item = &Arc<Title>> {
        self.shared.titles.iter().filter(|title| title.realm == self.realm && title.website)
    }

    fn title(&self, slug: &str) -> Option<&Arc<Title>> {
        self.titles().find(|title| title.about.slug == slug)
    }

    /// What the title's hosts report now, made at most every few seconds. Hosts write what they like: a name counts
    /// only when such a player has a room, and only once; the numbers stay in the title's bounds.
    fn listed(&self, title: &Title) -> Arc<Listed> {
        let mut known = lock(&self.open_games);
        if let Some(listed) = known.get(&title.name).filter(|listed| listed.made.elapsed() < LISTED) {
            return Arc::clone(listed);
        }
        let hub = &self.shared.hub;
        let mut games = self.shared.directory.open_games(title, &hub.refused_hosts(title));
        let most = u32::try_from(title.players).unwrap_or(u32::MAX);
        let mut hosts = hub.hosts(&title.name);
        for game in &mut games {
            if !hosts.remove(&game.host.to_lowercase()) {
                game.host.clear();
            }
            game.places = game.places.min(most);
            game.players = game.players.min(game.places);
            game.computers = game.computers.map(|computers| computers.min(most));
        }
        let all = games.len();
        games.retain(|game| !game.private);
        let private = all - games.len();
        // Stable: of two alike, the one that has waited longer stays first.
        games
            .sort_by_key(|game| (game.host.is_empty(), !game.joinable(), game.locked, std::cmp::Reverse(game.players)));
        let running = games.iter().filter(|game| game.running == Some(true)).count();
        let matches = running.max(hub.matches(&title.name));
        let listed = Arc::new(Listed { made: Instant::now(), games, private, matches });
        known.insert(title.name.clone(), Arc::clone(&listed));
        listed
    }

    /// "3 players online, 1 open game" as a line; what there is none of is not said.
    fn totals(&self, title: &Title) -> String {
        let (accounts, guests) = self.shared.hub.players(&title.name);
        let players = accounts.len() + guests;
        let games = if title.services.list { self.listed(title).games.len() } else { 0 };
        let some = [(players, "player", " online"), (games, "open game", "")];
        let some = some.into_iter().filter(|(number, ..)| *number > 0);
        let some: Vec<String> = some.map(|(number, one, more)| count(number, one) + more).collect();
        if !some.is_empty() {
            return format!("<p class=\"live\">{}</p>\n", some.join(", "));
        }
        let quiet = if title.about.coming_soon || !title.services.list { "" } else { "Nobody online right now" };
        format!("<p class=\"live quiet\">{quiet}</p>\n")
    }

    /// The card of a game on the list. `level`: of its heading.
    pub(super) fn game_card(&self, title: &Title, level: u8) -> String {
        let about = &title.about;
        let more = if title.services.list { "Open games and more" } else { "Achievements and more" };
        let mut links = format!(r#"<a href="/games/{}">{more}</a>"#, quote(&about.slug));
        links.push_str(&outside(title));
        format!(
            r#"<li class="card game">
<h{level}{}>{}<span><a href="/games/{}">{}</a>{}</span></h{level}>
{}{}{}<p class="links">{links}</p>
</li>
"#,
            if about.logo.is_some() { r#" class="named""# } else { "" },
            icon(title, 56),
            quote(&about.slug),
            escape(&title.label),
            soon(title),
            paragraph(&about.text),
            platforms(&about.platforms),
            self.totals(title),
        )
    }

    pub(super) async fn game_list(&self, request: &Request) -> Page {
        let session = self.session(request).await?;
        let cards: String = self.titles().map(|title| self.game_card(title, 2)).collect();
        let body = format!(
            "<h1>Games</h1>\n<p>One account works for all of them. You make it in a game.</p>\n<ul class=\"games\">\n{cards}</ul>"
        );
        Ok(Layout::new("Games", session.as_ref()).at("/games").html(&body))
    }

    /// `/games/SLUG` and `/games/SLUG/PICTURE.png`.
    pub(super) async fn game(&self, request: &Request, path: &str) -> Page {
        let (slug, picture) = path.split_once('/').map_or((path, None), |(slug, rest)| (slug, Some(rest)));
        let Some(title) = self.title(slug) else { return Ok(no_page()) };
        if let Some(picture) = picture {
            if picture == "icon.png" && !title.about.icon.is_empty() {
                return Ok(Response::file(&title.about.icon, "image/png"));
            }
            let all = title.module.about().achievements;
            let one = picture.strip_suffix(".png").and_then(|id| all.iter().find(|one| one.id == id));
            return Ok(one.map_or_else(no_page, |one| Response::file(one.picture, "image/png")));
        }
        let session = self.session(request).await?;
        let viewer = session.as_ref().map_or(0, |session| session.of.account.id);
        let still = request.query("refresh") == "off";
        let about = &title.about;
        let mut body = format!(
            "<h1 class=\"game-name{}\">{}<span>{}{}</span></h1>\n{}{}{}",
            if about.logo.is_some() { " named" } else { "" },
            icon(title, 72),
            escape(&title.label),
            soon(title),
            paragraph(&about.text),
            platforms(&about.platforms),
            project(title)
        );
        let links = outside(title);
        if !links.is_empty() {
            let _ = writeln!(body, r#"<p class="links">{links}</p>"#);
        }
        if title.services.list {
            body.push_str(&self.browser(title, request, still));
        } else {
            body.push_str(&self.totals(title));
        }
        body.push_str(&self.players_here(title, viewer).await?);
        body.push_str(&achievements(title));
        let page = Layout::new(&title.label, session.as_ref()).at("/games");
        Ok(if still || !title.services.list { page } else { page.again(REFRESH) }.html(&body))
    }

    /// The open games of a title.
    fn browser(&self, title: &Title, request: &Request, still: bool) -> String {
        let listed = self.listed(title);
        let (accounts, guests) = self.shared.hub.players(&title.name);
        let numbers = [
            (accounts.len() + guests, if accounts.len() + guests == 1 { "player online" } else { "players online" }),
            (listed.games.len(), if listed.games.len() == 1 { "open game" } else { "open games" }),
            (listed.matches, if listed.matches == 1 { "match running" } else { "matches running" }),
        ];
        let some = numbers.iter().filter(|(number, _)| *number > 0);
        let numbers: String = some.map(|(number, what)| format!("<li><b>{number}</b> {what}</li>")).collect();
        let numbers = if numbers.is_empty() { numbers } else { format!("<ul class=\"numbers\">{numbers}</ul>\n") };
        let last = listed.games.len().saturating_sub(1) / ROWS;
        let page = request.query("page").parse().unwrap_or(0).min(last);
        let address = |page: usize, still: bool| {
            let words = [(page > 0).then(|| format!("page={page}")), still.then(|| "refresh=off".into())];
            let words = words.into_iter().flatten().collect::<Vec<_>>().join("&amp;");
            format!("/games/{}?{words}#open", quote(&title.about.slug))
        };
        let mut more = String::new();
        if last > 0 {
            let _ = write!(more, r#"<nav class="pages" aria-label="Pages of open games">"#);
            if page > 0 {
                let _ = write!(more, r#"<a href="{}">Previous</a> "#, address(page - 1, still));
            }
            let _ = write!(more, "Page {} of {} ", page + 1, last + 1);
            if page < last {
                let _ = write!(more, r#"<a href="{}">Next</a>"#, address(page + 1, still));
            }
            more.push_str("</nav>\n");
        }
        let mut hint = String::new();
        if listed.private > 0 {
            let _ = write!(hint, "And {}, only for invited players. ", count(listed.private, "private game"));
        }
        if listed.games.iter().any(|game| game.starred) {
            let _ = write!(hint, "* {}. ", escape(title.module.star()));
        }
        if !title.region.is_empty() {
            let _ = write!(hint, "Region: {}. ", escape(&title.region));
        }
        let hint = if hint.is_empty() { hint } else { format!("<p class=\"hint\">{}</p>\n", hint.trim_end()) };
        let renew = if still {
            format!(
                r#"<a href="{}">Refresh</a> <a href="{}">Refresh by itself</a>"#,
                address(page, true),
                address(page, false)
            )
        } else {
            format!(r#"Refreshes every {REFRESH} seconds. <a href="{}">Stop</a>"#, address(page, true))
        };
        let table = if listed.games.is_empty() {
            r#"<p class="empty">Nobody has a game open right now. Start one: others see it here and in the game.</p>
"#
            .into()
        } else {
            rows(&listed.games[page * ROWS..listed.games.len().min((page + 1) * ROWS)])
        };
        format!(
            r#"<section class="card" id="open">
<h2>Open games</h2>
{numbers}{table}{more}{hint}<p class="hint">{renew}</p>
</section>
"#
        )
    }

    /// Who plays a title and shows it to everybody, by name; asked as rarely as the open games.
    async fn public_players(&self, title: &Title) -> Result<Players> {
        {
            let mut known = lock(&self.public_players);
            // Whoever comes while it is asked sees the old ones: many visitors at once ask only once.
            match known.get_mut(&title.name) {
                Some((made, players)) if made.elapsed() < LISTED => return Ok(Arc::clone(players)),
                Some((made, _)) => *made = Instant::now(),
                None => _ = known.insert(title.name.clone(), (Instant::now(), Players::default())),
            }
        }
        let (accounts, _) = self.shared.hub.players(&title.name);
        let (hub, name) = (Arc::clone(&self.shared.hub), title.name.clone());
        let job = move |store: &mut Store| {
            let mut players = Vec::new();
            for account in accounts {
                if players.len() < NAMES
                    && store.audience(account)? == Audience::Everybody
                    && activity::may_see(store, 0, account)?
                    && hub.now(account, false).iter().any(|now| now.title == name)
                    && let Some(known) = store.account(account)?
                {
                    players.push((account, known.nick));
                }
            }
            Ok(players)
        };
        let players = Arc::new(self.shared.db.call(job).await?);
        lock(&self.public_players).insert(title.name.clone(), (Instant::now(), Arc::clone(&players)));
        Ok(players)
    }

    /// The players of a title that this visitor may see by name.
    async fn players_here(&self, title: &Title, viewer: i64) -> Result<String> {
        let public = self.public_players(title).await?;
        let (hub, name) = (Arc::clone(&self.shared.hub), title.name.clone());
        let job = move |store: &mut Store| {
            let mut names = Vec::new();
            for (account, nick) in public.iter() {
                if viewer == 0 || activity::may_see(store, viewer, *account)? {
                    names.push(nick.clone());
                }
            }
            if viewer != 0 {
                for friend in activity::of_friends(store, &hub, viewer)? {
                    let now = friend.seen.map_or_else(Vec::new, |seen| seen.now);
                    if now.iter().any(|now| now.title == name) {
                        names.push(friend.nick);
                    }
                }
            }
            Ok(names)
        };
        let mut names = self.shared.db.call(job).await?;
        if names.is_empty() {
            return Ok(String::new());
        }
        names.sort_by_cached_key(|name| name.to_lowercase());
        names.dedup();
        let names: Vec<String> = names.iter().map(|name| player_link(name)).collect();
        Ok(format!(
            "<section class=\"card\">\n<h2>Playing now</h2>\n<p>{}</p>\n<p class=\"hint\">{} show it to everybody.</p>\n\
             </section>\n",
            names.join(", "),
            if viewer == 0 { "Players who" } else { "Your friends, and players who" }
        ))
    }
}

fn rows(games: &[OpenGame]) -> String {
    let columns = COLUMNS.iter().filter(|column| games.iter().any(|game| !(column.cell)(game).is_empty()));
    let columns: Vec<&Column> = columns.collect();
    let head: String = columns.iter().map(|column| format!(r#"<th scope="col">{}</th>"#, column.name)).collect();
    let mut body = String::new();
    for game in games {
        body.push_str("<tr>");
        for column in &columns {
            let _ = write!(body, r#"<td data-name="{}">{}</td>"#, column.name, (column.cell)(game));
        }
        body.push_str("</tr>\n");
    }
    format!("<table class=\"stack open\">\n<thead><tr>{head}</tr></thead>\n<tbody>\n{body}</tbody></table>\n")
}

fn paragraph(text: &str) -> String {
    if text.is_empty() { String::new() } else { format!("<p>{}</p>\n", escape(text)) }
}

fn platforms(names: &str) -> String {
    let items: String = names
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(|name| format!("<li>{}</li>", escape(name)))
        .collect();
    if items.is_empty() { items } else { format!("<ul class=\"platforms\" aria-label=\"Platforms\">{items}</ul>\n") }
}

fn soon(title: &Title) -> &'static str {
    if title.about.coming_soon { r#" <span class="tag soon">Coming soon</span>"# } else { "" }
}

/// The title's picture beside its name, or the name's first letter. `size`: its pixels on the page.
pub fn icon(title: &Title, size: u32) -> String {
    let about = &title.about;
    if about.icon.is_empty() {
        let letter: String =
            title.label.chars().find(|c| c.is_alphanumeric()).into_iter().flat_map(char::to_uppercase).collect();
        return format!(r#"<span class="icon size{size}" aria-hidden="true">{}</span>"#, escape(&letter));
    }
    if let Some((width, height)) = about.logo {
        return format!(
            r#"<img class="logo size{size}" src="/games/{}/icon.png?v={}" alt="" width="{width}" height="{height}">"#,
            quote(&about.slug),
            about.pictures
        );
    }
    format!(
        r#"<img class="icon" src="/games/{}/icon.png?v={}" alt="" width="{size}" height="{size}">"#,
        quote(&about.slug),
        about.pictures
    )
}

/// What the game is played with, and that this is not its owners' work.
fn project(title: &Title) -> String {
    let about = &title.about;
    if about.project.is_empty() {
        return String::new();
    }
    let name = escape(&about.project);
    let name = if about.repo.is_empty() || about.coming_soon {
        format!("<b>{name}</b>")
    } else {
        format!(r#"<a href="{}" rel="noopener">{name}</a>"#, escape(&about.repo))
    };
    format!(
        "<p>You play it with {name}, an open-source project that ports it to today's machines. It needs your own copy \
         of the game, and it is not affiliated with the game's owners.</p>\n"
    )
}

/// The links that lead away. A game that is not out has none.
fn outside(title: &Title) -> String {
    let about = &title.about;
    let link = |to: &str, text: &str| {
        if to.is_empty() || about.coming_soon {
            return String::new();
        }
        format!(r#" <a href="{}" rel="noopener">{text}</a>"#, escape(to))
    };
    link(&about.download, "Download") + &link(&about.repo, "Source code")
}

/// The picture and the texts of an achievement, with what else belongs to it. Nobody reads what a hidden one is
/// before earning it.
pub fn achievement(title: &Title, one: &Achievement, earned: bool, more: &str) -> String {
    let secret = one.hidden && !earned;
    let (name, text) = if secret { ("Hidden", "Earn it to see what it is.") } else { (one.title, one.text) };
    let picture = if secret {
        "/static/icon.png".into()
    } else {
        format!("/games/{}/{}.png?v={}", quote(&title.about.slug), quote(one.id), title.about.pictures)
    };
    let grade = one.grade.filter(|_| !secret).map_or("", Grade::badge);
    format!(
        r#"<li class="{}"><img src="{picture}" alt="" width="72" height="72" loading="lazy"><div><b>{}</b>{grade}<p>{}</p>{more}</div></li>
"#,
        if earned { "earned" } else { "open" },
        escape(name),
        escape(text)
    )
}

fn achievements(title: &Title) -> String {
    let about = title.module.about();
    if about.achievements.is_empty() {
        return String::new();
    }
    let items: String = about.achievements.iter().map(|one| achievement(title, one, !one.hidden, "")).collect();
    format!(
        "<section class=\"card\" id=\"achievements\">\n<h2>{}</h2>\n<ul class=\"achievements\">\n{items}</ul>\n{}</section>\n",
        count(about.achievements.len(), "achievement"),
        notice(about.notice)
    )
}

pub fn notice(text: &str) -> String {
    if text.is_empty() { String::new() } else { format!("<p class=\"hint\">{}</p>\n", escape(text)) }
}
