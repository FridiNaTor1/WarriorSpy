// SPDX-License-Identifier: MIT
//! What accounts play: now, last, for how long, and what they have earned. The website and the games ask here, so
//! that one place decides who may see it.
//!
//! ```text
//! PLAYING      device key only: state (0 ends, 1 menus, 2 lobby, 3 match), mode, place     OK, seconds to the next one
//! ACHIEVEMENTS none, or records and the parts of all                                       OK, records...
//! PLAYER       account (empty: oneself)                                                    OK, card, records...
//! FRIENDS      the first one's place, from 0                                               OK, how many, cards
//! PRIVACY      none, or friends | everybody | nobody                                       OK, what counts
//! AVATAR       none, or a number from 1 to 255                                             OK, the own, the list's...
//! ```
//!
//! Every request starts with title, name and password (or no name and a device key).

use crate::core::clock;
use crate::core::store::achievements::{self, Progress};
use crate::core::store::{Audience, Record, Store, avatars};
use crate::lock;
use crate::server::Shared;
use crate::services::account_channel::{Refused, proof, title};
use crate::services::friends;
use crate::services::hub::{Doing, Hub, Now, Playing};
use crate::titles::Title;
use crate::{Error, Result};
use std::net::Ipv4Addr;
use std::sync::Arc;
use warriorspy_proto::channel::{Status, message, op, push_field};

/// The longest word for a mode or a place.
const MAX_WORD: usize = 32;
/// Seconds between two reports of a game.
const REPORT_EVERY: &[u8] = b"60";
/// Friends in one reply, which stays below 4096 bytes.
const FRIENDS_EACH: usize = 16;
/// The bytes of a friend's avatar in a reply: the account and the number.
const AVATAR: usize = 9;

/// What `viewer` may see of an account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub now: Vec<Now>,
    /// The titles it has played, the latest first.
    pub played: Vec<Record>,
}

/// A friend, and what is to be seen of it: `None` when it keeps that to itself.
#[derive(Clone, Debug)]
pub struct Friend {
    pub account: i64,
    pub nick: String,
    pub seen: Option<Seen>,
}

/// Whether `viewer` (0: nobody signed in) may see what `account` plays. It is the player's choice; without one its
/// friends may. Whoever one of the two refuses sees nothing.
pub fn may_see(store: &Store, viewer: i64, account: i64) -> Result<bool> {
    if viewer == account {
        return Ok(account != 0);
    }
    if store.account(account)?.is_none_or(|account| account.disabled) {
        return Ok(false);
    }
    Ok(match store.audience(account)? {
        Audience::Nobody => false,
        Audience::Friends => viewer != 0 && store.are_friends(viewer, account)?,
        Audience::Everybody => viewer == 0 || !store.blocked(viewer, account)?,
    })
}

/// What `account` plays, or `None` when that is no business of `viewer`.
pub fn of(store: &Store, hub: &Hub, viewer: i64, account: i64) -> Result<Option<Seen>> {
    if !may_see(store, viewer, account)? {
        return Ok(None);
    }
    // To others a player who appears offline is not there.
    Ok(Some(Seen { now: hub.now(account, viewer == account), played: store.played(account)? }))
}

/// The friends of `viewer`: who plays now first, then by name.
pub fn of_friends(store: &Store, hub: &Hub, viewer: i64) -> Result<Vec<Friend>> {
    let mut friends = Vec::new();
    for account in store.friends_of(viewer)? {
        if let Some(known) = store.account(account)? {
            friends.push(Friend { account, nick: known.nick, seen: of(store, hub, viewer, account)? });
        }
    }
    let away = |friend: &Friend| friend.seen.as_ref().is_none_or(|seen| seen.now.is_empty());
    friends.sort_by_cached_key(|friend| (away(friend), friend.nick.to_lowercase()));
    Ok(friends)
}

/// The player chooses who sees what it plays; its friends' lists follow at once.
pub fn change_audience(store: &mut Store, hub: &Hub, account: i64, audience: Audience) -> Result<()> {
    if store.audience(account)? != audience {
        store.set_audience(account, audience)?;
        friends::changed(store, hub, &[account])?;
    }
    Ok(())
}

/// How many of the title's achievements these records complete.
pub fn earned(records: &[Progress]) -> usize {
    records.iter().filter(|one| one.earned != 0).count()
}

/// The fields about one player: account, name, state, title and its label, mode, place, seconds in this game, and of
/// the asking title the seconds played, the last time and the achievements earned.
fn card(shared: &Shared, store: &Store, title: &Title, friend: &Friend, out: &mut Vec<u8>) -> Result<()> {
    push_field(out, friend.account.to_string().as_bytes());
    push_field(out, friend.nick.as_bytes());
    let Some(seen) = &friend.seen else {
        push_field(out, b"hidden");
        (0..8).for_each(|_| push_field(out, b""));
        return Ok(());
    };
    let now = seen.now.first();
    let state = now.map_or("offline", |now| match now.playing.doing {
        Doing::Menus => "menus",
        Doing::Lobby => "lobby",
        Doing::Match => "match",
    });
    let label = now.and_then(|now| shared.titles.get(now.title.as_bytes())).map_or("", |title| &title.label);
    let of = |what: fn(&Now) -> &str| now.map_or("", what).as_bytes();
    push_field(out, state.as_bytes());
    push_field(out, of(|now| &now.title));
    push_field(out, &label.as_bytes()[..label.len().min(60)]);
    push_field(out, of(|now| &now.playing.mode));
    push_field(out, of(|now| &now.playing.place));
    push_field(out, now.map_or(0, |now| now.seconds).to_string().as_bytes());
    let played = seen.played.iter().find(|record| record.title == title.name);
    push_field(out, played.map_or(0, |record| record.seconds).to_string().as_bytes());
    push_field(out, played.map_or(0, |record| record.last).to_string().as_bytes());
    let records = achievements::progress(store.connection(), &title.name, title.module.about(), friend.account)?;
    push_field(out, earned(&records).to_string().as_bytes());
    Ok(())
}

/// Records of achievements as fields: a field carries 19 of them at most.
fn push_records(out: &mut Vec<u8>, records: &[Progress]) {
    for some in records.chunks(255 / achievements::RECORD) {
        push_field(out, &achievements::encode(some));
    }
}

fn word(field: &[u8]) -> Option<String> {
    let valid = field.len() <= MAX_WORD && field.iter().all(|c| c.is_ascii_alphanumeric() || b"_-".contains(c));
    valid.then(|| String::from_utf8_lossy(field).into_owned())
}

/// The state, mode and place of a report; `None` inside: the game ends.
fn playing(fields: &[&[u8]]) -> Option<Option<Playing>> {
    let &[state, mode, place] = fields else { return None };
    let (mode, place) = (word(mode)?, word(place)?);
    let doing = match state {
        b"0" => return Some(None),
        b"1" => Doing::Menus,
        b"2" => Doing::Lobby,
        b"3" => Doing::Match,
        _ => return None,
    };
    Some(Some(Playing { doing, mode, place }))
}

/// A number from 0 on without a sign.
fn number(field: &[u8]) -> Option<i64> {
    let plain = (1..=18).contains(&field.len()) && field.iter().all(u8::is_ascii_digit);
    plain.then(|| std::str::from_utf8(field).ok()?.parse().ok()).flatten()
}

pub(super) async fn answer(
    shared: &Arc<Shared>,
    ip: Ipv4Addr,
    op: u8,
    fields: &[&[u8]],
) -> std::result::Result<Vec<u8>, Refused> {
    let refuse = |status| Err(Ok(status));
    let failed = |error: Error| if error.cannot_store() { Ok(Status::Full) } else { Err(error) };
    let Some((&[name, nick, secret], own)) = fields.split_first_chunk() else { return refuse(Status::BadRequest) };
    let Some(title) = title(shared, name, |title| title.services.accounts) else { return refuse(Status::Disabled) };
    let about = title.module.about();
    if op == op::ACHIEVEMENTS && about.achievements.is_empty() || op == op::AVATAR && !about.avatars {
        return refuse(Status::Disabled);
    }
    // A report comes every minute: a password would cost the server a check each time.
    if op == op::PLAYING && !nick.is_empty() {
        return refuse(Status::BadRequest);
    }
    let report = if op == op::PLAYING { playing(own) } else { None };
    if op == op::PLAYING && report.is_none() {
        return refuse(Status::BadRequest);
    }
    let Some(proof) = proof(nick, secret) else { return refuse(Status::BadRequest) };
    let signed_in = shared.signin.prove(ip.into(), &title.realm, proof, false).await.map_err(failed)?;
    let account = signed_in.map_err(Ok)?.account.id;
    if !lock(&shared.activity_ops).take(account, 1.0) {
        return refuse(Status::Limited);
    }
    if let Some(report) = report {
        shared.hub.play(account, &title.name, report);
        return Ok(message(Status::Ok as u8, &[REPORT_EVERY]));
    }
    let (server, title) = (Arc::clone(shared), Arc::clone(title));
    let own: Vec<Vec<u8>> = own.iter().map(|field| field.to_vec()).collect();
    let job = move |store: &mut Store| stored(&server, store, &title, account, op, &own);
    shared.db.call(job).await.map_err(failed)
}

/// The operations that need the database, on its thread.
fn stored(
    shared: &Shared,
    store: &mut Store,
    title: &Title,
    account: i64,
    op: u8,
    fields: &[Vec<u8>],
) -> Result<Vec<u8>> {
    let refuse = |status: Status| Ok(vec![status as u8]);
    let about = title.module.about();
    let mut out = vec![Status::Ok as u8];
    match (op, fields) {
        (op::ACHIEVEMENTS, []) => {
            push_records(&mut out, &achievements::progress(store.connection(), &title.name, about, account)?);
        }
        (op::ACHIEVEMENTS, [records, parts @ ..]) if parts.len() <= 1 => {
            let (db, parts) = (store.connection(), parts.first().map(Vec::as_slice));
            if !achievements::merge(db, &title.name, about, account, records, parts, clock::unix())? {
                return refuse(Status::BadRequest);
            }
            push_records(&mut out, &achievements::progress(db, &title.name, about, account)?);
        }
        (op::PLAYER, [wanted]) => {
            let wanted = if wanted.is_empty() { Some(account) } else { number(wanted) };
            let Some(wanted) = wanted else { return refuse(Status::BadRequest) };
            let known = store.account(wanted)?.filter(|known| known.realm == title.realm.as_bytes());
            // The same answer for whom there is not and who does not want to be seen.
            let seen = if known.is_some() { of(store, &shared.hub, account, wanted)? } else { None };
            let (Some(known), Some(seen)) = (known, seen) else { return refuse(Status::Empty) };
            let player = Friend { account: wanted, nick: known.nick, seen: Some(seen) };
            card(shared, store, title, &player, &mut out)?;
            push_records(&mut out, &achievements::progress(store.connection(), &title.name, about, wanted)?);
        }
        (op::FRIENDS, [from]) => {
            let from = if from.is_empty() { Some(0) } else { number(from) };
            let Some(from) = from.and_then(|from| usize::try_from(from).ok()) else {
                return refuse(Status::BadRequest);
            };
            let friends = of_friends(store, &shared.hub, account)?;
            push_field(&mut out, friends.len().to_string().as_bytes());
            for friend in friends.iter().skip(from).take(FRIENDS_EACH) {
                card(shared, store, title, friend, &mut out)?;
            }
        }
        (op::PRIVACY, wanted) if wanted.len() <= 1 => {
            if let [wanted] = wanted {
                let wanted = std::str::from_utf8(wanted).ok().and_then(Audience::parse);
                let Some(wanted) = wanted else { return refuse(Status::BadRequest) };
                change_audience(store, &shared.hub, account, wanted)?;
            }
            push_field(&mut out, store.audience(account)?.name().as_bytes());
        }
        (op::AVATAR, wanted) if wanted.len() <= 1 => {
            if let [wanted] = wanted {
                let wanted = avatars::valid(number(wanted).unwrap_or(0));
                if store.set_avatar(account, &title.name, wanted)? {
                    friends::moved(store, &shared.hub, &[account])?;
                }
            }
            push_field(&mut out, store.avatar(account, &title.name)?.to_string().as_bytes());
            let mut others: Vec<_> = store.listed_avatars(account, &title.name)?.into_iter().collect();
            others.sort_unstable();
            for some in others.chunks(255 / AVATAR) {
                let records = some.iter().flat_map(|(id, avatar)| [&id.to_be_bytes()[..], &[*avatar]].concat());
                push_field(&mut out, &records.collect::<Vec<u8>>());
            }
        }
        _ => return refuse(Status::BadRequest),
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::core::password::{Letters, Verifier, scheme};
    use crate::core::store::test_store;
    use crate::services::hub::tests::{hub, player};
    use crate::services::hub::{PlayTime, PlayTimes, Told};

    #[test]
    fn who_sees_what_an_account_plays() {
        let mut store = test_store();
        let hub = hub();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let mut add = |nick: &str| store.create("fsw", nick, &verifier, Letters::AnyCase).unwrap().unwrap();
        let [own, friend, asked, stranger, refused] = ["Own", "Friend", "Asked", "Stranger", "Refused"].map(&mut add);
        store.request_friend(own, friend).unwrap();
        store.accept_friend(friend, own).unwrap();
        store.request_friend(own, asked).unwrap();
        store.reject_friend(own, refused, true).unwrap();
        store.add_played(&PlayTimes::from([((own, "one".into()), PlayTime::now(60))])).unwrap();
        let connection = player(&hub, "one", "Own", own);

        let sees = |store: &Store| {
            [own, friend, asked, stranger, refused, 0, 99].map(|viewer| of(store, &hub, viewer, own).unwrap().is_some())
        };
        assert_eq!(sees(&store), [true, true, false, false, false, false, false]);
        store.set_audience(own, Audience::Everybody).unwrap();
        assert_eq!(sees(&store), [true, true, true, true, false, true, true]);
        store.set_audience(own, Audience::Nobody).unwrap();
        assert_eq!(sees(&store), [true, false, false, false, false, false, false]);
        let list = of_friends(&store, &hub, friend).unwrap();
        assert_eq!((list.len(), list[0].nick.as_str(), &list[0].seen), (1, "Own", &None), "a friend stays on the list");
        store.set_audience(own, Audience::Friends).unwrap();

        let seen = of(&store, &hub, friend, own).unwrap().unwrap();
        assert_eq!((seen.now.len(), seen.played[0].seconds), (1, 60));
        // Who appears offline does so here, too, but not to themselves.
        hub.tell(connection, Told { mission: false, crc: 0, voice: false, visible: false });
        assert!(of(&store, &hub, friend, own).unwrap().unwrap().now.is_empty());
        assert_eq!(of(&store, &hub, own, own).unwrap().unwrap().now.len(), 1);
        store.set_disabled(own, true).unwrap();
        assert!(!may_see(&store, friend, own).unwrap() && !may_see(&store, 0, 99).unwrap());
        assert!(!may_see(&store, 0, 0).unwrap());
    }

    #[test]
    fn who_plays_comes_first() {
        let mut store = test_store();
        let hub = hub();
        let verifier = Verifier::new(b"x", scheme(1)).unwrap();
        let mut add = |nick: &str| store.create("fsw", nick, &verifier, Letters::AnyCase).unwrap().unwrap();
        let [own, alpha, bravo, charlie] = ["Own", "alpha", "Bravo", "Charlie"].map(&mut add);
        for friend in [charlie, bravo, alpha] {
            store.request_friend(own, friend).unwrap();
            store.accept_friend(friend, own).unwrap();
        }
        player(&hub, "one", "Charlie", charlie);
        let names: Vec<_> = of_friends(&store, &hub, own).unwrap().into_iter().map(|friend| friend.nick).collect();
        assert_eq!(names, ["Charlie", "alpha", "Bravo"]);
    }

    #[test]
    fn reports() {
        let read =
            |state: &str, mode: &str, place: &str| playing(&[state.as_bytes(), mode.as_bytes(), place.as_bytes()]);
        assert_eq!(read("0", "", ""), Some(None));
        let wanted = Playing { doing: Doing::Match, mode: "race".into(), place: "dw_DS1_Arena".into() };
        assert_eq!(read("3", "race", "dw_DS1_Arena"), Some(Some(wanted)));
        for (state, mode, place) in
            [("4", "", ""), ("", "", ""), ("1", "a b", ""), ("1", "", "<b>"), ("1", &"a".repeat(33), "")]
        {
            assert_eq!(read(state, mode, place), None, "{state} {mode} {place}");
        }
        assert_eq!(playing(&[b"1", b""]), None);
    }
}
