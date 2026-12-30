// SPDX-License-Identifier: MIT
//! Sign-in, the account page and sign-out.

use super::http::{Request, Response, escape, quote};
use super::pages::{Layout, csrf_field, done, own_page, problem};
use super::{DAY, Page, Session, Site, token_matches};
use crate::Result;
use crate::core::password::Letters;
use crate::core::store::{Audience, Device, Renamed, Store};
use crate::core::{clock, logging, random, rules};
use crate::services::{account, activity, friends};
use std::sync::Arc;
use warriorspy_proto::channel::Status;

const LOCKED: &str = "Too many failed sign-ins. Wait ten minutes and try again.";
const WRONG: &str = "Wrong username or password.";
const TAKEN: &str = "That username is taken.";

/// The part of the account page a problem belongs to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    Name,
    Password,
    Delete,
}

impl Site {
    fn login_page(&self, request: &Request, error: &str, nick: &str, status: u16) -> Response {
        let known = request.head.cookie(&self.csrf_cookie);
        let valid = known.len() == 32 && known.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'));
        let token = if valid { known.to_owned() } else { random::hex(&random::bytes::<16>()) };
        let body = format!(
            r#"<section class="card narrow">
<h1>Sign in</h1>
{}
<form method="post" action="/login">
<input type="hidden" name="csrf" value="{token}">
<label for="nick">Username</label>
<input id="nick" name="nick" value="{}" autocomplete="username" maxlength="30" required autofocus>
<label for="password">Password</label>
<input id="password" name="password" type="password" autocomplete="current-password" maxlength="30" required>
<button>Sign in</button>
</form>
<p class="hint">Use the username and password you chose in the game. No account yet? You make one in the
online menu of a game.</p>
</section>"#,
            problem(error),
            escape(nick)
        );
        let mut response = Layout::new("Sign in", None).at("/login").status(status).html(&body);
        self.cookie(&mut response, &self.csrf_cookie, &token, 3600);
        response
    }

    pub(super) async fn login_form(&self, request: &Request) -> Page {
        if let Some(session) = self.session(request).await? {
            return Ok(Response::redirect(own_page(&session)));
        }
        Ok(self.login_page(request, "", "", 200))
    }

    pub(super) async fn login(&self, request: &Request) -> Page {
        if !token_matches(request, request.head.cookie(&self.csrf_cookie)) {
            return Ok(self.login_page(request, "The form expired. Please try again.", "", 403));
        }
        let (nick, password) = (request.field("nick").trim(), request.field("password"));
        let too_long = |text: &str| text.chars().count() > 30;
        if nick.is_empty() || password.is_empty() || too_long(nick) || too_long(password) {
            return Ok(self.login_page(request, "Enter your username and password.", nick, 400));
        }
        if !password.is_ascii() {
            return Ok(self.login_page(request, WRONG, nick, 400));
        }
        let checked = self.shared.signin.check(request.ip, &self.realm, nick, password.as_bytes(), false).await?;
        let account = match checked {
            Ok(account) => account,
            Err(Status::Suspended) => {
                return Ok(self.login_page(request, "This account is disabled.", nick, 403));
            }
            Err(status) => {
                if status == Status::Limited {
                    logging::refused(request.ip, "website sign-in", "rate limit");
                } else {
                    log::info!("website sign-in failed from {}", request.ip);
                }
                let (text, code) = if status == Status::Limited { (LOCKED, 429) } else { (WRONG, 400) };
                return Ok(self.login_page(request, text, nick, code));
            }
        };
        let mut response = Response::redirect(format!("/player/{}", quote(&account.nick)));
        let account = account.id;
        self.open_session(&mut response, account, request).await?;
        self.cookie(&mut response, &self.csrf_cookie, "", 0);
        log::info!("account {account} signed in on the website from {}", request.ip);
        Ok(response)
    }

    async fn open_session(&self, response: &mut Response, account: i64, request: &Request) -> Result<()> {
        let ip = request.ip.to_string();
        let token = self.shared.db.call(move |store| store.open_session(account, &ip)).await?;
        self.cookie(response, &self.session_cookie, &random::hex(&token), self.settings.lifetime);
        Ok(())
    }

    async fn account_page(
        &self,
        session: &Session,
        done_text: &str,
        failed: Option<(Part, &str)>,
        typed: &str,
        status: u16,
    ) -> Page {
        let id = session.of.account.id;
        let devices = devices(session, &self.shared.db.call(move |store| store.devices(id)).await?);
        let (account, csrf) = (&session.of.account, session.csrf());
        let since =
            if account.created == 0 { "before December 2026".into() } else { clock::long_date(account.created) };
        let next = account.nick_changed + self.settings.names.cooldown;
        let hint = if account.nick_changed != 0 && next > clock::unix() {
            format!(
                "You can choose another username again on {}. Until then you can change capitals and small letters \
                 of the one you have.",
                clock::long_date(next)
            )
        } else {
            format!(
                "3 to 16 letters and digits, starting with a letter. You can change it once every {} days; changing \
                 only capitals and small letters does not count.",
                self.settings.names.cooldown / DAY
            )
        };
        let rename = format!(
            r#"<form method="post" action="/account/name">
<input type="hidden" name="csrf" value="{csrf}">
<label for="new-name">New username</label>
<input id="new-name" name="nick" value="{}" autocomplete="username" maxlength="16" required
 pattern="[A-Za-z][A-Za-z0-9]{{2,15}}">
<label for="name-password">Current password</label>
<input id="name-password" name="password" type="password" autocomplete="current-password" maxlength="30" required>
<button>Change username</button>
<p class="hint">{hint}</p>
</form>"#,
            escape(typed),
        );
        let audience = self.shared.db.call(move |store| store.audience(id)).await?;
        let choices: String = [
            (Audience::Friends, "Friends"),
            (Audience::Everybody, "Everybody, also without an account"),
            (Audience::Nobody, "Nobody"),
        ]
        .into_iter()
        .map(|(one, text)| {
            let checked = if one == audience { " checked" } else { "" };
            format!(
                r#"<label class="choice"><input type="radio" name="audience" value="{}"{checked}> {text}</label>
"#,
                one.name()
            )
        })
        .collect();
        let csrf_input = csrf_field(session);
        let error = |part: Part| match failed {
            Some((at, text)) if at == part => problem(text),
            _ => String::new(),
        };
        let body = format!(
            r#"<h1>Your account</h1>
{}
<section class="card">
<dl>
<dt>Username</dt><dd class="nick">{}</dd>
<dt>Account number</dt><dd>{}</dd>
<dt>Member since</dt><dd>{since}</dd>
</dl>
</section>
<section class="card" id="privacy">
<h2>Privacy</h2>
<form method="post" action="/account/privacy">
{csrf_input}
<fieldset>
<legend>Who can see what you play, your play time and your achievements?</legend>
{choices}</fieldset>
<button>Save</button>
<p class="hint">You always see it yourself. Players you block see nothing. The games' lists show the name of whoever
opens a game for others.</p>
</form>
</section>
<section class="card" id="name">
<h2>Change username</h2>
{}
{rename}
</section>
<section class="card" id="password">
<h2>Change password</h2>
{}
<form method="post" action="/account/password">
<input type="hidden" name="csrf" value="{csrf}">
<label for="current">Current password</label>
<input id="current" name="current" type="password" autocomplete="current-password" maxlength="30" required>
<label for="new">New password</label>
<input id="new" name="new" type="password" autocomplete="new-password" minlength="8" maxlength="16" required>
<label for="confirm">New password again</label>
<input id="confirm" name="confirm" type="password" autocomplete="new-password" minlength="8" maxlength="16" required>
<button>Change password</button>
<p class="hint">8 to 16 letters and digits. Capitals and small letters are different. Full Spectrum Warrior
0.1.3 and older can type only capitals: with small letters in your password, those versions cannot sign in.
Afterwards every device has to sign in again.</p>
</form>
</section>
{devices}
<section class="card" id="data">
<h2>Your data</h2>
<p>Everything the server stores about you, as a file: <a href="/account/data">warriorspy.json</a>. The saves themselves
are in the games.</p>
<h3>Delete the account</h3>
{}
<form method="post" action="/account/delete">
{csrf_input}
<label for="delete-password">Current password</label>
<input id="delete-password" name="password" type="password" autocomplete="current-password" maxlength="30" required>
<label class="choice"><input type="checkbox" name="sure" value="1" required> Delete my account, for every game</label>
<button>Delete the account</button>
<p class="hint">Your saves on the server, friends, scores and achievements go with it, at once and for good. Saves on your
own devices stay. Nobody else can take your name for {} days.</p>
</form>
</section>"#,
            done(done_text),
            escape(&account.nick),
            account.id,
            error(Part::Name),
            error(Part::Password),
            error(Part::Delete),
            self.settings.names.keep / DAY
        );
        Ok(Layout::new("Your account", Some(session)).at("/account").status(status).html(&body))
    }

    pub(super) async fn account(&self, request: &Request) -> Page {
        let Some(session) = self.session(request).await? else { return Ok(Response::redirect("/login")) };
        let done = match request.query("done") {
            "name" => &self.renamed_text(session.of.account.id).await?,
            "name-case" => {
                "The spelling of your username was changed. The game shows it after your next sign-in there."
            }
            "privacy" => "Your choice was saved.",
            "password" => "Your password was changed. Other browsers and all devices were signed out.",
            "device" => "The device was signed out. It needs the password to sign in again.",
            "devices" => "All devices and other browsers were signed out. They need the password to sign in again.",
            "password-small" => {
                "Your password was changed. Other browsers and all devices were signed out. It has small letters: \
                 versions of the game that type only capitals (Full Spectrum Warrior 0.1.3 and older) cannot sign in with it. Update the \
                 game, or choose a password in capitals."
            }
            _ => "",
        };
        self.account_page(&session, done, None, "", 200).await
    }

    pub(super) async fn change_privacy(&self, request: &Request) -> Page {
        let session = self.authorised(request).await?;
        let id = session.of.account.id;
        let Some(audience) = Audience::parse(request.field("audience")) else {
            return Ok(super::pages::error(400, "Choose who can see it."));
        };
        let hub = Arc::clone(&self.shared.hub);
        self.shared.db.call(move |store| activity::change_audience(store, &hub, id, audience)).await?;
        log::info!("account {id} shows what it plays to: {}", audience.name());
        Ok(Response::redirect("/account?done=privacy"))
    }

    /// The account page again, with what went wrong.
    async fn refused(&self, request: &Request, session: Session, part: Part, why: &str, typed: &str) -> Page {
        // The check of the password may have changed the account.
        let session = self.session(request).await?.unwrap_or(session);
        self.account_page(&session, "", Some((part, why)), typed, 400).await
    }

    /// Why the typed current password does not count, if so.
    async fn password_problem(
        &self,
        request: &Request,
        session: &Session,
        field: &str,
    ) -> Result<Option<&'static str>> {
        let typed = request.field(field);
        let typed = if typed.is_ascii() { typed.as_bytes() } else { b"\0" };
        let nick = &session.of.account.nick;
        Ok(match self.shared.signin.check(request.ip, &self.realm, nick, typed, false).await? {
            Ok(_) => None,
            Err(Status::Limited) => Some(LOCKED),
            Err(_) => Some("The current password is wrong."),
        })
    }

    pub(super) async fn rename(&self, request: &Request) -> Page {
        let session = self.authorised(request).await?;
        let (id, changed) = (session.of.account.id, session.of.account.nick_changed);
        let (nick, before) = (request.field("nick").trim().to_owned(), session.of.account.nick.as_str());
        let same = nick.eq_ignore_ascii_case(before);
        let mut problem = if same { None } else { self.nick_problem(&nick) };
        if nick == before {
            problem = Some("That is your username already.".into());
        }
        if problem.is_none() && !same && changed != 0 && changed + self.settings.names.cooldown > clock::unix() {
            problem = Some("You changed your username recently.".into());
        }
        if problem.is_none() && !same && self.name_taken(&nick, id).await? {
            problem = Some(TAKEN.into());
        }
        if problem.is_none() {
            problem = self.password_problem(request, &session, "password").await?.map(Into::into);
        }
        if problem.is_none() {
            problem = self.give_name(id, nick.clone(), true).await?.err();
        }
        if let Some(problem) = problem {
            let typed: String = nick.chars().take(16).collect();
            return self.refused(request, session, Part::Name, &problem, &typed).await;
        }
        log::info!("account {id} renamed on the website");
        Ok(Response::redirect(if same { "/account?done=name-case" } else { "/account?done=name" }))
    }

    /// Changes a name and tells the friends who are online; why not, if so.
    pub(super) async fn give_name(&self, id: i64, nick: String, own: bool) -> Result<std::result::Result<(), String>> {
        let (hub, keep) = (Arc::clone(&self.shared.hub), self.settings.names.keep);
        let job = move |store: &mut Store| {
            let renamed = store.rename(id, &nick, own, keep)?;
            friends::changed(store, &hub, &[id])?;
            Ok(renamed)
        };
        Ok(if self.shared.db.call(job).await? == Renamed::Taken { Err(TAKEN.into()) } else { Ok(()) })
    }

    /// What a new name means for the game.
    async fn renamed_text(&self, id: i64) -> Result<String> {
        let kept = self.shared.db.call(move |store| store.former_names(id)).await?;
        let Some((name, until)) = kept.last() else {
            return Ok("Your username was changed. Sign in to the game with the new name.".into());
        };
        Ok(format!(
            "Your username was changed. The game shows the new one after your next sign-in there. Until {} nobody else \
             can take the old one, {name}, and you can still sign in with it.",
            clock::long_date(*until)
        ))
    }

    /// Why nobody can take this name, if so.
    pub(super) fn nick_problem(&self, nick: &str) -> Option<String> {
        let guests = self.shared.titles.guest_prefixes(&self.realm);
        rules::nick_problem(nick, guests.iter().map(String::as_str))
    }

    /// Whether another account than `id` has the name or one that looks like it, or had it until lately.
    pub(super) async fn name_taken(&self, nick: &str, id: i64) -> Result<bool> {
        let (realm, nick) = (self.realm.clone(), nick.to_owned());
        self.shared.db.call(move |store| store.name_taken(&realm, &nick, Some(id))).await
    }

    pub(super) async fn change_password(&self, request: &Request) -> Page {
        let session = self.authorised(request).await?;
        let id = session.of.account.id;
        let new = request.field("new");
        let mut problem = (new != request.field("confirm")).then_some("The new passwords do not match.");
        if problem.is_none() {
            problem = rules::password_problem(new, &session.of.account.nick);
        }
        if problem.is_none() {
            problem = self.password_problem(request, &session, "current").await?;
        }
        if let Some(problem) = problem {
            return self.refused(request, session, Part::Password, problem, "").await;
        }
        let verifier = self.shared.signin.verifier(new.as_bytes(), None).await?;
        let letters = Letters::of(new.as_bytes());
        self.shared.db.call(move |store| store.set_password(id, &verifier, letters)).await?;
        // Every device and every other browser is signed out, and this one gets a new session.
        self.shared.sign_out(id).await?;
        let done = if letters == Letters::Small { "password-small" } else { "password" };
        let mut response = Response::redirect(format!("/account?done={done}"));
        self.open_session(&mut response, id, request).await?;
        log::info!("account {id} password changed on the website");
        Ok(response)
    }

    /// Signs out one device, or everything but this browser.
    pub(super) async fn end_devices(&self, request: &Request) -> Page {
        let session = self.authorised(request).await?;
        let id = session.of.account.id;
        if request.field("device") == "all" {
            self.shared.sign_out(id).await?;
            let mut response = Response::redirect("/account?done=devices");
            self.open_session(&mut response, id, request).await?;
            log::info!("account {id} signed out everywhere on the website");
            return Ok(response);
        }
        let device = random::unhex(request.field("device")).and_then(|device| device.try_into().ok());
        let own = self.shared.db.call(move |store| store.devices(id)).await?;
        if let Some(device) = own.iter().find(|own| Some(own.id) == device) {
            self.shared.end_device(device.id).await?;
            log::info!("account {id} signed out a device on the website");
        }
        Ok(Response::redirect("/account?done=device"))
    }

    /// A copy of what is stored about the player.
    pub(super) async fn own_data(&self, request: &Request) -> Page {
        let Some(session) = self.session(request).await? else { return Ok(Response::redirect("/login")) };
        let id = session.of.account.id;
        let copy = self.shared.db.call(move |store| store.copy_of(id)).await?;
        let mut response = Response::file(format!("{copy:#}").as_bytes(), "application/json");
        response.cache = false;
        response.headers.push(("Content-Disposition", "attachment; filename=\"warriorspy.json\"".into()));
        Ok(response)
    }

    pub(super) async fn delete_account(&self, request: &Request) -> Page {
        let session = self.authorised(request).await?;
        let mut problem = (request.field("sure") != "1").then_some("Tick the box if you are sure.");
        if problem.is_none() {
            problem = self.password_problem(request, &session, "password").await?;
        }
        if problem.is_none() && !account::delete(&self.shared, &session.of.account).await? {
            problem = Some("An administrator's account cannot be deleted. Give up the rights first.");
        }
        if let Some(problem) = problem {
            return self.refused(request, session, Part::Delete, problem, "").await;
        }
        let body = r#"<section class="card narrow"><h1>Your account is deleted</h1>
<p>Everything that belonged to it is gone from the server.</p></section>"#;
        let mut response = Layout::new("Account deleted", None).html(body);
        self.cookie(&mut response, &self.session_cookie, "", 0);
        Ok(response)
    }

    pub(super) async fn logout(&self, request: &Request) -> Page {
        let session = self.authorised(request).await?;
        self.shared.db.call(move |store| store.close_session(&session.token)).await?;
        let mut response = Response::redirect("/");
        self.cookie(&mut response, &self.session_cookie, "", 0);
        Ok(response)
    }
}

/// The devices that sign in without the password.
fn devices(session: &Session, devices: &[Device]) -> String {
    let csrf = session.csrf();
    let button = |device: &str, label: &str| {
        format!(
            r#"<form method="post" action="/account/devices" class="inline">
<input type="hidden" name="csrf" value="{csrf}"><input type="hidden" name="device" value="{device}">
<button>{label}</button></form>"#
        )
    };
    let items: String = devices
        .iter()
        .map(|device| {
            format!(
                r#"<tr><td data-name="Device">{}</td><td data-name="Since">{}</td><td data-name="Last used">{}</td><td>{}</td></tr>
"#,
                escape(if device.name.is_empty() { &device.platform } else { &device.name }),
                clock::long_date(device.created),
                clock::long_date(device.used),
                button(&random::hex(&device.id), "Sign out")
            )
        })
        .collect();
    let list = if items.is_empty() {
        r#"<p class="hint">No device remembers this account.</p>"#.into()
    } else {
        format!(
            r#"<table class="stack"><thead><tr><th>Device</th><th>Since</th><th>Last used</th><th></th></tr></thead><tbody>{items}</tbody></table>"#
        )
    };
    let hint = if devices.is_empty() {
        ""
    } else {
        r#"<p class="hint">These devices sign in to the game without asking for your password. They do not know it: each has a
key of its own, which ends when you sign it out here, change your password, or do not use the device for a long time.</p>
"#
    };
    format!(
        r#"<section class="card" id="devices">
<h2>Devices</h2>
{list}
{hint}{}
</section>"#,
        button("all", "Sign out everywhere")
    )
}
