// SPDX-License-Identifier: MIT
//! Score boards on the account channel, for every title that names some ([`crate::core::scores`]).
//!
//! ```text
//! SCORE  version, platform, board, value        OK, better (1, or 0: the old one stays), best, rank, players
//! SCORES version, board, view, at, count        OK, players, fields in a line, then the lines
//! ```
//!
//! Every request starts with title, name and password (or no name and a device key). Whoever has no account may read:
//! with neither a name nor a key.

use crate::core::clock;
use crate::core::store::{NewScore, Score, Store, View};
use crate::core::versions::Verdict;
use crate::server::Shared;
use crate::services::account_channel::{MAX_TEXT, Refused, outdated, proof, title};
use crate::services::boards::{number, text, which};
use crate::{Error, lock};
use std::net::Ipv4Addr;
use std::sync::Arc;
use warriorspy_proto::channel::{Status, push_field};

/// The fields of a line: rank, account, name, value, version, platform, time.
const LINE_FIELDS: &str = "7";

fn failed(error: Error) -> Refused {
    if error.cannot_store() { Ok(Status::Full) } else { Err(error) }
}

pub(super) async fn hand_in(
    shared: &Arc<Shared>,
    ip: Ipv4Addr,
    fields: &[&[u8]],
) -> std::result::Result<Vec<u8>, Refused> {
    let refuse = |status| Err(Ok(status));
    let &[name, nick, secret, version, platform, board, value] = fields else { return refuse(Status::BadRequest) };
    let Some(title) = title(shared, name, |title| !title.scores.is_empty()) else { return refuse(Status::Disabled) };
    let read = (text(version, MAX_TEXT), text(platform, MAX_TEXT), text(board, MAX_TEXT), number(value));
    let (Some(version), Some(platform), Some(board), Some(value)) = read else { return refuse(Status::BadRequest) };
    let now = clock::unix();
    if title.gate.judge(Some(version), now).verdict == Verdict::Refused {
        return outdated(title, true, title.gate.needed(now));
    }
    let Some(proof) = proof(nick, secret) else { return refuse(Status::BadRequest) };
    let signed_in = shared.signin.prove(ip.into(), &title.realm, proof, false).await.map_err(failed)?;
    let account = signed_in.map_err(Ok)?.account.id;
    let allowed = {
        let key = (account, title.board_results.map(|_| title.name.clone()));
        let mut window = lock(&shared.board_window);
        let allowed = window.count(&key) < title.board_results.unwrap_or(shared.limits.board_results);
        if allowed {
            window.add(key);
        }
        allowed
    };
    if !allowed {
        log::warn!("account {account} score refused: rate limit");
        return refuse(Status::Limited);
    }
    let Some(rule) = title.scores.get(board) else { return refuse(Status::NotCounted) };
    if !rule.is_possible(value) {
        log::warn!("account {account} score of {} refused: {value} on board {board}", title.name);
        return refuse(Status::Implausible);
    }
    let new = NewScore { value, version: version.into(), platform: platform.into() };
    let (of, on) = (title.name.clone(), board.to_owned());
    let job = move |store: &mut Store| store.hand_in_score(&of, &on, rule, account, &new, now);
    let handed = shared.db.call(job).await.map_err(failed)?;
    if handed.better {
        shared.metrics.board_results.one();
        log::info!("account {account} score on board {board} of {} (version {version})", title.name);
    }
    let mut out = vec![Status::Ok as u8];
    push_field(&mut out, if handed.better { b"1" } else { b"0" });
    push_field(&mut out, handed.best.to_string().as_bytes());
    push_field(&mut out, handed.rank.map(|rank| rank.to_string()).unwrap_or_default().as_bytes());
    push_field(&mut out, handed.players.to_string().as_bytes());
    Ok(out)
}

pub(super) async fn read(
    shared: &Arc<Shared>,
    ip: Ipv4Addr,
    fields: &[&[u8]],
) -> std::result::Result<Vec<u8>, Refused> {
    let refuse = |status| Err(Ok(status));
    let &[name, nick, secret, version, board, view, at, count] = fields else { return refuse(Status::BadRequest) };
    let Some(title) = title(shared, name, |title| !title.scores.is_empty()) else { return refuse(Status::Disabled) };
    if text(version, MAX_TEXT).is_none() {
        return refuse(Status::BadRequest);
    }
    let account = if nick.is_empty() && secret.is_empty() {
        None
    } else {
        let Some(proof) = proof(nick, secret) else { return refuse(Status::BadRequest) };
        let signed_in = shared.signin.prove(ip.into(), &title.realm, proof, false).await.map_err(failed)?;
        Some(signed_in.map_err(Ok)?.account.id)
    };
    // Accounts have numbers above 0, addresses get those below.
    let reader = account.unwrap_or(-1 - i64::from(u32::from(ip)));
    if !lock(&shared.board_reads).take(reader, 1.0) {
        return refuse(Status::Limited);
    }
    let Some((view, count)) = which(account.unwrap_or(0), view, at, count) else { return refuse(Status::BadRequest) };
    // Nobody's friends, and nobody's own place.
    if account.is_none() && matches!(view, View::Friends(..) | View::Around(0) | View::Player(0)) {
        return refuse(Status::BadRequest);
    }
    let Some(board) = text(board, MAX_TEXT).filter(|board| title.scores.get(board).is_some()) else {
        return refuse(Status::BadRequest);
    };
    let (of, board) = (title.name.clone(), board.to_owned());
    let job = move |store: &mut Store| store.scores(&of, &board, view, count);
    let (players, lines) = shared.db.call(job).await.map_err(failed)?;
    shared.metrics.board_reads.one();
    Ok(reply(players, &lines))
}

fn reply(players: i64, lines: &[(i64, Score)]) -> Vec<u8> {
    let mut out = vec![Status::Ok as u8];
    push_field(&mut out, players.to_string().as_bytes());
    push_field(&mut out, LINE_FIELDS.as_bytes());
    for (rank, score) in lines {
        push_field(&mut out, rank.to_string().as_bytes());
        push_field(&mut out, score.account.to_string().as_bytes());
        push_field(&mut out, score.nick.as_bytes());
        push_field(&mut out, score.value.to_string().as_bytes());
        push_field(&mut out, score.version.as_bytes());
        push_field(&mut out, score.platform.as_bytes());
        push_field(&mut out, score.time.to_string().as_bytes());
    }
    out
}
