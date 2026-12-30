// SPDX-License-Identifier: MIT
//! The SQLite file and the one thread that uses it.
//!
//! [`Store`] is the open database with every query as a method. While the server runs, the [`Db`] thread owns it:
//! services send it closures and wait for the answer. So writes need no locks, changes that belong together stay
//! together, and a slow disk never holds up the network threads.

mod accounts;
pub mod achievements;
mod admin;
pub mod avatars;
mod boards;
mod cloud;
mod devices;
mod friends;
mod names;
mod order;
mod own;
mod played;
pub mod schema;
mod scores;

pub use accounts::{Account, WebSession};
pub use achievements::Audience;
pub use admin::{AdminEntry, DEFAULT_NEWS};
pub use boards::{Contradiction, Digest, Kept, Line, Mark, Missing, NewResult, Size, View};
pub use cloud::{CloudInfo, Replaces, pack, unpack};
pub use devices::{Device, DeviceId, device_id};
pub use friends::{Invite, MAX_FRIENDS, Relation, RequestResult};
pub use names::Renamed;
pub use own::is_deleted;
pub use played::Record;
pub use scores::{Handed, NewScore, Score};

use crate::core::metrics::Counter;
use crate::{Error, Result};
use rusqlite::Connection;
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use tokio::sync::oneshot;

/// What the journal keeps of its size after a large change, in bytes.
const JOURNAL: u32 = 1 << 20;

pub struct Store {
    db: Connection,
    /// The leaderboards' players in their order.
    orders: RefCell<order::Orders>,
}

impl Store {
    /// Opens the database, creating or upgrading its tables.
    pub fn open(path: &Path) -> Result<Self> {
        let mut store = Self::connect(path)?;
        schema::migrate(&mut store.db)?;
        Ok(store)
    }

    /// Opens the database as it is.
    pub fn connect(path: &Path) -> Result<Self> {
        let db = Connection::open(path)
            .map_err(|error| Error::Config(format!("Cannot open the database {}: {error}", path.display())))?;
        db.busy_timeout(Duration::from_secs(5))?;
        db.pragma_update(None, "foreign_keys", true)?;
        // A change is on the disk before anyone hears of it, also through a power cut. The journal stays, and its
        // cleared and synced header ends a change: making and deleting the file each time takes the disk about four
        // times as long. EXTRA is for a connection that cannot keep it: that one syncs the folder after deleting it.
        db.pragma_update(None, "synchronous", "EXTRA")?;
        db.pragma_update_and_check(None, "journal_mode", "PERSIST", |_| Ok(()))?;
        db.pragma_update_and_check(None, "journal_size_limit", JOURNAL, |_| Ok(()))?;
        Ok(Self { db, orders: RefCell::default() })
    }

    /// Opens the database without the right to change it. When the server was cut off in the middle of a change, that
    /// change is taken back first, as at the next start: nobody can read the file before.
    pub fn connect_read_only(path: &Path) -> Result<Self> {
        let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let db = Connection::open_with_flags(path, flags)?;
        db.busy_timeout(Duration::from_secs(5))?;
        if let Err(Error::Database(error)) = schema::version(&db)
            && error.sqlite_error_code() == Some(rusqlite::ErrorCode::ReadOnly)
        {
            schema::version(&Self::connect(path)?.db)?;
        }
        Ok(Self { db, orders: RefCell::default() })
    }

    /// Removes what only this server uses ([`schema::downgrade`]).
    pub fn downgrade(path: &Path, force: bool) -> Result<()> {
        schema::downgrade(&mut Self::connect(path)?.db, force)
    }

    pub fn connection(&self) -> &Connection {
        &self.db
    }
}

type Job = Box<dyn FnOnce(&mut Store) + Send>;

/// The way to the database thread.
#[derive(Clone)]
pub struct Db {
    jobs: mpsc::Sender<Job>,
    times: Arc<Times>,
}

/// What the database thread did since the start: jobs, the microseconds they waited for it and those they took. A slow
/// disk shows here first.
#[derive(Default)]
pub struct Times {
    pub jobs: Counter,
    pub waited: Counter,
    pub worked: Counter,
}

impl Db {
    /// Starts the thread. It ends when every [`Db`] is gone.
    pub fn start(mut store: Store) -> Result<(Self, JoinHandle<()>)> {
        let (jobs, queue) = mpsc::channel::<Job>();
        let thread = std::thread::Builder::new().name("database".into()).spawn(move || {
            for job in queue {
                if catch_unwind(AssertUnwindSafe(|| job(&mut store))).is_err() {
                    log::error!("a database job failed");
                }
            }
        })?;
        Ok((Self { jobs, times: Arc::default() }, thread))
    }

    pub fn times(&self) -> &Times {
        &self.times
    }

    /// Runs `job` on the database thread and waits for its result. A database error is logged here.
    pub async fn call<R: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Store) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let (answer, result) = oneshot::channel();
        let (times, asked) = (Arc::clone(&self.times), Instant::now());
        self.jobs
            .send(Box::new(move |store| {
                let begin = Instant::now();
                let done = job(store);
                times.jobs.one();
                times.waited.add(begin.duration_since(asked).as_micros() as u64);
                times.worked.add(begin.elapsed().as_micros() as u64);
                let _ = answer.send(done);
            }))
            .map_err(|_| Error::Stopped)?;
        let result = result.await.map_err(|_| Error::Stopped)?;
        if let Err(error) = &result {
            log::error!("{error}");
        }
        result
    }
}

#[cfg(test)]
pub(crate) fn test_store() -> Store {
    Store::open(Path::new(":memory:")).unwrap()
}

/// A store that cannot grow, as on a full disk.
#[cfg(test)]
pub(crate) fn full_store() -> Store {
    let store = test_store();
    store.db.pragma_update_and_check(None, "max_page_count", 1, |_| Ok(())).unwrap(); // no larger than it is
    store
}

/// From here on nothing can be written, as on a disk without room.
#[cfg(test)]
pub(crate) fn fill(store: &Store) -> Result<()> {
    Ok(store.db.pragma_update(None, "query_only", 1)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_journal_stays_and_is_cleared() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("accounts.sqlite3");
        let mut store = Store::open(&path).unwrap();
        let verifier = crate::core::password::Verifier::new(b"x", crate::core::password::scheme(1)).unwrap();
        let create = |store: &mut Store, nick| store.create("fsw", nick, &verifier, Default::default()).unwrap();
        create(&mut store, "One").unwrap();
        let journal = std::fs::read(folder.path().join("accounts.sqlite3-journal")).unwrap();
        assert!(journal.len() <= JOURNAL as usize && journal[..28] == [0; 28], "there is nothing to take back");
        // The first server and the commands open the file in their own way, also beside this one.
        assert_eq!(Store::connect_read_only(&path).unwrap().count().unwrap(), 1);
        let first = Connection::open(&path).unwrap();
        first.execute("UPDATE accounts SET created=1", []).unwrap();
        create(&mut store, "Two").unwrap();
        assert_eq!(store.count().unwrap(), 2);
    }

    #[tokio::test]
    async fn the_thread_survives_a_failing_job() {
        let (db, thread) = Db::start(test_store()).unwrap();
        assert!(matches!(db.call(|_| -> Result<()> { panic!("on purpose") }).await, Err(Error::Stopped)));
        assert_eq!(db.call(|store| store.count()).await.unwrap(), 0);
        let slow = |_: &mut Store| {
            std::thread::sleep(Duration::from_millis(5));
            Ok(())
        };
        db.call(slow).await.unwrap();
        assert_eq!(db.times().jobs.get(), 2, "the one that failed has no time");
        assert!(db.times().worked.get() >= 5000);
        drop(db);
        thread.join().unwrap();
    }
}
