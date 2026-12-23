//! # Primer pairs that have been given out
//!
//! A pair must never be given to a second file. The strands of the first may
//! still be in the tube, whatever became of the pool's state, and would be
//! amplified together with the second's. The state counts the pairs, but the
//! state is what gets lost or goes back to an older copy. So `primers.json`
//! holds the count as well. It is written before the state that uses new
//! pairs, and never goes down.
//!
//! Releases up to v0.1.98 do not write it. After a loss the audit log helps
//! out: it has an entry for every file they stored, and each took one pair
//! ([`crate::audit::pairs_taken_after`]).

use serde::{Deserialize, Serialize};
use std::path::Path;

pub(crate) const FILE_NAME: &str = "primers.json";

#[derive(Serialize, Deserialize)]
struct Given {
    given_out: usize,
}

/// Pairs given out in this directory, as far as the file knows.
pub(crate) fn count(pool_dir: &Path) -> usize {
    let whole = std::fs::read(pool_dir.join(FILE_NAME)).ok().filter(|bytes| nucle_durable::check_seal(bytes).is_ok());
    whole.and_then(|bytes| serde_json::from_slice::<Given>(&bytes).ok()).map_or(0, |given| given.given_out)
}

/// Records that `given_out` pairs are about to be in use.
pub(crate) fn raise(pool_dir: &Path, given_out: usize) -> Result<(), String> {
    if count(pool_dir) >= given_out {
        return Ok(());
    }
    let path = pool_dir.join(FILE_NAME);
    let json = serde_json::to_string_pretty(&Given { given_out }).map_err(|e| format!("failed to serialize the primer count: {e}"))?;
    nucle_durable::write_atomic(&path, &nucle_durable::seal(&json)).map_err(|e| format!("failed to write '{}': {e}", path.display()))
}
