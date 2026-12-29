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
mod played;
pub mod schema;

pub use accounts::{Account, WebSession};
pub use achievements::Audience;
pub use admin::{AdminEntry, DEFAULT_NEWS};
pub use boards::{Contradiction, Digest, Kept, Line, Mark, Missing, NewResult, Size, View};
pub use cloud::{CloudInfo, pack, unpack};
pub use devices::{Device, DeviceId, device_id};
pub use friends::{Invite, MAX_FRIENDS, Relation, RequestResult};
pub use names::Renamed;
pub use played::Record;

use crate::{Error, Result};
use rusqlite::Connection;
use std::cell::RefCell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;
use tokio::sync::oneshot;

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
        // A change is on the disk before anyone hears of it, also through a power cut. EXTRA also syncs the folder
        // after the journal is deleted; with FULL a power cut right then would take back the last change.
        db.pragma_update(None, "synchronous", "EXTRA")?;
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
        Ok((Self { jobs }, thread))
    }

    /// Runs `job` on the database thread and waits for its result. A database error is logged here.
    pub async fn call<R: Send + 'static>(
        &self,
        job: impl FnOnce(&mut Store) -> Result<R> + Send + 'static,
    ) -> Result<R> {
        let (answer, result) = oneshot::channel();
        self.jobs
            .send(Box::new(move |store| {
                let _ = answer.send(job(store));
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

    #[tokio::test]
    async fn the_thread_survives_a_failing_job() {
        let (db, thread) = Db::start(test_store()).unwrap();
        assert!(matches!(db.call(|_| -> Result<()> { panic!("on purpose") }).await, Err(Error::Stopped)));
        assert_eq!(db.call(|store| store.count()).await.unwrap(), 0);
        drop(db);
        thread.join().unwrap();
    }
}
