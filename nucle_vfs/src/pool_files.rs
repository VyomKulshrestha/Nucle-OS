//! # The files a pool is kept in
//!
//! A command that writes a file where it is told to asks here first: a file
//! written over `state.json` takes every stored file with it, and one written
//! over `state.json.previous` is what the pool would fall back to.

use crate::syscall::{LOCK_FILE_NAME, STATE_FILE_NAME};
use crate::pool_name::usual;
use std::path::{Component, Path, PathBuf};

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

/// Whether there is a pool in a directory: its state or the key to it, or a log
/// of changes that says that there was one. What a command left that only looked
/// does not count.
pub fn is_there(pool_dir: &Path) -> bool {
    let [state, key] = [pool_dir.join(STATE_FILE_NAME), pool_dir.join("key.json")];
    let files = [nucle_durable::previous_path(&state), nucle_durable::previous_path(&key), state, key];
    files.iter().any(|file| file.exists()) || crate::audit::read_events(pool_dir).is_ok_and(|events| events.iter().any(|event| event.is_change()))
}

/// What a file on the disk is called when it is stored. A pool that has a file
/// of this name keeps the next version under it, and otherwise the usual
/// spelling is the name: [`crate::pool_name::find_or_new`] says which.
///
/// A relative path (e.g. "docs/readme.txt") is its own name, giving the pool's
/// flat namespace a directory-like structure: "docs/readme.txt" and
/// "downloads/readme.txt" don't collide, and `nucle list docs/` finds the
/// first alone. Of a path from the root or a drive, and of one that leaves the
/// folder with `..`, it is the last part: where the local file system keeps a
/// file is not something a caller wants in the pool, and a name that leads out of
/// a folder is none that a file can be written back under.
pub fn stored_name(path: &str) -> &str {
    let at = Path::new(path);
    let leaves = usual(path).split('/').next() == Some("..");
    let from_elsewhere = leaves || at.has_root() || matches!(at.components().next(), Some(Component::Prefix(_)));
    at.file_name().and_then(|name| name.to_str()).filter(|_| from_elsewhere).unwrap_or(path)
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

#[cfg(test)]
mod tests {
    use super::stored_name;

    #[test]
    fn a_path_from_elsewhere_is_called_by_its_last_part() {
        assert_eq!(stored_name("/srv/a.txt"), "a.txt");
        for path in ["../a.txt", "../../b/a.txt", "x/../../a.txt"] {
            assert_eq!(stored_name(path), "a.txt", "{path}");
        }
        assert_eq!(stored_name("x/../a.txt"), "x/../a.txt");
        assert_eq!(stored_name("./docs/a.txt"), "./docs/a.txt");
        if cfg!(windows) {
            for path in ["C:\\data\\a.txt", "C:a.txt", "\\data\\a.txt", "\\\\server\\share\\a.txt"] {
                assert_eq!(stored_name(path), "a.txt", "{path}");
            }
        }
    }
}
