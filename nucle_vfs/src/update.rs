//! # Changing a pool that others change too
//!
//! [`update`] opens the pool, changes it and saves it, all under the pool's
//! lock, so processes that change one pool take turns and every one of them
//! starts from what the one before it saved. It waits for the lock for a
//! limited time, and if it cannot have it nothing has been done.
//!
//! Waiting has a price: when the turn comes, the pool may not be the one the
//! command was given for. A change to a file that another process has changed
//! in the meantime is refused, whatever the change is. A `delete` would
//! otherwise remove a version nobody has seen, and a store would put one on
//! top of it. Changes to other files are no obstacle.
//!
//! For the same reason whatever a command goes by is looked at when it has the
//! pool, and not only before. A pool can be decrypted or encrypted while a
//! command waits (see [`PoolAt::only_encrypted`]).

use crate::crypto::{is_encrypted, key_is_gone};
use crate::syscall::{ids_on_disk, NucleOS, LOCK_FILE_NAME};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Which pool to change, and how patiently.
#[derive(Debug, Clone, Copy)]
pub struct PoolAt<'a> {
    pub dir: &'a Path,
    /// For an encrypted pool; not used for one that is not.
    pub passphrase: Option<&'a str>,
    /// Refuse a pool that is not encrypted, or not any more when its turn
    /// comes: what is stored would go to the disk in plain text.
    pub only_encrypted: bool,
    /// Files to generate primers for (see [`NucleOS::open`]).
    pub max_files: usize,
    /// How long to wait for other processes that are changing the pool.
    pub wait: Duration,
}

/// A change that is saved.
#[derive(Debug)]
pub struct Updated<T> {
    pub value: T,
    /// See [`NucleOS::recovery_notice`].
    pub recovery_notice: Option<String>,
    /// See [`NucleOS::not_logged`].
    pub not_logged: Option<String>,
    /// See [`NucleOS::may_hold_deleted`].
    pub may_hold_deleted: Vec<std::path::PathBuf>,
    /// Whether the pool was encrypted before the change.
    pub encrypted: bool,
}

/// Why nothing was changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateError {
    /// The pool could not be opened.
    Open(String),
    /// It is not encrypted, and [`PoolAt::only_encrypted`] was asked for.
    NotEncrypted,
    /// The change itself failed.
    Refused(String),
    /// Another process had the pool all the time this one waited.
    Busy(Duration),
    /// The file was changed by another process while this one waited.
    Changed(String),
    /// The changed pool could not be saved.
    NotSaved(String),
}

/// Applies `change` to the pool and saves it. If this returns an error, the
/// pool is what it was, and the audit log says that the change was not saved.
pub fn update<T>(at: PoolAt, change: impl FnOnce(&mut NucleOS) -> Result<T, String>) -> Result<Updated<T>, UpdateError> {
    update_if(at, |os| change(os).map(|value| (value, true)))
}

/// The same for a change that may turn out to be none, which it says itself:
/// then nothing is saved, and the pool's files stay what they are.
pub fn update_if<T>(at: PoolAt, change: impl FnOnce(&mut NucleOS) -> Result<(T, bool), String>) -> Result<Updated<T>, UpdateError> {
    at.check()?;
    std::fs::create_dir_all(at.dir).map_err(|e| UpdateError::Open(format!("failed to create pool directory '{}': {e}", at.dir.display())))?;
    let lock = at.dir.join(LOCK_FILE_NAME);
    let mut change = Some(change);
    let mut turn = |wait, seen: Option<&BTreeMap<_, _>>| {
        nucle_durable::locked_within(&lock, wait, || apply(at, seen, change.take().expect("a change is made once"))).map_err(UpdateError::Open)
    };
    if let Some(done) = turn(Duration::ZERO, None)? {
        return done;
    }
    // The pool this command was given for. If it cannot be read there is
    // nothing the user can be taken to have seen.
    let seen = ids_on_disk(at.dir, at.passphrase).unwrap_or_default();
    turn(at.wait, Some(&seen))?.unwrap_or(Err(UpdateError::Busy(at.wait)))
}

impl PoolAt<'_> {
    /// A key that is gone is for opening the pool to complain about.
    fn check(&self) -> Result<(), UpdateError> {
        let fits = !self.only_encrypted || is_encrypted(self.dir) || key_is_gone(self.dir).is_some();
        fits.then_some(()).ok_or(UpdateError::NotEncrypted)
    }
}

fn apply<T>(at: PoolAt, seen: Option<&BTreeMap<String, Vec<String>>>, change: impl FnOnce(&mut NucleOS) -> Result<(T, bool), String>) -> Result<Updated<T>, UpdateError> {
    at.check()?;
    let mut os = NucleOS::open_as(at.dir, at.max_files, at.passphrase, true).map_err(UpdateError::Open)?;
    let recovery_notice = os.recovery_notice().map(str::to_string);
    let (before, encrypted) = (os.catalog.ids(), os.is_encrypted());
    let (value, changed) = change(&mut os).map_err(|e| {
        os.give_up(&format!("the command failed: {e}"));
        UpdateError::Refused(e)
    })?;
    if !changed {
        return Ok(Updated { value, recovery_notice, not_logged: None, may_hold_deleted: Vec::new(), encrypted });
    }
    if let Some(seen) = seen {
        let after = os.catalog.ids();
        let touched = before.keys().chain(after.keys()).filter(|name| before.get(*name) != after.get(*name));
        if let Some(name) = touched.into_iter().find(|name| seen.get(*name) != before.get(*name)) {
            os.give_up(&format!("another process changed '{name}' first"));
            return Err(UpdateError::Changed(name.clone()));
        }
    }
    os.persist(at.dir).map_err(UpdateError::NotSaved)?;
    Ok(Updated { value, recovery_notice, not_logged: os.not_logged().map(str::to_string), may_hold_deleted: os.may_hold_deleted().to_vec(), encrypted })
}
