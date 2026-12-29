// SPDX-License-Identifier: MIT
//! Passwords, tickets and what limits guessing them. The games and the website share all of it.

use crate::core::limits::{Buckets, Limits, Window};
use crate::core::metrics::Metrics;
use crate::core::password::{self, Form, Letters, Verifier};
use crate::core::store::{Account, Db, DeviceId, device_id};
use crate::core::versions::Version;
use crate::core::{logging, random};
use crate::titles::Title;
use crate::{Error, Result, lock};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use warriorspy_proto::channel::Status;
use zeroize::Zeroizing;

/// How long a sign-in's ticket admits its account to the chat service, once.
const TICKET_LIFE: Duration = Duration::from_secs(60);
/// How long the sign-in after making an account needs no second slow check.
const FRESH_LIFE: Duration = Duration::from_secs(60);

struct Ticket {
    expires: Instant,
    title: String,
    pass: Pass,
}

/// A password that was hashed a moment ago to make its account. A game signs in right after that: when many new players
/// come at the same time, the same work a second time would be half of all there is.
struct Fresh {
    expires: Instant,
    ip: IpAddr,
    /// Of the password, the verifier's salt and this process's secret: of no use to anybody without its memory.
    mark: [u8; 32],
}

/// What a ticket admits to the chat service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pass {
    pub account: i64,
    pub nick: String,
    /// When the account got the password this rests on.
    pub password_changed: i64,
    /// The device whose key this rests on.
    pub device: Option<DeviceId>,
    /// The game's version; `None` for the original protocol's sign-in, which knows no versions.
    pub version: Option<Version>,
}

/// What a request proves its account with.
#[derive(Clone, Copy)]
pub enum Proof<'a> {
    Password(&'a str, &'a [u8]),
    /// A device key names its account.
    Key(&'a [u8; 32]),
}

/// An account that proved itself, and with which device's key, if so.
pub struct SignedIn {
    pub account: Account,
    pub device: Option<DeviceId>,
}

/// Failed sign-ins count per address and per account: a known account by its number, so a new name does not reset
/// the count.
#[derive(Clone, PartialEq, Eq, Hash)]
enum Guessed {
    Account(i64),
    Name(String, String),
}

pub struct SignIn {
    db: Db,
    limits: Arc<Limits>,
    metrics: Arc<Metrics>,
    /// Every address may connect: limits per address apply (on a LAN all players share one router).
    internet: bool,
    cost: u8,
    checks: Arc<Semaphore>,
    handshakes: Mutex<Buckets<IpAddr>>,
    failures: Mutex<Window<IpAddr>>,
    account_failures: Mutex<Window<Guessed>>,
    created_hour: Mutex<Window<IpAddr>>,
    created_day: Mutex<Window<IpAddr>>,
    tickets: Mutex<HashMap<[u8; 32], Ticket>>,
    /// By account.
    fresh: Mutex<HashMap<i64, Fresh>>,
    secret: [u8; 32],
}

/// A password check for a client that may leave in the middle of it (its future is dropped). Waiting in the queue
/// costs nothing; a check that was started is counted, or leaving early would be a way around the limits.
struct Attempt<F: FnMut()> {
    started: AtomicBool,
    count: F,
    finished: bool,
}

impl<F: FnMut()> Attempt<F> {
    fn new(count: F) -> Self {
        Self { started: AtomicBool::default(), count, finished: false }
    }

    fn finish(mut self) {
        self.finished = true;
    }
}

impl<F: FnMut()> Drop for Attempt<F> {
    fn drop(&mut self) {
        if !self.finished && self.started.load(Ordering::Relaxed) {
            (self.count)();
        }
    }
}

impl SignIn {
    pub fn new(db: Db, limits: Arc<Limits>, metrics: Arc<Metrics>, internet: bool, cost: u8) -> Self {
        let handshakes = Buckets::new(limits.handshakes_per_ip, limits.handshakes_per_ip * 5);
        // More at a time than there are cores take more memory and are ready no sooner.
        let cores = std::thread::available_parallelism().map_or(1, usize::from);
        let checks = Arc::new(Semaphore::new((limits.password_checks.clamp(1, 64) as usize).min(cores)));
        Self {
            db,
            limits,
            metrics,
            internet,
            cost,
            checks,
            handshakes: Mutex::new(handshakes),
            failures: Mutex::new(Window::new(600)),
            account_failures: Mutex::new(Window::new(600)),
            created_hour: Mutex::new(Window::new(3600)),
            created_day: Mutex::new(Window::new(86_400)),
            tickets: Mutex::default(),
            fresh: Mutex::default(),
            secret: random::bytes(),
        }
    }

    pub fn handshake(&self, ip: IpAddr) -> bool {
        lock(&self.handshakes).take(ip, 1.0)
    }

    /// Password hashing on a worker thread, a bounded number at a time. The bound holds also when the client that
    /// asked is gone meanwhile.
    async fn work<R: Send + 'static>(
        &self,
        started: &AtomicBool,
        job: impl FnOnce() -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let permit = Arc::clone(&self.checks).acquire_owned().await.map_err(|_| Error::Stopped)?;
        started.store(true, Ordering::Relaxed);
        let done = tokio::task::spawn_blocking(move || {
            let result = job();
            drop(permit);
            result
        });
        done.await.map_err(|_| Error::Stopped)?
    }

    /// A verifier for a new password.
    pub async fn verifier(&self, password: &[u8], scheme: Option<&str>) -> Result<Verifier> {
        self.verifier_for(password, scheme, &AtomicBool::default()).await
    }

    async fn verifier_for(&self, password: &[u8], scheme: Option<&str>, started: &AtomicBool) -> Result<Verifier> {
        let scheme = scheme.map_or_else(|| password::scheme(self.cost), Into::into);
        let password = Zeroizing::new(password.to_vec());
        self.work(started, move || Verifier::new(&password, scheme)).await
    }

    fn mark(&self, salt: &[u8], password: &[u8]) -> [u8; 32] {
        Sha256::new().chain_update(self.secret).chain_update(salt).chain_update(password).finalize().into()
    }

    /// Whether this address made the account with this password just now. Once: whatever the answer, the next time the
    /// verifier decides.
    fn just_made(&self, ip: IpAddr, account: &Account, password: &[u8]) -> bool {
        let known = {
            let mut fresh = lock(&self.fresh);
            fresh.get(&account.id).is_some_and(|known| known.ip == ip).then(|| fresh.remove(&account.id)).flatten()
        };
        known.is_some_and(|known| {
            let same = known.mark.ct_eq(&self.mark(&account.verifier.salt, password));
            known.expires >= Instant::now() && bool::from(same)
        })
    }

    fn locked(&self, ip: IpAddr, guessed: &Guessed) -> bool {
        lock(&self.failures).count(&ip) >= self.limits.login_failures
            || lock(&self.account_failures).count(guessed) >= self.limits.account_failures
    }

    fn failed(&self, ip: IpAddr, guessed: Guessed) {
        self.metrics.sign_ins_failed.one();
        lock(&self.failures).add(ip);
        lock(&self.account_failures).add(guessed);
    }

    /// The account when the password is right, else why not. An old password typed in small letters also tries its
    /// capitals; both together count as one failure. An old verifier is replaced on success.
    ///
    /// `capitals_only`: the game's keyboard has no small letters, so a password with some in it cannot be right:
    /// [`Status::UpdateRequired`].
    pub async fn check(
        &self,
        ip: IpAddr,
        realm: &str,
        nick: &str,
        password: &[u8],
        capitals_only: bool,
    ) -> Result<std::result::Result<Account, Status>> {
        // A system keyboard may type them all the same.
        let capitals_only = capitals_only && Letters::of(password) != Letters::Small;
        self.check_form(ip, realm, nick, password, Form::Plain, capitals_only).await
    }

    /// The original protocol's sign-in with the password's MD5 digest, only for accounts that still have the
    /// original verifier.
    pub async fn check_digest(
        &self,
        ip: IpAddr,
        realm: &str,
        nick: &str,
        digest: &str,
    ) -> Result<std::result::Result<Account, Status>> {
        self.check_form(ip, realm, nick, digest.as_bytes(), Form::Digest, false).await
    }

    async fn check_form(
        &self,
        ip: IpAddr,
        realm: &str,
        nick: &str,
        password: &[u8],
        form: Form,
        capitals_only: bool,
    ) -> Result<std::result::Result<Account, Status>> {
        let account = {
            let (realm, nick) = (realm.to_owned(), nick.to_owned());
            self.db.call(move |store| store.find_by_any_name(&realm, &nick)).await?
        };
        let guessed = match &account {
            Some(account) => Guessed::Account(account.id),
            None => Guessed::Name(realm.into(), nick.to_lowercase()),
        };
        if self.locked(ip, &guessed) {
            self.metrics.sign_ins_failed.one();
            return Ok(Err(Status::Limited));
        }
        if capitals_only && account.as_ref().is_some_and(|account| account.letters == Letters::Small) {
            self.failed(ip, guessed);
            return Ok(Err(Status::UpdateRequired));
        }
        let account = account.filter(|account| form == Form::Plain || account.verifier.scheme == password::LEGACY);
        let mut right = None;
        let attempt = Attempt::new(|| self.failed(ip, guessed.clone()));
        if let Some(account) = &account
            && form == Form::Plain
            && self.just_made(ip, account, password)
        {
            right = Some(Zeroizing::new(password.to_vec()));
        } else if let Some(account) = &account {
            let letters = if form == Form::Plain { account.letters } else { Letters::Capitals };
            for candidate in password::candidates(password, letters) {
                let verifier = account.verifier.clone();
                let tried = candidate.clone();
                if self.work(&attempt.started, move || verifier.matches(&tried, form)).await? {
                    right = Some(candidate);
                    break;
                }
            }
        }
        attempt.finish();
        let (Some(mut account), Some(password)) = (account, right) else {
            self.failed(ip, guessed);
            return Ok(Err(Status::Denied));
        };
        if account.disabled {
            self.metrics.sign_ins_failed.one();
            return Ok(Err(Status::Suspended));
        }
        if form == Form::Plain && account.verifier.scheme != password::scheme(self.cost) {
            let verifier = self.verifier(&password, None).await?;
            let (id, before, stored) = (account.id, account.clone(), verifier.clone());
            match self.db.call(move |store| store.set_verifier(&before, &stored)).await {
                Ok(_) => {
                    log::info!("account {id} password verifier upgraded to {}", verifier.scheme);
                    account.verifier = verifier;
                }
                // The old one is still good: the next sign-in tries again.
                Err(error) if error.cannot_store() => {
                    log::warn!("account {id} keeps its old password verifier: {error}")
                }
                Err(error) => return Err(error),
            }
        }
        self.metrics.sign_ins.one();
        Ok(Ok(account))
    }

    /// The account of a password or a device key, else why not.
    pub async fn prove(
        &self,
        ip: IpAddr,
        realm: &str,
        proof: Proof<'_>,
        capitals_only: bool,
    ) -> Result<std::result::Result<SignedIn, Status>> {
        let key = match proof {
            Proof::Password(nick, password) => {
                let checked = self.check(ip, realm, nick, password, capitals_only).await?;
                return Ok(checked.map(|account| SignedIn { account, device: None }));
            }
            Proof::Key(key) => device_id(key),
        };
        // Nobody guesses 32 random bytes; the limit is for the server's sake.
        if lock(&self.failures).count(&ip) >= self.limits.login_failures {
            self.metrics.sign_ins_failed.one();
            return Ok(Err(Status::Limited));
        }
        let days = self.limits.device_days;
        let account = self.db.call(move |store| store.use_device(&key, days)).await?;
        let Some(account) = account.filter(|account| account.realm == realm.as_bytes()) else {
            self.metrics.sign_ins_failed.one();
            lock(&self.failures).add(ip);
            return Ok(Err(Status::Denied));
        };
        if account.disabled {
            self.metrics.sign_ins_failed.one();
            return Ok(Err(Status::Suspended));
        }
        self.metrics.sign_ins.one();
        Ok(Ok(SignedIn { account, device: Some(key) }))
    }

    /// A new key for a device of an account that just proved itself. Only the device gets to know it.
    /// None when the database cannot take it now.
    pub async fn new_key(&self, account: &Account, name: &str, platform: &str) -> Result<Option<([u8; 32], DeviceId)>> {
        let key = random::bytes();
        let id = device_id(&key);
        let (account, name, platform) = (account.clone(), name.to_owned(), platform.to_owned());
        let most = self.limits.devices;
        self.db
            .call(move |store| store.add_device(&account, &id, &name, &platform, most))
            .await
            .map(|_| Some((key, id)))
            .or_else(|error| if error.cannot_store() { Ok(None) } else { Err(error) })
    }

    fn may_create(&self, ip: IpAddr) -> bool {
        !self.internet
            || (lock(&self.created_hour).count(&ip) < self.limits.accounts_per_hour
                && lock(&self.created_day).count(&ip) < self.limits.accounts_per_day)
    }

    fn refuse_creation(ip: IpAddr) -> Result<std::result::Result<i64, Status>> {
        logging::refused(ip, "account creation", "rate limit");
        Ok(Err(Status::Limited))
    }

    /// Makes an account; its number, or why not. `original`: the clear-text request of the original protocol, whose
    /// passwords are in any case.
    pub async fn create(
        &self,
        ip: IpAddr,
        realm: &str,
        nick: &str,
        password: &[u8],
        letters: Letters,
        original: bool,
    ) -> Result<std::result::Result<i64, Status>> {
        if !self.may_create(ip) {
            return Self::refuse_creation(ip);
        }
        let (realm, nick) = (realm.to_owned(), nick.to_owned());
        let (total, taken) = {
            let (realm, nick) = (realm.clone(), nick.clone());
            self.db.call(move |store| Ok((store.count()?, store.name_taken(&realm, &nick, None)?))).await?
        };
        if total.unsigned_abs() >= self.limits.accounts_total {
            log::warn!("account creation refused: database full");
            return Ok(Err(Status::Full));
        }
        if taken {
            return Ok(Err(Status::Taken));
        }
        let count = || {
            lock(&self.created_hour).add(ip);
            lock(&self.created_day).add(ip);
        };
        let attempt = Attempt::new(count);
        let scheme = original.then_some(password::LEGACY);
        let verifier = self.verifier_for(password, scheme, &attempt.started).await?;
        attempt.finish();
        // Again: other requests of this address may have come through while this one was hashed.
        if !self.may_create(ip) {
            return Self::refuse_creation(ip);
        }
        count();
        let mark = self.mark(&verifier.salt, password);
        let id = match self.db.call(move |store| store.create(&realm, &nick, &verifier, letters)).await {
            Ok(Some(id)) => id,
            Ok(None) => return Ok(Err(Status::Taken)),
            // "Not taking new accounts right now" says more than a connection that ends.
            Err(error) if error.cannot_store() => return Ok(Err(Status::Full)),
            Err(error) => return Err(error),
        };
        self.metrics.accounts_created.one();
        if !original {
            lock(&self.fresh).insert(id, Fresh { expires: Instant::now() + FRESH_LIFE, ip, mark });
        }
        log::info!("account {id} created from {ip}{}", if original { " (clear-text request)" } else { "" });
        Ok(Ok(id))
    }

    /// A ticket for the chat service, so no password crosses that connection.
    pub fn ticket(&self, title: &Title, of: &SignedIn, version: Version) -> [u8; 32] {
        let token = random::bytes();
        let mut tickets = lock(&self.tickets);
        let now = Instant::now();
        tickets.retain(|_, ticket| ticket.expires >= now);
        tickets.insert(
            token,
            Ticket {
                expires: now + TICKET_LIFE,
                title: title.name.clone(),
                pass: Pass {
                    account: of.account.id,
                    nick: of.account.nick.clone(),
                    password_changed: of.account.password_changed,
                    device: of.device,
                    version: Some(version),
                },
            },
        );
        token
    }

    /// What a ticket admits to; it is used up.
    pub fn redeem(&self, token: &[u8; 32], title: &Title) -> Option<Pass> {
        let ticket = lock(&self.tickets).remove(token)?;
        (ticket.expires >= Instant::now() && ticket.title == title.name).then_some(ticket.pass)
    }

    /// Drops an account's unused tickets.
    pub fn drop_tickets(&self, account: i64) {
        lock(&self.tickets).retain(|_, ticket| ticket.pass.account != account);
    }

    /// Drops a device's unused tickets.
    pub fn drop_device(&self, device: &DeviceId) {
        lock(&self.tickets).retain(|_, ticket| ticket.pass.device.as_ref() != Some(device));
    }

    /// Forgets what no longer counts.
    pub fn tidy(&self) {
        lock(&self.handshakes).tidy();
        lock(&self.failures).tidy();
        lock(&self.account_failures).tidy();
        lock(&self.created_hour).tidy();
        lock(&self.created_day).tidy();
        lock(&self.fresh).retain(|_, fresh| fresh.expires >= Instant::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ini::Ini;
    use crate::core::store::test_store;
    use crate::titles::Titles;

    fn sign_in(limits: Limits, internet: bool) -> SignIn {
        let (db, _) = Db::start(test_store()).unwrap();
        SignIn::new(db, Arc::new(limits), Arc::default(), internet, 4)
    }

    /// Nobody else can have a password checked while this is held.
    async fn all_checks(sign_in: &SignIn) -> tokio::sync::OwnedSemaphorePermit {
        let all = sign_in.checks.available_permits() as u32;
        Arc::clone(&sign_in.checks).acquire_many_owned(all).await.unwrap()
    }

    const IP: IpAddr = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 1));

    #[tokio::test]
    async fn one_refused_password_is_one_failure() {
        let sign_in = sign_in(Limits { login_failures: 2, ..Limits::default() }, true);
        sign_in.create(IP, "fsw", "CAPS", b"CAPS1234", Letters::AnyCase, false).await.unwrap().ok().unwrap();
        let account = sign_in.check(IP, "fsw", "caps", b"caps1234", false).await.unwrap().ok().unwrap();
        assert_eq!(account.nick, "CAPS");
        let wrong = |password: &'static [u8]| sign_in.check(IP, "fsw", "caps", password, false);
        assert_eq!(wrong(b"caps9999").await.unwrap().err(), Some(Status::Denied));
        assert_eq!(lock(&sign_in.failures).count(&IP), 1);
        assert_eq!(wrong(b"x").await.unwrap().err(), Some(Status::Denied));
        assert_eq!(wrong(b"CAPS1234").await.unwrap().err(), Some(Status::Limited));
        let other = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2));
        assert!(sign_in.check(other, "fsw", "CAPS", b"CAPS1234", false).await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn a_new_account_signs_in_without_a_second_check() {
        let (db, _) = Db::start(test_store()).unwrap();
        let sign_in = SignIn::new(db, Arc::new(Limits::default()), Arc::default(), true, 4);
        let other = IpAddr::V4(std::net::Ipv4Addr::new(10, 0, 0, 2));
        let make = async |nick: &str| {
            sign_in.create(IP, "fsw", nick, b"SeCret12", Letters::Small, false).await.unwrap().ok().unwrap();
        };
        let brief = Duration::from_millis(100);
        // Whether the answer comes while no slow check may run.
        let check = async |ip, nick: &str, password: &[u8]| {
            let _all = all_checks(&sign_in).await;
            let checking = sign_in.check(ip, "fsw", nick, password, false);
            tokio::time::timeout(brief, checking).await.ok().map(|answer| answer.unwrap().err())
        };
        make("One").await;
        assert_eq!(check(other, "One", b"SeCret12").await, None, "only for the address that made it");
        assert_eq!(check(IP, "ONE", b"SeCret12").await, Some(None));
        assert_eq!(check(IP, "One", b"SeCret12").await, None, "only once");
        make("Two").await;
        assert_eq!(check(IP, "Two", b"SECRET12").await, None, "a wrong one is checked like any other");
        assert_eq!(check(IP, "Two", b"SeCret12").await, None, "and leaves nothing behind");
        make("Three").await;
        let wrong = sign_in.check(IP, "fsw", "Three", b"SECRET12", false).await.unwrap().err();
        assert_eq!((wrong, lock(&sign_in.failures).count(&IP)), (Some(Status::Denied), 1));
        make("Four").await;
        lock(&sign_in.fresh).values_mut().for_each(|fresh| fresh.expires = Instant::now() - brief);
        assert_eq!(check(IP, "Four", b"SeCret12").await, None, "too late");
        sign_in.tidy();
        assert!(lock(&sign_in.fresh).is_empty());
    }

    #[tokio::test]
    async fn the_case_of_a_new_password_counts() {
        let sign_in = sign_in(Limits::default(), true);
        for (nick, password) in [("Small", &b"SeCret12"[..]), ("Capitals", b"SECRET12")] {
            sign_in.create(IP, "fsw", nick, password, Letters::of(password), false).await.unwrap().ok().unwrap();
        }
        let check = async |nick: &str, password: &[u8], capitals_only| {
            sign_in.check(IP, "fsw", nick, password, capitals_only).await.unwrap().err()
        };
        assert_eq!(check("SMALL", b"SeCret12", false).await, None);
        assert_eq!(check("Small", b"SECRET12", false).await, Some(Status::Denied));
        assert_eq!(check("Capitals", b"secret12", false).await, Some(Status::Denied));
        // A game that types only capitals hears why it cannot work, and it counts as a failure.
        let failures = lock(&sign_in.failures).count(&IP);
        assert_eq!(check("Small", b"SECRET12", true).await, Some(Status::UpdateRequired));
        assert_eq!(lock(&sign_in.failures).count(&IP), failures + 1);
        assert_eq!(check("Small", b"SeCret12", true).await, None, "its system keyboard typed them");
        assert_eq!(check("Capitals", b"SECRET12", true).await, None);
        assert_eq!(check("Capitals", b"SECRET13", true).await, Some(Status::Denied));
    }

    #[tokio::test]
    async fn a_stronger_verifier_keeps_the_case() {
        let mut sign_in = sign_in(Limits::default(), true);
        sign_in.create(IP, "fsw", "Small", b"SeCret12", Letters::Small, false).await.unwrap().ok().unwrap();
        sign_in.cost = 5;
        let account = sign_in.check(IP, "fsw", "Small", b"SeCret12", false).await.unwrap().ok().unwrap();
        assert_eq!(account.verifier.scheme, "scrypt$5$8$2");
        let account = sign_in.check(IP, "fsw", "Small", b"SeCret12", false).await.unwrap().ok().unwrap();
        assert_eq!(account.letters, Letters::Small);
    }

    #[tokio::test]
    async fn leaving_early_is_no_way_around_the_limits() {
        let (db, _) = Db::start(test_store()).unwrap();
        // A cost that takes long enough to leave in the middle.
        let sign_in = SignIn::new(db, Arc::new(Limits::default()), Arc::default(), true, 14);
        sign_in.create(IP, "fsw", "SLOW", b"SLOWPASS", Letters::AnyCase, false).await.unwrap().ok().unwrap();
        let failures = || lock(&sign_in.failures).count(&IP);
        let all = all_checks(&sign_in).await;
        let brief = std::time::Duration::from_millis(20);
        let queued = tokio::time::timeout(brief, sign_in.check(IP, "fsw", "SLOW", b"WRONG", false)).await;
        assert!(queued.is_err() && failures() == 0, "waiting costs nothing");
        drop(all);
        let running = tokio::time::timeout(brief, sign_in.check(IP, "fsw", "SLOW", b"WRONG", false)).await;
        assert!(running.is_err() && failures() == 1, "a started check counts");
        let made = lock(&sign_in.created_hour).count(&IP);
        let running =
            tokio::time::timeout(brief, sign_in.create(IP, "fsw", "LEFT", b"x", Letters::AnyCase, false)).await;
        assert!(running.is_err() && lock(&sign_in.created_hour).count(&IP) == made + 1);
    }

    #[tokio::test]
    async fn creation_limits_hold_for_requests_at_the_same_time() {
        let sign_in = Arc::new(sign_in(Limits { accounts_per_hour: 3, ..Limits::default() }, true));
        let tasks: Vec<_> = (0..8)
            .map(|number| {
                let sign_in = Arc::clone(&sign_in);
                tokio::spawn(async move {
                    sign_in
                        .create(IP, "fsw", &format!("N{number}"), b"x", Letters::AnyCase, false)
                        .await
                        .unwrap()
                        .is_ok()
                })
            })
            .collect();
        let mut made = 0;
        for task in tasks {
            made += u32::from(task.await.unwrap());
        }
        assert_eq!(made, 3);
    }

    #[tokio::test]
    async fn a_full_disk_has_an_answer() {
        let (db, _) = Db::start(crate::core::store::full_store()).unwrap();
        let sign_in = SignIn::new(db, Arc::new(Limits::default()), Arc::default(), false, 4);
        for number in 0..200 {
            let nick = format!("Player{number}x");
            match sign_in.create(IP, "fsw", &nick, b"x", Letters::AnyCase, false).await.unwrap() {
                Ok(_) => assert!(number < 199, "the disk is never full"),
                Err(status) => return assert_eq!(status, Status::Full),
            }
        }
    }

    #[tokio::test]
    async fn signing_in_goes_on_with_a_full_disk() {
        let (db, _) = Db::start(crate::core::store::test_store()).unwrap();
        let with_cost = |cost| SignIn::new(db.clone(), Arc::new(Limits::default()), Arc::default(), false, cost);
        let (before, now) = (with_cost(4), with_cost(5));
        before.create(IP, "fsw", "Tess", b"PASSWORD", Letters::AnyCase, false).await.unwrap().ok().unwrap();
        db.call(|store| crate::core::store::fill(store)).await.unwrap();
        // It would get a verifier of the new cost here.
        let account = now.check(IP, "fsw", "Tess", b"PASSWORD", false).await.unwrap().ok().unwrap();
        assert_eq!(account.verifier.scheme, "scrypt$4$8$2");
        assert!(now.new_key(&account, "PC", "linux").await.unwrap().is_none());
        assert!(now.check(IP, "fsw", "Tess", b"PASSWORD", false).await.unwrap().is_ok());
    }

    #[tokio::test]
    async fn old_verifiers_are_replaced() {
        let sign_in = sign_in(Limits::default(), false);
        let id = sign_in.create(IP, "fsw", "OLD", b"OLDPASS1", Letters::AnyCase, true).await.unwrap().ok().unwrap();
        let digest = random::hex(&<md5::Md5 as md5::Digest>::digest(b"OLDPASS1"));
        assert_eq!(sign_in.check_digest(IP, "fsw", "OLD", &digest).await.unwrap().ok().unwrap().id, id);
        let account = sign_in.check(IP, "fsw", "OLD", b"OLDPASS1", false).await.unwrap().ok().unwrap();
        assert_eq!(account.verifier.scheme, "scrypt$4$8$2");
        assert!(sign_in.check(IP, "fsw", "OLD", b"OLDPASS1", false).await.unwrap().is_ok());
        assert_eq!(sign_in.check_digest(IP, "fsw", "OLD", &digest).await.unwrap().err(), Some(Status::Denied));
    }

    #[tokio::test]
    async fn tickets_work_once_and_for_their_title() {
        let sign_in = sign_in(Limits::default(), false);
        let titles = Titles::read(&Ini::parse("[games]\na=1\nb=2\n").unwrap()).unwrap();
        let (a, b) = (titles.get(b"a").unwrap(), titles.get(b"b").unwrap());
        sign_in.create(IP, "a", "KILO", b"x", Letters::AnyCase, false).await.unwrap().ok().unwrap();
        let account = sign_in.prove(IP, "a", Proof::Password("KILO", b"x"), false).await.unwrap().ok().unwrap();
        let ticket = sign_in.ticket(a, &account, Version::default());
        let pass = sign_in.redeem(&ticket, a).unwrap();
        assert_eq!((pass.account, pass.nick.as_str(), pass.device), (account.account.id, "KILO", None));
        assert_eq!(sign_in.redeem(&ticket, a), None);
        assert_eq!(sign_in.redeem(&sign_in.ticket(a, &account, Version::default()), b), None);
        let ticket = sign_in.ticket(a, &account, Version::default());
        sign_in.drop_tickets(account.account.id);
        assert_eq!(sign_in.redeem(&ticket, a), None);
    }

    #[tokio::test]
    async fn a_device_key_stands_for_the_password() {
        let sign_in = sign_in(Limits { login_failures: 2, devices: 1, ..Limits::default() }, true);
        let titles = Titles::read(&Ini::parse("[games]\na=1\n").unwrap()).unwrap();
        let title = titles.get(b"a").unwrap();
        sign_in.create(IP, "a", "Kilo", b"x", Letters::AnyCase, false).await.unwrap().ok().unwrap();
        let account = sign_in.check(IP, "a", "Kilo", b"x", false).await.unwrap().ok().unwrap();
        let (first, _) = sign_in.new_key(&account, "PC", "linux").await.unwrap().unwrap();
        let (key, id) = sign_in.new_key(&account, "PC", "linux").await.unwrap().unwrap();
        let prove = async |key: &[u8; 32], realm: &str| {
            sign_in.prove(IP, realm, Proof::Key(key), true).await.unwrap().map(|signed_in| signed_in.device)
        };
        assert_eq!(prove(&key, "a").await, Ok(Some(id)));
        assert_eq!(prove(&first, "a").await, Err(Status::Denied), "only one key is allowed");
        let signed_in = sign_in.prove(IP, "a", Proof::Key(&key), false).await.unwrap().ok().unwrap();
        let ticket = sign_in.ticket(title, &signed_in, Version::default());
        sign_in.drop_device(&id);
        assert_eq!(sign_in.redeem(&ticket, title), None);
        assert_eq!(prove(&key, "b").await, Err(Status::Denied), "another title's accounts");
        assert_eq!(prove(&key, "a").await, Err(Status::Limited));
    }
}
