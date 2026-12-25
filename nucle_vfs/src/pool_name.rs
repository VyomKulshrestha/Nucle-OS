//! # Which stored file a name means
//!
//! A pool keeps files under plain texts, and one path can be written in several
//! ways: `sub/a.txt`, `./sub/a.txt`, and on Windows `sub\a.txt`. All of them are
//! the first, so that storing a file twice gives two versions of it and not two
//! files. [`stored_name`] is what a file on the
//! disk is called, and whatever names a file, a command or a sentence, goes
//! through [`for_store`] or [`named`]. The rule is one for all: the exact name if
//! the pool has it, else the usual spelling, else any other that the pool has.
//!
//! Older releases kept the path as it was typed. What a pool has under such a
//! name is found by any spelling of the path, and stays under the name it has. Only
//! a command that changes or deletes a file does not guess which of two is meant
//! ([`to_change`]).
//!
//! The functions of [`NucleOS`] take a name as it is.

use crate::catalog::Catalog;
use crate::pool_files::stored_name;
use crate::syscall::NucleOS;
use nucle_codec::bootstrap::MAX_NAME_BYTES;

/// A name in a pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub name: String,
    /// Other files that the pool has under spellings of the same path, which
    /// only one that an older release wrote can have.
    pub others: Vec<String>,
    /// If the pool has no file of this name: the one it has under the last part
    /// of it, which is what a file at such a path is stored under.
    pub by_last_part: Option<String>,
}

impl Found {
    fn new(name: String) -> Self {
        Self { name, others: Vec::new(), by_last_part: None }
    }

    /// What to say of the other files that could be meant.
    pub fn note(&self) -> Option<String> {
        if let Some(there) = &self.by_last_part {
            return Some(format!("the pool has '{there}', which is what a file from outside the folder is stored as. Say that name if it is the one"));
        }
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

/// Whether a file can be given this name.
pub fn check(name: &str) -> Result<(), String> {
    match usual(name).rsplit('/').next() {
        None | Some("" | "." | "..") => Err(format!("'{name}' is no name for a file")),
        Some(_) => check_length(name),
    }
}

/// The archive header lists every file of a pool, and one that it has no room
/// for would not come back from its strands.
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
    Some(Found { others, ..Found::new(found.to_string()) })
}

/// The name to store the file at `path` under, or a text called that: that of
/// the file the pool has by it, or what a new one is called.
pub fn for_store(catalog: &Catalog, path: &str) -> Found {
    let new = stored_name(path);
    find(catalog, path).or_else(|| find(catalog, new)).unwrap_or_else(|| Found::new(usual(new)))
}

/// The file the pool has that is called `given`, or that name for the answer
/// that it has none. A path from outside the folder is not taken for the file
/// that is stored under its last part, which can be another one.
pub fn named(catalog: &Catalog, given: &str) -> Found {
    find(catalog, given).unwrap_or_else(|| {
        let last = stored_name(given);
        let by_last_part = if last == given { None } else { find(catalog, last).map(|found| found.name) };
        Found { by_last_part, ..Found::new(usual(given)) }
    })
}

/// The same for a command that changes the file or deletes it, which cannot be taken
/// back for a wrong one. If the pool has none that is called exactly that, it asks
/// for the exact name when two are under spellings of the path, and when there was
/// one that is gone: a `delete` given twice is not for the file that is left.
pub fn to_change(os: &NucleOS, given: &str) -> Result<Found, String> {
    // One that was lost with a damaged state is meant by its name too.
    if os.files_lost().contains(&given) {
        return Ok(Found::new(given.to_string()));
    }
    let in_usual = usual(given);
    let same: Vec<String> = os.catalog.list().into_iter().filter(|file| usual(&file.filename) == in_usual).map(|file| format!("'{}'", file.filename)).collect();
    let is_gone = os.is_gone(given) || os.is_gone(&in_usual);
    if os.catalog.contains_name(given) || same.is_empty() || (same.len() == 1 && !is_gone) {
        return Ok(named(&os.catalog, given));
    }
    let there = same.join(" and ");
    Err(if same.len() > 1 {
        format!("the pool has {there}, which are spellings of one path, and no file that is called '{given}'. Give the exact name of the one that is meant")
    } else {
        format!("the pool has no '{given}' any more. It has {there}, a file of its own under another spelling of the same path. If that is the one, give its exact name")
    })
}

/// What a file that has the name `old` is called when it is given the name
/// `new`, unless another file has that in some spelling.
pub fn for_rename(catalog: &Catalog, old: &str, new: &str) -> Result<String, String> {
    let new = usual(stored_name(new));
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
            assert_eq!(find(&os.catalog, given), Some(Found::new("./docs/a.txt".into())), "{given}");
        }
        os.dna_write("docs/a.txt", b"new", 0).unwrap();
        for (given, name, other) in [("docs/a.txt", "docs/a.txt", "./docs/a.txt"), ("./docs/a.txt", "./docs/a.txt", "docs/a.txt"), ("docs//a.txt", "docs/a.txt", "./docs/a.txt")] {
            let found = find(&os.catalog, given).unwrap();
            assert_eq!((found.name.as_str(), &found.others[..]), (name, &[other.to_string()][..]), "{given}");
            assert!(found.note().unwrap().contains(other));
        }
        assert_eq!(find(&os.catalog, "a.txt"), None);
        assert_eq!((for_store(&os.catalog, "./b.txt"), named(&os.catalog, "./b.txt")), (Found::new("b.txt".into()), Found::new("b.txt".into())));
        // From outside: a new file by its last part, and no other file by that.
        os.dna_write("report.bin", b"r", 0).unwrap();
        for path in ["../data/report.bin", "/srv/report.bin", "x/../../report.bin"] {
            assert_eq!(for_store(&os.catalog, path).name, "report.bin", "{path}");
            let found = named(&os.catalog, path);
            assert!(found.name == usual(path) && found.note().unwrap().contains("the pool has 'report.bin'"), "{found:?}");
        }
        for name in ["", ".", "..", "/", "a/..", "../.."] {
            assert!(check(name).is_err() && os.dna_write(name, b"x", 0).is_err() && os.dna_rename("report.bin", name).is_err(), "{name:?}");
        }
        assert_eq!(for_rename(&os.catalog, "docs/a.txt", "./c.txt").unwrap(), "c.txt");
        assert!(for_rename(&os.catalog, "docs/a.txt", "docs/./a.txt").unwrap_err().contains("'./docs/a.txt' already exists"));
        assert_eq!(under(&os.catalog, "docs/"), ["./docs/a.txt", "docs/a.txt"]);
    }
}
