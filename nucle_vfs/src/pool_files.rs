//! # The files a pool is kept in
//!
//! A command that writes a file where it is told to asks here first: a file
//! written over `state.json` takes every stored file with it, and one written
//! over `state.json.previous` is what the pool would fall back to.

use crate::syscall::{LOCK_FILE_NAME, STATE_FILE_NAME};
use std::path::{Path, PathBuf};

/// Files a pool keeps itself in. The first three also come with a suffix, for
/// the copy, the damaged one and unfinished saves.
const OWN: [&str; 6] = [STATE_FILE_NAME, "key.json", crate::primers_given::FILE_NAME, "config.json", "audit.log", LOCK_FILE_NAME];
const WITH_COPIES: usize = 3;

/// Whether `path` is one of the files a pool is kept in, or would become one:
/// it has such a file's name and is in a pool's directory.
pub fn is_pool_file(path: &Path) -> bool {
    let Some((dir, name)) = resolve(path) else { return false };
    // Windows takes `State.JSON` and `state.json.` for the same file.
    let name = name.to_ascii_lowercase();
    let name = if cfg!(windows) { name.trim_end_matches(['.', ' ']) } else { &name };
    let own = OWN.iter().enumerate().any(|(i, own)| name == *own || (i < WITH_COPIES && name.strip_prefix(own).is_some_and(|rest| rest.starts_with('.'))));
    let has = |name: &str| dir.join(name).exists();
    let is_pool = (has(STATE_FILE_NAME) || has("state.json.previous")) && (has("audit.log") || has(LOCK_FILE_NAME));
    own && is_pool
}

/// The directory a file is or would be in, and its name there, with symbolic
/// links followed.
fn resolve(path: &Path) -> Option<(PathBuf, String)> {
    let full = path.canonicalize().or_else(|_| {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        parent.canonicalize().map(|parent| parent.join(path.file_name().unwrap_or_default()))
    });
    let full = full.ok()?;
    Some((full.parent()?.to_path_buf(), full.file_name()?.to_str()?.to_string()))
}
