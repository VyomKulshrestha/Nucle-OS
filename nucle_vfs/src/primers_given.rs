//! # Primer pairs that have been given out
//!
//! A pair must never be given to a second file. The strands of the first may
//! still be in the tube, whatever became of the pool's state, and would be
//! amplified together with the second's. The state counts the pairs, but the
//! state is what gets lost or goes back to an older copy. So `primers.json`
//! holds the count as well. It is written before the state that uses new
//! pairs, and never goes down.
//!
//! A pair whose bases do not suit a small file is passed over, and is there for
//! another file later. Which those are is only in `primers.json`. A pair is taken out
//! of it before the state is saved that uses it, so one that is in it has never been
//! given out.
//!
//! Releases up to v0.1.98 do not write it, and it can be lost as well, or a
//! state put back by hand can be older than it. The audit log has an entry
//! for every file ever stored, with the pair it took, or none if it is of a release
//! up to v0.1.98, where each took the next one ([`crate::audit::pairs_taken`]). So no
//! count goes below that.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

pub(crate) const FILE_NAME: &str = "primers.json";

#[derive(Default, Serialize, Deserialize)]
struct Given {
    given_out: usize,
    /// Pairs among them that no file has been given, and the size of the largest file
    /// that they did not suit.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    passed_over: BTreeMap<usize, usize>,
}

/// Pairs given out in this directory, as far as the file knows: none if there
/// is no file, and an error if there is one that cannot be read.
fn read(pool_dir: &Path) -> Result<Given, String> {
    let path = pool_dir.join(FILE_NAME);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Given::default()),
        Err(e) => return Err(format!("'{}' cannot be read: {e}", path.display())),
    };
    let damaged = |why: String| format!("'{}' is damaged: {why}", path.display());
    let saved = nucle_durable::as_saved(&bytes, |text| written(&serde_json::from_slice(text).ok()?).ok()).map_err(damaged)?;
    serde_json::from_slice(&saved).map_err(|e| damaged(e.to_string()))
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
    read(pool_dir).unwrap_or_default().given_out.max(crate::audit::pairs_taken(events))
}

/// The pairs that were passed over in this directory, if the file is as new as the
/// `given_out` pairs of the pool. An older one can have a pair in it that a file was
/// given since, and then all of them count as given.
pub(crate) fn passed_over(pool_dir: &Path, given_out: usize) -> BTreeMap<usize, usize> {
    read(pool_dir).ok().filter(|known| known.given_out == given_out).map(|known| known.passed_over).unwrap_or_default()
}

/// Records that `given_out` pairs are about to be in use, but for those that were
/// passed over.
pub(crate) fn raise(pool_dir: &Path, given_out: usize, passed_over: &BTreeMap<usize, usize>) -> Result<(), String> {
    let known = read(pool_dir);
    if known.as_ref().is_ok_and(|known| known.given_out >= given_out && known.passed_over == *passed_over) {
        return Ok(());
    }
    let path = pool_dir.join(FILE_NAME);
    let given = Given { given_out: known.unwrap_or_default().given_out.max(given_out), passed_over: passed_over.clone() };
    nucle_durable::write_atomic(&path, &written(&given)?).map_err(|e| format!("failed to write '{}': {e}", path.display()))
}
