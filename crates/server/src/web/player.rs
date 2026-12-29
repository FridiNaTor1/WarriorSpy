// SPDX-License-Identifier: MIT
//! A player's page and the friends page.

use super::games::{achievement, count, icon, notice};
use super::http::{Request, Response, escape, quote, unquote};
use super::pages::{Layout, csrf_field, done, player_link, problem};
use super::{Page, Session, Site};
use crate::core::store::achievements::{self, Progress};
use crate::core::store::{Audience, Relation, RequestResult, Store};
use crate::core::{clock, rules};
use crate::services::activity::{self, Friend, Seen};
use crate::services::friends;
use crate::services::hub::{Doing, Now};
use crate::titles::Title;
use crate::{Result, lock};
use std::fmt::Write;
use std::sync::Arc;

/// The same for a name that nobody has and for a player who does not show the page.
const NOBODY: &str = "There is no such player, or they do not show their page to you.";
/// The same for a name that nobody has and for a player who refuses.
const NO_REQUEST: &str = "There is no such player, or they take no friend requests from you.";
/// Also for a number that no account has.
const CHANGED: &str = "The list has changed meanwhile.";
const TOO_OFTEN: &str = "That was a lot at once. Wait a moment and try again.";

/// No achievement is older than this (2020).
const BELIEVED: i64 = 1_577_836_800;

/// "3 h 20 min".
fn duration(seconds: i64) -> String {
    match (seconds / 3600, seconds % 3600 / 60) {
        (0, 0) => "less than a minute".into(),
        (0, minutes) => format!("{minutes} min"),
        (hours, 0) => format!("{hours} h"),
        (hours, minutes) => format!("{hours} h {minutes} min"),
    }
}

/// "5 minutes ago", and after a day the date.
fn ago(time: i64) -> String {
    let passed = clock::unix() - time;
    match passed {
        ..120 => "just now".into(),
        120..3600 => format!("{} minutes ago", passed / 60),
        3600..86_400 => format!("{} ago", count((passed / 3600) as usize, "hour")),
        _ => clock::long_date(time),
    }
}

impl Site {
    /// What a player does now, as a page's text.
    fn doing(&self, now: &Now, own_name: &str) -> String {
        let title = self.shared.titles.get(now.title.as_bytes());
        let label = title.map_or(now.title.as_str(), |title| &title.label);
        let about = title.map(|title| title.module.about());
        let mode = about.map_or("", |about| about.mode(&now.playing.mode));
        let place = about.map_or("", |about| match about.place(&now.playing.place) {
            "" if now.crc != 0 => about.place_by_crc(now.crc),
            known => known,
        });
        let mut what = match now.playing.doing {
            Doing::Menus => "in the menus".to_owned(),
            Doing::Lobby if now.host == own_name => "hosting a lobby".into(),
            Doing::Lobby if !now.host.is_empty() => format!("in {}'s lobby", now.host),
            Doing::Lobby => "in a lobby".into(),
            Doing::Match => match (mode, place) {
                ("", "") => "in a match".into(),
                (mode, "") => mode.into(),
                ("", place) => place.into(),
                (mode, place) => format!("{mode}, {place}"),
            },
        };
        if now.playing.doing == Doing::Lobby && !(mode.is_empty() && place.is_empty()) {
            let _ = write!(
                what,
                " ({})",
                [mode, place].into_iter().filter(|t| !t.is_empty()).collect::<Vec<_>>().join(", ")
            );
        }
        format!(
            r#"<span class="online">Playing <b>{}</b></span>: {}, for {}"#,
            escape(label),
            escape(&what),
            duration(now.seconds.cast_signed())
        )
    }

    /// The games of a player with their achievements: played before, or for the first time now.
    fn games_of(&self, seen: &Seen, records: &[(Arc<Title>, Vec<Progress>)]) -> String {
        let place = |title: &Title| seen.played.iter().position(|record| record.title == title.name);
        let playing = |title: &Title| seen.now.iter().find(|now| now.title == title.name);
        let mut games: Vec<_> = records
            .iter()
            .filter(|(title, known)| place(title).is_some() || playing(title).is_some() || !known.is_empty())
            .collect();
        games.sort_by_key(|(title, _)| (playing(title).is_none(), place(title).unwrap_or(usize::MAX)));
        let mut out = String::new();
        for (title, records) in games {
            let all = title.module.about().achievements;
            let record = place(title).map(|at| &seen.played[at]);
            let now = playing(title);
            // The time of this session is added only from time to time.
            let seconds = record.map_or(0, |record| record.seconds).max(now.map_or(0, |now| now.seconds.cast_signed()));
            let last = match (now, record) {
                (Some(_), _) => "now".into(),
                (None, Some(record)) => ago(record.last),
                (None, None) => "not online".into(),
            };
            let _ = write!(
                out,
                r#"<section class="card">
<h2 class="game-name">{}<a href="/games/{}">{}</a></h2>
<dl><dt>Played</dt><dd>{}</dd><dt>Last played</dt><dd>{last}</dd></dl>
"#,
                icon(title, 40),
                quote(&title.about.slug),
                escape(&title.label),
                duration(seconds),
            );
            if !all.is_empty() {
                let earned = records.iter().filter(|one| one.earned != 0).count();
                let _ = write!(
                    out,
                    r#"<h3 id="{0}">Achievements: {earned} of {1}</h3>
<progress max="{1}" value="{earned}">{earned} of {1}</progress>
<ul class="achievements">
"#,
                    escape(&title.name),
                    all.len()
                );
                let known = |number: u8| records.iter().find(|one| one.number == number).copied();
                let mut order: Vec<_> = all.iter().map(|one| (one, known(one.number))).collect();
                // Earned ones first, the latest on top.
                order.sort_by_key(|(_, known)| std::cmp::Reverse(known.map_or(0, |known| known.earned)));
                for (one, known) in order {
                    let known = known.unwrap_or(Progress { number: one.number, earned: 0, progress: 0 });
                    let earned = known.earned != 0;
                    // A machine without a clock begins somewhere in the past: no day is better than a wrong one.
                    let more = if earned && known.earned < BELIEVED {
                        "<small>Earned</small>".into()
                    } else if earned {
                        format!(r#"<small>Earned {}</small>"#, clock::long_date(known.earned))
                    } else if one.goal > 1 && !one.hidden {
                        let now = known.progress.min(one.goal);
                        format!(
                            r#"<small>{now} of {0}</small><progress max="{0}" value="{now}">{now} of {0}</progress>"#,
                            one.goal
                        )
                    } else {
                        "<small>Not yet</small>".into()
                    };
                    out.push_str(&achievement(title, one, earned, &more));
                }
                let _ = write!(out, "</ul>\n{}", notice(title.module.about().notice));
            }
            out.push_str("</section>\n");
        }
        if out.is_empty() {
            out.push_str(r#"<p class="empty">No game played here yet.</p>"#);
        }
        out
    }

    /// `/player/NAME`.
    pub(super) async fn player(&self, request: &Request, name: &str) -> Page {
        let session = self.session(request).await?;
        let viewer = session.as_ref().map_or(0, |session| session.of.account.id);
        let name = unquote(name);
        let (realm, hub) = (self.realm.clone(), Arc::clone(&self.shared.hub));
        let titles: Vec<Arc<Title>> = self.titles().cloned().collect();
        let job = move |store: &mut Store| {
            let known = if rules::is_game_nick(&name) { store.find(&realm, &name)? } else { None };
            let Some(known) = known else { return Ok(None) };
            let Some(seen) = activity::of(store, &hub, viewer, known.id)? else { return Ok(None) };
            let mut records = Vec::new();
            for title in titles {
                let of = achievements::progress(store.connection(), &title.name, title.module.about(), known.id)?;
                records.push((title, of));
            }
            let mut friends = Vec::new();
            for friend in if viewer == known.id { activity::of_friends(store, &hub, viewer)? } else { Vec::new() } {
                let mut earned = 0;
                for (title, _) in &records {
                    let (name, about) = (&title.name, title.module.about());
                    earned +=
                        activity::earned(&achievements::progress(store.connection(), name, about, friend.account)?);
                }
                friends.push((friend, earned));
            }
            Ok(Some((known, seen, records, friends, store.audience(viewer)?)))
        };
        let Some((known, seen, records, list, audience)) = self.shared.db.call(job).await? else {
            let more = if session.is_some() {
                r#"<p><a href="/friends">Your friends</a></p>"#
            } else {
                r#"<p>If it is a friend's page, <a href="/login">sign in</a> to see it.</p>"#
            };
            let body = format!("<h1>Not Found</h1>\n{}{more}", problem(NOBODY));
            return Ok(Layout::new("Not Found", session.as_ref()).status(404).html(&body));
        };
        let own = viewer == known.id;
        let now = if seen.now.is_empty() {
            "Not playing now.".into()
        } else {
            seen.now.iter().map(|now| self.doing(now, &known.nick)).collect::<Vec<_>>().join("<br>")
        };
        let mut body = format!("<h1>{}</h1>\n<p class=\"now\">{now}</p>\n", escape(&known.nick));
        if own {
            let _ = write!(
                body,
                r#"<p class="hint">{} this page. <a href="/account#privacy">Change</a></p>
<section class="card" id="friends">
<h2>Friends</h2>
{}<p class="links"><a href="/friends">Add or manage friends</a></p>
</section>
"#,
                match audience {
                    Audience::Friends => "Your friends can see",
                    Audience::Everybody => "Everybody can see",
                    Audience::Nobody => "Nobody else can see",
                },
                self.friends_table(&list)
            );
        }
        body.push_str(&self.games_of(&seen, &records));
        let place = if own { format!("/player/{}", quote(&known.nick)) } else { String::new() };
        Ok(Layout::new(&known.nick, session.as_ref()).at(&place).html(&body))
    }

    /// What friends play now or played last, for how long, and how many achievements they have.
    fn friends_table(&self, friends: &[(Friend, usize)]) -> String {
        if friends.is_empty() {
            return "<p class=\"empty\">No friends yet. Add them in a game or here.</p>\n".into();
        }
        let mut rows = String::new();
        for (friend, earned) in friends {
            let (doing, last, played) = match &friend.seen {
                None => ("Shows nothing".into(), String::new(), String::new()),
                Some(seen) => {
                    let label = |name: &str| {
                        let title = self.shared.titles.get(name.as_bytes());
                        escape(title.map_or(name, |title| &title.label))
                    };
                    let last = seen.played.first();
                    let total: i64 = seen.played.iter().map(|record| record.seconds).sum();
                    (
                        seen.now.first().map_or("Not playing".into(), |now| self.doing(now, &friend.nick)),
                        match (seen.now.first(), last) {
                            (Some(now), _) => format!("{}, now", label(&now.title)),
                            (None, Some(last)) => format!("{}, {}", label(&last.title), ago(last.last)),
                            (None, None) => String::new(),
                        },
                        if last.is_some() { duration(total) } else { String::new() },
                    )
                }
            };
            let earned = if friend.seen.is_some() && *earned > 0 { earned.to_string() } else { String::new() };
            let name = if friend.seen.is_some() { player_link(&friend.nick) } else { escape(&friend.nick) };
            let _ = writeln!(
                rows,
                r#"<tr><td data-name="Name">{name}</td><td data-name="Now">{doing}</td><td data-name="Last played">{last}</td><td data-name="Played">{played}</td><td data-name="Earned">{earned}</td></tr>"#
            );
        }
        format!(
            "<table class=\"stack\">\n<thead><tr><th scope=\"col\">Name</th><th scope=\"col\">Now</th>\
             <th scope=\"col\">Last played</th><th scope=\"col\">Played</th><th scope=\"col\">Achievements</th></tr></thead>\n<tbody>\n{rows}</tbody></table>\n"
        )
    }

    pub(super) async fn friends(&self, request: &Request) -> Page {
        let Some(session) = self.session(request).await? else { return Ok(Response::redirect("/login")) };
        let done = match request.query("done") {
            "add" => "Your request was sent.",
            "accept" => "You are friends now.",
            "reject" => "The request was declined.",
            "remove" => "The entry was removed.",
            "block" => "The player was blocked: no requests, no invites, and they do not see your page.",
            "unblock" => "The player is not blocked any more.",
            _ => "",
        };
        self.friends_page(&session, done, "", "", 200).await
    }

    async fn friends_page(&self, session: &Session, done_text: &str, error: &str, typed: &str, status: u16) -> Page {
        let id = session.of.account.id;
        let job = move |store: &mut Store| {
            let mut list = Vec::new();
            for (other, name, relation) in store.friend_list(id)? {
                list.push((other, name, relation, activity::may_see(store, id, other)?));
            }
            Ok((list, store.refused_by(id)?))
        };
        let (list, refused) = self.shared.db.call(job).await?;
        let csrf = csrf_field(session);
        let buttons = |id: i64, actions: &[(&str, &str)]| {
            let buttons: String = actions
                .iter()
                .map(|(action, label)| {
                    format!(r#"<button name="what" value="{action}" class="small">{label}</button>"#)
                })
                .collect();
            format!(
                r#"<form method="post" action="/friends" class="actions">{csrf}<input type="hidden" name="id" value="{id}">{buttons}</form>"#
            )
        };
        let part = |heading: &str, empty: &str, entries: Vec<(i64, &str, bool)>, actions: &[(&str, &str)]| {
            if entries.is_empty() && empty.is_empty() {
                return String::new();
            }
            let rows: String = entries
                .iter()
                .map(|(id, name, visible)| {
                    let shown = if *visible { player_link(name) } else { escape(name) };
                    format!("<li><span>{shown}</span>{}</li>\n", buttons(*id, actions))
                })
                .collect();
            let rows = if rows.is_empty() {
                format!("<p class=\"empty\">{empty}</p>\n")
            } else {
                format!("<ul class=\"people\">\n{rows}</ul>\n")
            };
            format!("<section class=\"card\">\n<h2>{heading}</h2>\n{rows}</section>\n")
        };
        let of = |wanted: Relation| -> Vec<(i64, &str, bool)> {
            let some = list.iter().filter(|(_, _, relation, _)| *relation == wanted);
            some.map(|(id, name, _, visible)| (*id, name.as_str(), *visible)).collect()
        };
        let body = format!(
            r#"<h1>Friends</h1>
{}<section class="card">
<h2>Add a friend</h2>
{}<form method="post" action="/friends">
{csrf}
<label for="nick">Username</label>
<input id="nick" name="nick" value="{}" maxlength="30" autocomplete="off" autocapitalize="none" required>
<button name="what" value="add">Send a request</button>
</form>
</section>
{}{}{}{}"#,
            done(done_text),
            problem(error),
            escape(typed),
            part(
                "Requests to you",
                "",
                of(Relation::Received),
                &[("accept", "Accept"), ("reject", "Decline"), ("block", "Block")]
            ),
            part(
                &format!("Your friends ({})", of(Relation::Friend).len()),
                "No friends yet.",
                of(Relation::Friend),
                &[("remove", "Remove"), ("block", "Block")]
            ),
            part("Your requests", "", of(Relation::Sent), &[("remove", "Take back")]),
            part(
                "Blocked",
                "",
                refused.iter().map(|(id, name)| (*id, name.as_str(), false)).collect(),
                &[("unblock", "Unblock")]
            ),
        );
        Ok(Layout::new("Friends", Some(session)).at("/friends").status(status).html(&body))
    }

    /// Everything the friends page does, with the same limit as the games' commands.
    pub(super) async fn friends_action(&self, request: &Request) -> Page {
        let session = self.authorised(request).await?;
        let me = session.of.account.id;
        if !lock(&self.shared.friend_ops).take(me, 1.0) {
            return self.friends_page(&session, "", TOO_OFTEN, "", 429).await;
        }
        let what = request.field("what").to_owned();
        let (nick, id) = (request.field("nick").trim().to_owned(), request.field("id").parse::<i64>().unwrap_or(0));
        let (realm, hub, typed) = (self.realm.clone(), Arc::clone(&self.shared.hub), nick.clone());
        let action = what.clone();
        let job = move |store: &mut Store| -> Result<std::result::Result<i64, &'static str>> {
            let other = if action == "add" {
                if rules::is_game_nick(&nick) { store.find(&realm, &nick)?.map(|known| known.id) } else { None }
            } else {
                store.account(id)?.filter(|known| known.realm == realm.as_bytes()).map(|known| known.id)
            };
            let Some(other) = other else { return Ok(Err(if action == "add" { NO_REQUEST } else { CHANGED })) };
            let changed = match action.as_str() {
                "add" if other == me => return Ok(Err("That is you.")),
                "add" => match store.request_friend(me, other)? {
                    RequestResult::Ok => true,
                    RequestResult::Denied => return Ok(Err(NO_REQUEST)),
                    RequestResult::Full => return Ok(Err("One of the two friends lists is full.")),
                },
                "accept" => store.accept_friend(me, other)?,
                "reject" => store.reject_friend(me, other, false)?,
                // Only who is on the list.
                "block" => {
                    let listed = store.friend_list(me)?.iter().any(|(id, ..)| *id == other);
                    listed && store.reject_friend(me, other, true)?
                }
                "remove" => store.remove_friend(me, other)?,
                "unblock" => store.unblock(me, other)?,
                _ => false,
            };
            if !changed {
                return Ok(Err(CHANGED));
            }
            friends::changed(store, &hub, &[me, other])?;
            Ok(Ok(other))
        };
        match self.shared.db.call(job).await? {
            Ok(other) => {
                log::info!("friends: {me} {what} {other} on the website");
                Ok(Response::redirect(format!("/friends?done={what}")))
            }
            Err(why) => {
                let typed: String = typed.chars().take(30).collect();
                self.friends_page(&session, "", why, &typed, 400).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_for_people() {
        let all = [0, 59, 60, 3600, 12_000, 360_000].map(duration);
        assert_eq!(all, ["less than a minute", "less than a minute", "1 min", "1 h", "3 h 20 min", "100 h"]);
        let now = clock::unix();
        assert_eq!(
            [now, now + 50, now - 600, now - 10_000].map(ago),
            ["just now", "just now", "10 minutes ago", "2 hours ago"]
        );
        assert_eq!(ago(1_700_000_000), clock::long_date(1_700_000_000));
    }
}
