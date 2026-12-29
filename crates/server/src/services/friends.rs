// SPDX-License-Identifier: MIT
//! The friends list on the chat connection. Everything here runs on the database thread, so a list is always built
//! from the newest state and lists never arrive out of order.
//!
//! ```text
//! FRIENDS                                     the list: 820 per entry, then 821
//! FRIEND ADD <nick> | ACCEPT|REJECT|BLOCK|REMOVE <id>
//! INVITE <id> [<room>] | UNINVITE <id>        into the caller's staging room
//! ANSWER <id> 0|1                             a received invite; 1 also answers 823
//! PRESENCE <mission 0|1> <crc> <voice 0|1> <visible 0|1>
//! ```
//!
//! Replies are `:s 822 <nick> <op> <status> <id>`, entries `:s 820 <nick> <id> <name> <flags> <activity> <crc>`. In a
//! title with avatars (`core/store/avatars.rs`) the friend's follows as one more word. The whole list is sent again
//! whenever an entry changes. An accepted invite gives `:s 823 <nick> <id> <host> ~<token>`:
//! `JOIN <room> ~<token>` admits the invited player, also into a private room. In a title with parties the room's name
//! follows as one more word: no list has it.

use crate::Result;
use crate::core::random;
use crate::core::rules;
use crate::core::store::avatars::FIRST;
use crate::core::store::{Audience, Db, Relation, RequestResult, Store};
use crate::services::hub::{ConnectionId, Hub, Seen, Told};
use crate::titles::Title;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::time::Duration;

// The original game's XONLINE_FRIENDSTATE flags.
const ONLINE: u32 = 0x1;
const PLAYING: u32 = 0x2;
const VOICE: u32 = 0x8;
const JOINABLE: u32 = 0x10;
const SENT_INVITE: u32 = 0x0400_0000;
const RECEIVED_INVITE: u32 = 0x0800_0000;
const INVITE_ACCEPTED: u32 = 0x1000_0000;
const INVITE_REJECTED: u32 = 0x2000_0000;
const SENT_REQUEST: u32 = 0x4000_0000;
const RECEIVED_REQUEST: u32 = 0x8000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FriendStatus {
    Ok = 0,
    Invalid = 1,
    Denied = 2,
    Full = 3,
    Limited = 4,
}

/// The answer to a command: its name, status and the account it was about.
pub struct Reply {
    pub op: String,
    pub status: FriendStatus,
    pub id: i64,
}

/// Who gave a command.
pub struct Caller<'a> {
    pub connection: ConnectionId,
    pub title: &'a Title,
    pub account: i64,
}

/// Whether a list goes out when the connection has the same one already.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Send {
    Always,
    /// Nobody can keep other players' connections busy with changes that they do not see.
    IfNew,
}

/// Sends an account its whole list, wherever it is online.
pub fn push(store: &mut Store, hub: &Hub, account: i64, send: Send) -> Result<()> {
    let viewers = hub.viewers(account);
    if viewers.is_empty() {
        return Ok(());
    }
    let friends = store.friend_list(account)?;
    let invites = store.invites_for(account)?;
    let sent: HashMap<i64, i64> =
        invites.iter().filter(|invite| invite.from == account).map(|invite| (invite.to, invite.answer)).collect();
    let received: HashMap<i64, &str> = invites
        .iter()
        .filter(|invite| invite.to == account && invite.answer == 0)
        .map(|invite| (invite.from, invite.room.as_str()))
        .collect();
    for viewer in viewers {
        let avatars = if viewer.avatars { Some(store.listed_avatars(account, &viewer.title)?) } else { None };
        let mut lines = Vec::with_capacity(friends.len() + 1);
        for (id, name, relation) in &friends {
            let (mut name, mut flags, mut activity, mut crc) = (name.clone(), 0, 0, 0);
            match relation {
                Relation::Sent => flags = SENT_REQUEST,
                Relation::Received => flags = RECEIVED_REQUEST,
                Relation::Friend => {
                    // A renamed player's rooms have the name of the sign-in, and a game looks for them by it.
                    name = hub.name_in(&viewer.title, *id).unwrap_or(name);
                    let mut seen = hub.see(&viewer.title, *id);
                    if seen.online && store.audience(*id)? == Audience::Nobody {
                        seen = Seen { online: true, ..Seen::default() };
                    }
                    if seen.online {
                        flags |= ONLINE;
                        (activity, crc) = (seen.activity, seen.crc);
                    }
                    for (is, flag) in [(seen.voice, VOICE), (activity == 3, PLAYING), (seen.joinable, JOINABLE)] {
                        flags |= if is { flag } else { 0 };
                    }
                    flags |= match sent.get(id) {
                        None => 0,
                        Some(1) => SENT_INVITE | INVITE_ACCEPTED,
                        Some(2) => SENT_INVITE | INVITE_REJECTED,
                        Some(_) => SENT_INVITE,
                    };
                    if received.get(id).is_some_and(|room| hub.invite_open(&viewer.title, *id, room)) {
                        flags |= RECEIVED_INVITE | JOINABLE | ONLINE;
                    }
                }
            }
            let mut line = format!(":s 820 {} {id} {name} {flags} {activity} {crc}", viewer.nick);
            if let Some(avatars) = &avatars {
                line += &format!(" {}", avatars.get(id).unwrap_or(&FIRST));
            }
            lines.push(line);
        }
        lines.push(format!(":s 821 {} :End", viewer.nick));
        if hub.new_list(viewer.connection, &lines) || send == Send::Always {
            viewer.out.send_all(&lines);
        }
    }
    Ok(())
}

/// Accounts changed (a name, a friendship): refreshes them and every list that shows them.
pub fn changed(store: &mut Store, hub: &Hub, accounts: &[i64]) -> Result<()> {
    changed_by(store, hub, accounts, 0)
}

/// The same after a command of the account `by`, which waits for its list.
fn changed_by(store: &mut Store, hub: &Hub, accounts: &[i64], by: i64) -> Result<()> {
    let mut targets: BTreeSet<i64> = accounts.iter().copied().collect();
    for &account in accounts {
        targets.extend(store.watchers(account)?);
    }
    let send = |account| if account == by { Send::Always } else { Send::IfNew };
    targets.into_iter().try_for_each(|account| push(store, hub, account, send(account)))
}

/// What accounts do changed: refreshes them and their friends, each at most `friend_lists` times a second.
/// Players who only asked, or were asked, do not see it.
pub fn moved(store: &mut Store, hub: &Hub, accounts: &[i64]) -> Result<()> {
    let mut targets: BTreeSet<i64> = accounts.iter().copied().collect();
    for &account in accounts {
        targets.extend(store.friends_of(account)?);
    }
    let due = targets.into_iter().filter(|&account| hub.list_due(account));
    due.collect::<Vec<_>>().into_iter().try_for_each(|account| push(store, hub, account, Send::IfNew))
}

/// Sends the lists that waited.
pub async fn keep_up(db: Db, hub: Arc<Hub>) {
    loop {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let due = hub.lists_due();
        if !due.is_empty() {
            let hub = Arc::clone(&hub);
            let job =
                move |store: &mut Store| due.iter().try_for_each(|&account| push(store, &hub, account, Send::IfNew));
            let _ = db.call(job).await;
        }
    }
}

/// Someone joined or left a staging room (`account`: who, 0 for a guest): a guest's coming and going also changes
/// whether the host can be joined.
pub fn room_changed(store: &mut Store, hub: &Hub, room: &str, account: i64) -> Result<()> {
    let mut accounts = hub.accounts_in(room);
    if account != 0 && !accounts.contains(&account) {
        accounts.push(account);
    }
    moved(store, hub, &accounts)
}

/// The host removed a player from a staging room: its invites into that room end, or they would let it in again.
pub fn removed(store: &mut Store, hub: &Hub, room: &str, account: i64) -> Result<()> {
    let mut accounts = store.forget_invites_into(account, room)?;
    if accounts.is_empty() {
        return Ok(());
    }
    accounts.push(account);
    changed(store, hub, &accounts)
}

/// Someone left a staging room: the player's invites into it end.
pub fn left_room(store: &mut Store, hub: &Hub, room: &str, account: i64) -> Result<()> {
    if account != 0 {
        let invited = store.revoke_invites(account, room)?;
        if !invited.is_empty() {
            changed(store, hub, &invited)?;
        }
    }
    room_changed(store, hub, room, account)
}

fn number(text: &str, digits: usize) -> Option<i64> {
    let plain = text.strip_prefix('-').unwrap_or(text);
    let valid = (1..=digits).contains(&plain.len()) && plain.bytes().all(|c| c.is_ascii_digit());
    valid.then(|| text.parse().ok()).flatten()
}

/// Runs one command; `None` when it has no reply.
pub fn command(
    store: &mut Store,
    hub: &Hub,
    caller: &Caller<'_>,
    command: &str,
    arguments: &str,
    invite_seconds: u64,
) -> Result<Option<Reply>> {
    let me = caller.account;
    let parts: Vec<&str> = arguments.split_whitespace().collect();
    if command == "PRESENCE" {
        let numbers: Option<Vec<i64>> = parts.iter().map(|text| number(text, 11)).collect();
        let Some([_, crc, _, _]) = numbers.as_deref() else {
            return Ok(Some(Reply { op: command.into(), status: FriendStatus::Invalid, id: 0 }));
        };
        let told =
            Told { mission: parts[0] == "1", crc: *crc as u32, voice: parts[2] == "1", visible: parts[3] == "1" };
        hub.tell(caller.connection, told);
        moved(store, hub, &[me])?;
        return Ok(None);
    }
    let (op, target) = match (command, &parts[..]) {
        ("FRIEND", [op, target]) => (op.to_uppercase(), *target),
        ("FRIEND", [op, ..]) => (op.to_uppercase(), ""),
        (_, [target, ..]) => (command.to_owned(), *target),
        (_, []) => (command.to_owned(), ""),
    };
    let account = if op == "ADD" {
        if rules::is_game_nick(target) { store.find(&caller.title.realm, target)? } else { None }
    } else {
        match number(target, 10).filter(|&id| id >= 0 && !target.starts_with('-')) {
            Some(id) => store.account(id)?.filter(|account| account.realm == caller.title.realm.as_bytes()),
            None => None,
        }
    };
    let Some(other) = account else {
        return Ok(Some(Reply { op, status: FriendStatus::Invalid, id: 0 }));
    };
    let id = other.id;
    let valid = |done: bool| if done { FriendStatus::Ok } else { FriendStatus::Invalid };
    let status = match op.as_str() {
        "ADD" => match store.request_friend(me, id)? {
            RequestResult::Ok => FriendStatus::Ok,
            RequestResult::Denied => FriendStatus::Denied,
            RequestResult::Full => FriendStatus::Full,
        },
        "ACCEPT" => valid(store.accept_friend(me, id)?),
        "REJECT" => valid(store.reject_friend(me, id, false)?),
        "BLOCK" => valid(store.reject_friend(me, id, true)?),
        "REMOVE" => valid(store.remove_friend(me, id)?),
        "INVITE" => match hub.open_staging(caller.connection, parts.get(1).copied()) {
            None => FriendStatus::Invalid,
            Some(room) if store.invite(me, id, &room, invite_seconds)? => FriendStatus::Ok,
            Some(_) => FriendStatus::Denied,
        },
        "UNINVITE" => valid(store.revoke_invite(me, id)?),
        "ANSWER" => match &parts[..] {
            [_, answer @ ("0" | "1")] => {
                let accept = *answer == "1";
                let invite = store.answer_invite(me, id, accept)?;
                if let (true, Some((token, room))) = (accept, &invite) {
                    for viewer in hub.viewers(me).iter().filter(|viewer| viewer.title == caller.title.name) {
                        let token = random::hex(token);
                        let host = hub.name_in(&viewer.title, id).unwrap_or_else(|| other.nick.clone());
                        let room = if viewer.parties { format!(" {room}") } else { String::new() };
                        viewer.out.send(&format!(":s 823 {} {id} {host} ~{token}{room}", viewer.nick));
                    }
                }
                valid(invite.is_some())
            }
            _ => FriendStatus::Invalid,
        },
        _ => return Ok(Some(Reply { op, status: FriendStatus::Invalid, id: 0 })),
    };
    if status == FriendStatus::Ok {
        log::info!("friends: {me} {} {id}", op.to_lowercase());
        changed_by(store, hub, &[me, id], me)?;
    }
    Ok(Some(Reply { op, status, id }))
}
