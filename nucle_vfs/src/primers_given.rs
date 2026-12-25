//! # Primer pairs that have been given out
//!
//! A pair must never be given to a second file. The strands of the first may
//! still be in the tube, whatever became of the pool's state, and would be
//! amplified together with the second's. The state counts the pairs, but the
//! state is what gets lost or goes back to an older copy. So `primers.json`
//! holds the count as well. It is written before the state that uses new
//! pairs, and never goes down.
//!
//! Releases up to v0.1.98 do not write it, and it can be lost as well, or a
//! state put back by hand can be older than it. The audit log has an entry
//! for every file ever stored, and each took one pair
//! ([`crate::audit::pairs_taken`]), so no count goes below that.

use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) const FILE_NAME: &str = "primers.json";

#[derive(Serialize, Deserialize)]
struct Given {
    given_out: usize,
}

/// Pairs given out in this directory, as far as the file knows: none if there
/// is no file, and an error if there is one that cannot be read.
fn read(pool_dir: &Path) -> Result<usize, String> {
    let path = pool_dir.join(FILE_NAME);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => return Err(format!("'{}' cannot be read: {e}", path.display())),
    };
    let damaged = |why: String| format!("'{}' is damaged: {why}", path.display());
    let saved = nucle_durable::as_saved(&bytes, |text| written(&serde_json::from_slice(text).ok()?).ok()).map_err(damaged)?;
    serde_json::from_slice::<Given>(&saved).map(|given| given.given_out).map_err(|e| damaged(e.to_string()))
}

fn written(given: &Given) -> Result<Vec<u8>, String> {
    serde_json::to_string_pretty(given).map(|json| nucle_durable::seal(&json)).map_err(|e| format!("failed to serialize the primer count: {e}"))
}

/// What is wrong with the file, if anything is.
pub(crate) fn problem(pool_dir: &Path) -> Option<String> {
    read(pool_dir).err()
}

/// Pairs given out in this directory, by the file and by the audit log.
pub(crate) fn count(pool_dir: &Path, events: &[crate::audit::AuditEvent]) -> usize {
    read(pool_dir).unwrap_or(0).max(crate::audit::pairs_taken(events))
}

/// Records that `given_out` pairs are about to be in use.
pub(crate) fn raise(pool_dir: &Path, given_out: usize) -> Result<(), String> {
    if read(pool_dir).is_ok_and(|known| known >= given_out) {
        return Ok(());
    }
    let path = pool_dir.join(FILE_NAME);
    nucle_durable::write_atomic(&path, &written(&Given { given_out })?).map_err(|e| format!("failed to write '{}': {e}", path.display()))
}
