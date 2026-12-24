//! Which folder a tenant's pool is in: `tenants/<name>` under the pool
//! directory.
//!
//! The name is the only thing that keeps tenants apart, and a disk can take two
//! names for one: `ALICE`, `alice.` and `alice` on Windows, and on macOS an
//! accented letter written as one character or as two. So a name that is another
//! spelling of a tenant that is there is refused, on every system: what is two
//! tenants on Linux is one after the pool has been copied to Windows. A tenant
//! keeps the spelling its folder has.

use crate::output_dir::on_windows;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

/// The folder this command goes by, for [`confirm`].
static FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Looks again whether the folder that [`folder`] gave is the tenant's own, now
/// that the command has opened the pool in it. Another one may have made it in
/// between, for a tenant that was new as well.
pub fn confirm() -> Result<(), String> {
    FOLDER.get().map_or(Ok(()), |folder| confirm_at(folder))
}

fn confirm_at(folder: &Path) -> Result<(), String> {
    let (Some(tenants), Some(name)) = (folder.parent(), folder.file_name().and_then(|name| name.to_str())) else { return Ok(()) };
    let there = names_in(tenants)?;
    if there.iter().any(|other| other == name) || !folder.exists() {
        return Ok(());
    }
    Err(another_spelling(name, there.iter().filter(|other| fold(other) == fold(name))))
}

/// The folder of tenant `name`, which need not be there yet.
pub fn folder(pool_dir: &Path, name: &str) -> Result<PathBuf, String> {
    if name.is_empty() {
        return Err("tenant name cannot be empty".to_string());
    }
    if name == "." || name == ".." {
        return Err(format!("'{name}' is not a valid tenant name"));
    }
    if name.contains(['/', '\\']) {
        return Err("tenant name cannot contain a path separator".to_string());
    }
    let tenants = pool_dir.join("tenants");
    let folder = tenants.join(name);
    let _ = FOLDER.set(folder.clone());
    let there = names_in(&tenants)?;
    if there.iter().any(|other| other == name) {
        return Ok(folder);
    }
    let mut same: Vec<String> = there.into_iter().filter(|other| fold(other) == fold(name)).collect();
    // Windows also has short names, such as `LONGNA~1`, which no list shows.
    if let (true, Ok(real)) = (same.is_empty() && folder.exists(), folder.canonicalize()) {
        same.extend(real.file_name().map(|real| real.to_string_lossy().into_owned()));
    }
    if !same.is_empty() {
        return Err(another_spelling(name, same.iter()));
    }
    if on_windows(name).as_deref() != Some(name) {
        return Err(format!("no folder can be called '{}' on every system, and a pool can be moved to another. Choose a name without a dot or a space at the end and without control characters or any of < > : \" | ? *, that is not a device's such as NUL", name.escape_debug()));
    }
    Ok(folder)
}

fn another_spelling<'a>(name: &str, same: impl Iterator<Item = &'a String>) -> String {
    let listed: Vec<String> = same.map(|other| shown(other, name)).collect();
    format!(
        "'{name}' is another spelling of tenant {}, and on some systems both are one folder: case, a dot or a space at the end and the way an \
         accent is written make no difference there. Give the tenant's name as it is",
        listed.join(" and ")
    )
}

/// The tenants under a pool directory, sorted.
pub fn names(pool_dir: &Path) -> Result<Vec<String>, String> {
    let tenants = pool_dir.join("tenants");
    let mut names = names_in(&tenants)?;
    names.retain(|name| tenants.join(name).is_dir());
    names.sort();
    Ok(names)
}

fn names_in(tenants: &Path) -> Result<Vec<String>, String> {
    let failed = |e: std::io::Error| format!("could not read which tenants there are in '{}': {e}", tenants.display());
    match std::fs::read_dir(tenants) {
        Ok(entries) => entries.map(|entry| Ok(entry.map_err(failed)?.file_name().to_string_lossy().into_owned())).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(failed(e)),
    }
}

/// What a name has in common with all that some disk takes for the same. Upper
/// case first: it makes one of letters that have two lower cases, and `SS` of
/// `ß`.
fn fold(name: &str) -> String {
    let letters: String = name.nfd().flat_map(char::to_uppercase).flat_map(char::to_lowercase).nfd().collect();
    letters.trim_end_matches(['.', ' ']).to_string()
}

/// `name` in quotes, spelled out if it looks like `asked` and is not.
fn shown(name: &str, asked: &str) -> String {
    let same_look = name.nfc().eq(asked.nfc());
    if same_look { format!("'{name}' (written {})", name.escape_unicode()) } else { format!("'{name}'") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_some_disk_takes_for_one_is_folded_to_one() {
        for (a, b) in [("Alice", "aLICE"), ("alice", "alice. ."), ("Zo\u{eb}", "ZOE\u{308}"), ("stra\u{df}e", "STRASSE"), ("\u{3c3}", "\u{3c2}"), ("\u{b5}", "\u{3bc}"), ("\u{212b}", "\u{e5}")] {
            assert_eq!(fold(a), fold(b), "{a} {b}");
        }
        for (a, b) in [("alice", "alicf"), ("a.b", "ab"), (".a", "a"), ("e", "\u{e9}"), ("a b", "ab")] {
            assert_ne!(fold(a), fold(b), "{a} {b}");
        }
    }

    /// Between the first look and the pool being open, the folder was made for
    /// another new tenant. Where that is the same folder, it is not this one's.
    #[test]
    fn a_folder_made_meanwhile_for_another_spelling_is_noticed() {
        let dir = std::env::temp_dir().join(format!("nucle_tenant_meanwhile_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ours = folder(&dir, "alice").unwrap();
        assert_eq!(confirm_at(&ours), Ok(()), "it is not there yet");
        std::fs::create_dir_all(dir.join("tenants").join("Alice")).unwrap();
        let one_folder = ours.exists();
        assert_eq!(confirm_at(&ours).is_err(), one_folder);
        assert!(confirm_at(&ours).err().is_none_or(|why| why.contains("tenant 'Alice'")));
        assert_eq!(confirm_at(&dir.join("tenants").join("Alice")), Ok(()));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A short name is not in the list of the folder and opens it all the same.
    /// Not every disk makes them.
    #[cfg(windows)]
    #[test]
    fn a_short_name_is_another_spelling_too() {
        let dir = std::env::temp_dir().join(format!("nucle_tenant_short_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("tenants").join("longtenantname")).unwrap();
        let refused = folder(&dir, "LONGTE~1");
        assert_eq!(refused.is_err(), dir.join("tenants").join("LONGTE~1").exists(), "{refused:?}");
        assert!(refused.err().is_none_or(|why| why.contains("'longtenantname'")));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
