// SPDX-License-Identifier: MIT
//! What a player changes about the account itself, on the account channel and on the website: its password, its name,
//! and its end.
//!
//! ```text
//! MANAGE name, password, "password", new password            OK; every device key and session has ended
//! MANAGE name, password, "name", new name                    OK and the name; or LIMITED and the time from which on
//! MANAGE name, password, "signout", ""                       OK; every device key and session has ended
//! MANAGE name, password, "delete", ""                        OK; there is no such account any more
//! ```
//!
//! Always with the password: a device key alone must not take an account away from its owner.

use crate::core::clock;
use crate::core::password::Letters;
use crate::core::rules;
use crate::core::signin::Proof;
use crate::core::store::{Account, Renamed, Store};
use crate::server::Shared;
use crate::services::account_channel::{Refused, password, title};
use crate::services::friends;
use crate::titles::Title;
use crate::{Error, Result};
use std::net::Ipv4Addr;
use std::sync::Arc;
use warriorspy_proto::channel::{Status, message};

/// How often a name may change, and how long the former one is kept, in seconds.
#[derive(Clone, Copy, Debug)]
pub struct Names {
    pub cooldown: i64,
    pub keep: i64,
}

impl Default for Names {
    fn default() -> Self {
        Self { cooldown: 30 * 86_400, keep: 90 * 86_400 }
    }
}

/// Empties an account and ends everything that is signed in with it. An administrator's account stays: `false`.
pub async fn delete(shared: &Shared, account: &Account) -> Result<bool> {
    if account.admin {
        return Ok(false);
    }
    let (id, keep, hub) = (account.id, shared.names.keep, Arc::clone(&shared.hub));
    // The friends' games that are running hear of it.
    let job = move |store: &mut Store| {
        let friends: Vec<i64> = store.friend_list(id)?.into_iter().map(|(friend, ..)| friend).collect();
        store.delete_account(id, keep)?;
        friends::changed(store, &hub, &friends)
    };
    shared.db.call(job).await?;
    shared.sign_out(id).await?;
    log::info!("account {id} deleted by its player");
    Ok(true)
}

async fn rename(shared: &Shared, title: &Title, account: &Account, nick: String) -> Result<Vec<u8>> {
    let refuse = |status: Status| Ok(vec![status as u8]);
    if !nick.eq_ignore_ascii_case(&account.nick) {
        let guests = shared.titles.guest_prefixes(&title.realm);
        if rules::nick_problem(&nick, guests.iter().map(String::as_str)).is_some() {
            return refuse(Status::Taken);
        }
        let next = account.nick_changed + shared.names.cooldown;
        if account.nick_changed != 0 && next > clock::unix() {
            return Ok(message(Status::Limited as u8, &[next.to_string().as_bytes()]));
        }
    }
    let (id, keep, hub, new) = (account.id, shared.names.keep, Arc::clone(&shared.hub), nick.clone());
    let job = move |store: &mut Store| {
        let renamed = store.rename(id, &new, true, keep)?;
        friends::changed(store, &hub, &[id])?;
        Ok(renamed)
    };
    if shared.db.call(job).await? == Renamed::Taken {
        return refuse(Status::Taken);
    }
    log::info!("account {id} renamed in the game");
    Ok(message(Status::Ok as u8, &[nick.as_bytes()]))
}

pub(super) async fn manage(
    shared: &Arc<Shared>,
    ip: Ipv4Addr,
    fields: &[&[u8]],
) -> std::result::Result<Vec<u8>, Refused> {
    let refuse = |status| Err(Ok(status));
    let failed = |error: Error| if error.cannot_store() { Ok(Status::Full) } else { Err(error) };
    let &[name, nick, secret, what, value] = fields else { return refuse(Status::BadRequest) };
    let Some(title) = title(shared, name, |title| title.services.accounts) else { return refuse(Status::Disabled) };
    let Some((nick, secret)) = password(nick, secret) else { return refuse(Status::BadRequest) };
    let proof = Proof::Password(nick, secret);
    let signed_in = shared.signin.prove(ip.into(), &title.realm, proof, false).await.map_err(failed)?;
    let account = signed_in.map_err(Ok)?.account;
    let id = account.id;
    match what {
        b"password" => {
            if !rules::is_game_password(value) {
                return refuse(Status::BadRequest);
            }
            let (verifier, letters) = (shared.signin.verifier(value, None).await.map_err(failed)?, Letters::of(value));
            shared.db.call(move |store| store.set_password(id, &verifier, letters)).await.map_err(failed)?;
            shared.sign_out(id).await.map_err(failed)?;
            log::info!("account {id} password changed in the game");
            refuse(Status::Ok)
        }
        b"name" => {
            let Some(nick) = std::str::from_utf8(value).ok().filter(|nick| !nick.is_empty()) else {
                return refuse(Status::BadRequest);
            };
            rename(shared, title, &account, nick.to_owned()).await.map_err(failed)
        }
        b"signout" if value.is_empty() => {
            shared.sign_out(id).await.map_err(failed)?;
            log::info!("account {id} signed out everywhere by its player");
            refuse(Status::Ok)
        }
        b"delete" if value.is_empty() => {
            refuse(if delete(shared, &account).await.map_err(failed)? { Status::Ok } else { Status::BadRequest })
        }
        _ => refuse(Status::BadRequest),
    }
}
