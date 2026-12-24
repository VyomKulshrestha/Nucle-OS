//! # Which stored file a name means
//!
//! A pool keeps files under plain texts, and one path can be written in several
//! ways: `sub/a.txt`, `./sub/a.txt`, and on Windows `sub\a.txt`. All of them are
//! the first, so that storing a file twice gives two versions of it and not two
//! files. [`stored_name`](crate::pool_files::stored_name) is what a file on the
//! disk is called, and whatever names a file, a command or a sentence, goes
//! through [`find_or_new`]. Its rule is one for all: the exact name if the pool
//! has it, else the usual spelling, else any other that the pool has.
//!
//! Older releases kept the path as it was typed. What a pool has under such a
//! name is found by any spelling of the path, and stays under the name it has.
//!
//! The functions of [`NucleOS`](crate::syscall::NucleOS) take a name as it is.

use crate::catalog::Catalog;
use nucle_codec::bootstrap::MAX_NAME_BYTES;

/// A name in a pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    /// Other files that the pool has under spellings of the same path, which
    /// only one that an older release wrote can have.
    pub others: Vec<String>,
}

impl Found {
    /// What to say if there are others.
    pub fn note(&self) -> Option<String> {
        let others: Vec<String> = self.others.iter().map(|name| format!("'{name}'")).collect();
        (!others.is_empty()).then(|| {
            format!(
                "this is '{}'. The pool also has {}, a file of its own under another spelling of the same path; `nucle rename` gives one of them another name",
                self.name,
                others.join(" and ")
            )
        })
    }
}

/// Whether a file can have this name: the archive header lists every file of a
/// pool, and one that it has no room for would not come back from its strands.
pub fn check_length(name: &str) -> Result<(), String> {
    if name.len() <= MAX_NAME_BYTES {
        return Ok(());
    }
    Err(format!("the name '{name}' is {} bytes long, and the archive header, which names a pool's files in its strands, has room for {MAX_NAME_BYTES} bytes", name.len()))
}

/// The file the pool has that is called `given`, exactly or in another spelling.
pub fn find(catalog: &Catalog, given: &str) -> Option<Found> {
    let in_usual = usual(given);
    let same: Vec<&str> = catalog.list().into_iter().map(|file| file.filename.as_str()).filter(|name| usual(name) == in_usual).collect();
    let found = [given, &in_usual].into_iter().find(|name| same.contains(name)).or(same.first().copied())?;
    let others = same.iter().filter(|name| **name != found).map(ToString::to_string).collect();
    Some(Found { name: found.to_string(), others })
}

/// [`find`], or the usual spelling of `given` for a file that is new.
pub fn find_or_new(catalog: &Catalog, given: &str) -> Found {
    find(catalog, given).unwrap_or_else(|| Found { name: usual(given), others: Vec::new() })
}

/// The usual spelling of `new`, for a file that has the name `old`, unless
/// another file has it in some spelling.
pub fn for_rename(catalog: &Catalog, old: &str, new: &str) -> Result<String, String> {
    let new = usual(new);
    match catalog.list().into_iter().find(|file| file.filename != old && usual(&file.filename) == new) {
        Some(there) => Err(format!("file '{}' already exists", there.filename)),
        None => Ok(new),
    }
}

/// The names that start with `prefix`, whichever way they are written.
pub fn under(catalog: &Catalog, prefix: &str) -> Vec<String> {
    let start = usual_prefix(prefix);
    let names = catalog.list().into_iter().map(|file| file.filename.clone());
    names.filter(|name| name.starts_with(prefix) || usual(name).starts_with(&start)).collect()
}

fn is_separator(c: char) -> bool {
    c == '/' || (cfg!(windows) && c == '\\')
}

/// The usual spelling of a path: `/` between its parts, no `.` and no empty
/// part, and `..` only at the start.
pub fn usual(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split(is_separator) {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    let root = if path.starts_with(is_separator) { "/" } else { "" };
    if parts.is_empty() { path.to_string() } else { format!("{root}{}", parts.join("/")) }
}

/// The same for the start of a path, whose last part may go on.
fn usual_prefix(prefix: &str) -> String {
    match prefix.rfind(is_separator) {
        Some(at) if at > 0 => match usual(&prefix[..at]) {
            folder if folder == "." => prefix[at + 1..].to_string(),
            folder => format!("{folder}/{}", &prefix[at + 1..]),
        },
        _ => prefix.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_has_one_spelling() {
        for path in ["sub/a.txt", "./sub/a.txt", "sub//a.txt", "sub/./a.txt", "sub/x/../a.txt", "x/../sub/a.txt"] {
            assert_eq!(usual(path), "sub/a.txt", "{path}");
        }
        for (path, expected) in [("../a.txt", "../a.txt"), ("x/../../a.txt", "../a.txt"), ("../../a", "../../a"), ("/srv/a", "/srv/a"), ("...", "..."), (".", "."), ("", "")] {
            assert_eq!(usual(path), expected, "{path}");
        }
        assert_eq!(usual("sub\\a.txt"), if cfg!(windows) { "sub/a.txt" } else { "sub\\a.txt" });
        for (prefix, expected) in [("sub/", "sub/"), ("./sub/", "sub/"), ("./s", "s"), ("sub//a", "sub/a"), ("su", "su"), ("", ""), ("a/..", "a/..")] {
            assert_eq!(usual_prefix(prefix), expected, "{prefix}");
        }
    }

    /// Two files of a pool that an older release wrote, under two spellings.
    #[test]
    fn a_file_is_found_by_any_spelling_and_by_its_own_first() {
        let mut os = crate::syscall::NucleOS::new(4);
        os.dna_write("./docs/a.txt", b"old", 0).unwrap();
        for given in ["docs/a.txt", "./docs/a.txt", "docs//a.txt"] {
            assert_eq!(find(&os.catalog, given), Some(Found { name: "./docs/a.txt".into(), others: Vec::new() }), "{given}");
        }
        os.dna_write("docs/a.txt", b"new", 0).unwrap();
        for (given, name, other) in [("docs/a.txt", "docs/a.txt", "./docs/a.txt"), ("./docs/a.txt", "./docs/a.txt", "docs/a.txt"), ("docs//a.txt", "docs/a.txt", "./docs/a.txt")] {
            let found = find(&os.catalog, given).unwrap();
            assert_eq!((found.name.as_str(), &found.others[..]), (name, &[other.to_string()][..]), "{given}");
            assert!(found.note().unwrap().contains(other));
        }
        assert_eq!(find(&os.catalog, "a.txt"), None);
        assert_eq!(find_or_new(&os.catalog, "./b.txt"), Found { name: "b.txt".into(), others: Vec::new() });
        assert_eq!(for_rename(&os.catalog, "docs/a.txt", "./c.txt").unwrap(), "c.txt");
        assert!(for_rename(&os.catalog, "docs/a.txt", "docs/./a.txt").unwrap_err().contains("'./docs/a.txt' already exists"));
        assert_eq!(under(&os.catalog, "docs/"), ["./docs/a.txt", "docs/a.txt"]);
    }
}
