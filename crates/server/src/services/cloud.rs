// SPDX-License-Identifier: MIT
//! Cross-save on the account channel: one profile bundle per account and title.
//!
//! ```text
//! INFO                                                       OK, present (0 or 1), then the slot's fields
//! UPLOAD size, sha256, platform, version, profile, saved     OK, then the client sends the bundle in records of at
//!                                                            most 60000 bytes; then OK and the slot's fields
//! DOWNLOAD                                                   OK and the slot's fields, then the bundle in records
//! DELETE                                                     OK or EMPTY
//! ```
//!
//! Every request starts with title, name and password (or no name and a device key). The slot's fields: size, sha256, uploaded, platform, version,
//! profile, saved.

use crate::Result;
use crate::core::store::{CloudInfo, pack, unpack};
use crate::lock;
use crate::server::Shared;
use crate::services::account_channel::{Channel, proof, title};
use sha2::{Digest, Sha256};
use std::io;
use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::OwnedSemaphorePermit;
use warriorspy_proto::channel::{CLOUD_CHUNK, Status, op, parse_message, push_field};

/// Transfers of one account at the same time: one, and one more after a connection that broke.
const PER_ACCOUNT: usize = 2;
/// A transfer may last this long, and a second more for every `PACE` bytes: one that does not move must not keep its
/// place from others.
const GRACE: Duration = Duration::from_secs(30);
const PACE: usize = 4096;
/// The longest profile name (the game's own limit).
const MAX_PROFILE: usize = 15;

/// Latin-1, as the games write their profile names.
fn from_latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&c| char::from(c)).collect()
}

fn to_latin1(text: &str) -> Vec<u8> {
    text.chars().map(|c| u8::try_from(c).unwrap_or(b'?')).collect()
}

fn push_info(out: &mut Vec<u8>, info: &CloudInfo) {
    push_field(out, info.size.to_string().as_bytes());
    push_field(out, &info.sha);
    push_field(out, info.uploaded.to_string().as_bytes());
    push_field(out, info.platform.as_bytes());
    push_field(out, info.version.as_bytes());
    push_field(out, &to_latin1(&info.profile));
    push_field(out, info.saved.to_string().as_bytes());
}

/// A place among the transfers, for as long as it is held.
struct Transfer {
    shared: Arc<Shared>,
    account: i64,
    ip: Ipv4Addr,
    started: Instant,
    _place: OwnedSemaphorePermit,
}

impl Transfer {
    async fn start(shared: &Arc<Shared>, account: i64, ip: Ipv4Addr) -> Option<Self> {
        // One address gets half of the places, however many accounts it has.
        let per_address = (shared.limits.cloud_transfers as usize / 2).max(PER_ACCOUNT);
        let waiting = Arc::clone(&shared.cloud_places).acquire_owned();
        let place = tokio::time::timeout(Duration::from_secs(10), waiting).await.ok()?.ok()?;
        let mut active = lock(&shared.cloud_active);
        let count = |same: &dyn Fn(&(i64, Ipv4Addr)) -> bool| active.iter().filter(|transfer| same(transfer)).count();
        if count(&|of| of.0 == account) >= PER_ACCOUNT || count(&|of| of.1 == ip) >= per_address {
            return None;
        }
        active.push((account, ip));
        Some(Self { shared: Arc::clone(shared), account, ip, started: Instant::now(), _place: place })
    }

    /// Runs one step of the transfer; an error when it is too slow with `moved` bytes done.
    async fn step<R>(&self, moved: usize, step: impl Future<Output = io::Result<R>>) -> io::Result<R> {
        let end = self.started + GRACE + Duration::from_secs((moved / PACE) as u64);
        tokio::time::timeout_at(end.into(), step).await.unwrap_or_else(|_| {
            log::warn!("account {} cross-save refused: too slow, {moved} bytes in all", self.account);
            Err(io::ErrorKind::TimedOut.into())
        })
    }
}

impl Drop for Transfer {
    fn drop(&mut self) {
        let mut active = lock(&self.shared.cloud_active);
        if let Some(at) = active.iter().position(|transfer| *transfer == (self.account, self.ip)) {
            active.swap_remove(at);
        }
    }
}

/// What an upload announces.
fn announced(fields: &[&[u8]]) -> Option<CloudInfo> {
    let &[size, sha, platform, version, profile, saved] = fields else { return None };
    let ascii = |text: &[u8]| Some(std::str::from_utf8(text).ok().filter(|text| text.is_ascii())?.trim().to_owned());
    let number = |text: &[u8]| ascii(text)?.parse::<i64>().ok();
    let info = CloudInfo {
        size: number(size)?,
        sha: sha.to_vec(),
        uploaded: 0,
        platform: ascii(platform)?,
        version: ascii(version)?,
        profile: from_latin1(profile),
        saved: number(saved)?,
    };
    let valid = info.size > 0
        && sha.len() == 32
        && platform.len() <= 32
        && version.len() <= 32
        && (1..=MAX_PROFILE).contains(&profile.len())
        && (0..1 << 40).contains(&info.saved);
    valid.then_some(info)
}

pub async fn serve(shared: &Arc<Shared>, channel: &mut Channel<'_>, ip: Ipv4Addr, request: &[u8]) -> Result<()> {
    let Some((op, fields)) =
        parse_message(request).filter(|(op, fields)| fields.len() == if *op == op::CLOUD_UPLOAD { 9 } else { 3 })
    else {
        return Ok(channel.status(Status::BadRequest).await?);
    };
    let Some(title) = title(shared, fields[0], |title| title.services.cloud) else {
        return Ok(channel.status(Status::Disabled).await?);
    };
    let Some(proof) = proof(fields[1], fields[2]) else {
        return Ok(channel.status(Status::BadRequest).await?);
    };
    let account = match shared.signin.prove(ip.into(), &title.realm, proof, false).await? {
        Ok(signed_in) => signed_in.account.id,
        Err(status) => return Ok(channel.status(status).await?),
    };
    let allowed = {
        let mut window = lock(&shared.cloud_window);
        let allowed = window.count(&account) < shared.limits.cloud_ops;
        if allowed {
            window.add(account);
        }
        allowed
    };
    if !allowed {
        log::warn!("account {account} cross-save refused: rate limit");
        return Ok(channel.status(Status::Limited).await?);
    }
    let (name, home) = (title.name.clone(), title.is_home());
    match op {
        op::CLOUD_INFO => {
            let info = shared.db.call(move |store| store.cloud_info(account, &name, home)).await?;
            let mut reply = vec![Status::Ok as u8];
            push_field(&mut reply, if info.is_some() { b"1" } else { b"0" });
            if let Some(info) = info {
                push_info(&mut reply, &info);
            }
            Ok(channel.send(&reply).await?)
        }
        op::CLOUD_DELETE => {
            let gone = shared.db.call(move |store| store.cloud_delete(account, &name, home)).await?;
            if gone {
                log::info!("account {account} cross-save deleted");
            }
            Ok(channel.status(if gone { Status::Ok } else { Status::Empty }).await?)
        }
        op::CLOUD_DOWNLOAD => {
            let Some(transfer) = Transfer::start(shared, account, ip).await else {
                return Ok(channel.status(Status::Limited).await?);
            };
            let stored = shared.db.call(move |store| {
                Ok(store.cloud_info(account, &name, home)?.zip(store.cloud_data(account, &name, home)?))
            });
            let Some((info, packed)) = stored.await? else {
                return Ok(channel.status(Status::Empty).await?);
            };
            let mut reply = vec![Status::Ok as u8];
            push_info(&mut reply, &info);
            let data = tokio::task::spawn_blocking(move || unpack(&packed, info.size, &info.sha)).await;
            let data = match data.map_err(|_| crate::Error::Stopped)? {
                Ok(data) => data,
                Err(error) => {
                    log::error!("account {account}: {error}");
                    return Err(error);
                }
            };
            channel.send(&reply).await?;
            for (at, chunk) in data.chunks(CLOUD_CHUNK).enumerate() {
                transfer.step(at * CLOUD_CHUNK, channel.send(chunk)).await?;
            }
            shared.metrics.cloud_downloads.one();
            log::info!("account {account} cross-save downloaded ({} bytes)", data.len());
            Ok(())
        }
        _ => {
            let Some(info) = announced(&fields[3..]) else {
                return Ok(channel.status(Status::BadRequest).await?);
            };
            upload(shared, channel, (account, ip), title.name.clone(), home, title.cloud_bytes, info).await
        }
    }
}

async fn upload(
    shared: &Arc<Shared>,
    channel: &mut Channel<'_>,
    (account, ip): (i64, Ipv4Addr),
    title: String,
    home: bool,
    cap: Option<u64>,
    info: CloudInfo,
) -> Result<()> {
    if info.size.unsigned_abs() > cap.unwrap_or(shared.limits.cloud_bytes) {
        log::warn!("account {account} cross-save refused: {} bytes over the cap", info.size);
        return Ok(channel.status(Status::TooLarge).await?);
    }
    if shared.db.call(|store| store.cloud_total()).await? >= shared.limits.cloud_total {
        log::warn!("account {account} cross-save refused: storage full");
        return Ok(channel.status(Status::Full).await?);
    }
    let Some(transfer) = Transfer::start(shared, account, ip).await else {
        return Ok(channel.status(Status::Limited).await?);
    };
    channel.status(Status::Ok).await?;
    let size = info.size as usize;
    let mut data = Vec::new();
    while data.len() < size {
        match transfer.step(data.len(), channel.receive(CLOUD_CHUNK, 60)).await? {
            Some(chunk) if data.len() + chunk.len() <= size => data.extend_from_slice(&chunk),
            _ => return Ok(channel.status(Status::BadRequest).await?),
        }
    }
    let sha = info.sha.clone();
    let packing =
        tokio::task::spawn_blocking(move || (Sha256::digest(&data).as_slice() == sha).then(|| pack(&data)).transpose());
    let Some(packed) = packing.await.map_err(|_| crate::Error::Stopped)?? else {
        log::warn!("account {account} cross-save upload failed its checksum");
        return Ok(channel.status(Status::BadRequest).await?);
    };
    let (stored, platform) = (packed.len(), info.platform.clone());
    let info = shared.db.call(move |store| {
        store.cloud_put(account, &title, home, &info, &packed)?;
        store.cloud_info(account, &title, home)
    });
    let info = match info.await {
        Err(error) if error.cannot_store() => return Ok(channel.status(Status::Full).await?),
        info => info?.ok_or(crate::Error::Damaged("the cross-save just stored is gone"))?,
    };
    shared.metrics.cloud_uploads.one();
    log::info!("account {account} cross-save uploaded from {platform}: {size} bytes, {stored} stored");
    let mut reply = vec![Status::Ok as u8];
    push_info(&mut reply, &info);
    Ok(channel.send(&reply).await?)
}
