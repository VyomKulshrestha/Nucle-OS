//! What a pool calls the files stored in it.
//!
//! `store "2025/report.txt" into hot` keeps the file as
//! `hot/2025/report.txt`: the path as the program writes it, so that
//! `2025/report.txt` and `2026/report.txt` are two files and not two
//! versions of one. Two different paths never get one name.
//!
//! A name also has to be safe to write back out: it is read from DNA by
//! `nucle restore`, on any system, which refuses one that is absolute or
//! climbs out of the folder it restores into. So a path that leaves the
//! program's folder is kept under a folder that says how it left:
//!
//! | Path | Name |
//! |---|---|
//! | `2025/report.txt`, `./2025/report.txt`, `2025\report.txt` | `2025/report.txt` |
//! | `2024/../2025/report.txt` | `2025/report.txt` |
//! | `../shared/report.txt` | `_up/shared/report.txt` |
//! | `/srv/report.txt` | `_root/srv/report.txt` |
//! | `C:\data\report.txt` | `_drive/C/data/report.txt` |
//! | `C:report.txt` | `_cwd/C/report.txt` |
//! | `\\server\share\report.txt` | `_unc/server/share/report.txt` |
//!
//! A real folder with one of those five names gets one more underscore.
//! Only the text of the path is used, never where the program is, so one
//! program gives the same names on every machine.

const MARKERS: [&str; 5] = ["up", "root", "drive", "cwd", "unc"];

/// Where a file at `path` lives in the VFS once stored into `pool`:
/// `<pool>/<name>`. Each pool is a namespace of its own, so one file stored
/// into `hot` and `cold` is two files, not two versions of one.
pub fn pool_path(pool: &str, path: &str) -> String {
    format!("{pool}/{}", stored_name(path))
}

/// Which file of a pool a `delete` of `name` is for: the one that the pool has
/// by that name, or that the program itself has used it for (`is_there`). A name
/// with no folder can also be the end of a longer one (`report.txt` for
/// `2025/report.txt`), since pools kept only the file name in 1.0 and programs
/// written for it delete by that; but only when it can mean just one of the files
/// the pool has (`held`). `Err` has the ones it could mean.
///
/// A run, a plan and a batch for a lab all go by this.
pub(crate) fn meant_in_pool(name: &str, is_there: impl FnOnce(&str) -> bool, held: impl FnOnce() -> Vec<String>) -> Result<String, Vec<String>> {
    if name.contains('/') || is_there(name) {
        return Ok(name.to_string());
    }
    let end = format!("/{name}");
    let mut longer: Vec<String> = held().into_iter().filter(|held| held.ends_with(&end)).collect();
    match longer.len() {
        0 => Ok(name.to_string()),
        1 => Ok(longer.remove(0)),
        _ => Err(longer),
    }
}

/// What a `delete` that could be of any of these files says.
pub(crate) fn could_be_any(name: &str, pool: &str, files: &[String]) -> String {
    let files: Vec<String> = files.iter().map(|file| format!("{pool}/{file}")).collect();
    format!("'{name}' could be any of these files in {pool}: {}; write its folder too", files.join(", "))
}

/// What there is to say of a `for ... in files of` whose pool nobody has read.
pub(crate) fn of_a_pool_not_read(item: &str, pool: &str, line: usize) -> String {
    format!("`for {item} in files of {pool}` on line {line} goes over the files that the program itself has stored by then, since there was no kept pool to read; with `--pool-dir` and the directory of one, the files it holds in '{pool}' count too")
}

/// The name a pool gives the file at `path`; see the module docs.
pub fn stored_name(path: &str) -> String {
    let separator = |c: char| c == '/' || c == '\\';
    // `\\?\C:\data` is `C:\data`.
    let path = path.strip_prefix(r"\\?\").unwrap_or(path);
    let mut name: Vec<String> = Vec::new();
    let (absolute, rest) = if path.starts_with(separator) {
        let rest = &path[1..];
        name.push(if rest.starts_with(separator) { "_unc" } else { "_root" }.to_string());
        (true, rest)
    } else if path.starts_with(|c: char| c.is_ascii_alphabetic()) && path[1..].starts_with(':') {
        let rest = &path[2..];
        let absolute = rest.starts_with(separator);
        name.push(if absolute { "_drive" } else { "_cwd" }.to_string());
        name.push(path[..1].to_string());
        (absolute, rest)
    } else {
        (false, path)
    };

    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split(separator) {
        match part {
            "" | "." => {}
            // Out of a folder just entered, or out of the starting one. The
            // root has nothing above it.
            ".." => {
                if parts.pop().is_none() && !absolute {
                    name.push("_up".to_string());
                }
            }
            part => parts.push(part),
        }
    }
    name.extend(parts.into_iter().map(|part| {
        let marker = part.starts_with('_') && MARKERS.contains(&part.trim_start_matches('_'));
        if marker { format!("_{part}") } else { part.to_string() }
    }));
    name.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn a_path_in_the_programs_folder_is_its_own_name() {
        for path in ["report.txt", "./report.txt", "2025/../report.txt", ".//report.txt"] {
            assert_eq!(stored_name(path), "report.txt", "{path}");
        }
        for path in ["2025/report.txt", "2025\\report.txt", "./2025//report.txt", "2024/../2025/report.txt"] {
            assert_eq!(stored_name(path), "2025/report.txt", "{path}");
        }
        assert_eq!(pool_path("hot", "2025/report.txt"), "hot/2025/report.txt");
    }

    #[test]
    fn a_path_that_leaves_it_says_how() {
        for (path, name) in [
            ("../report.txt", "_up/report.txt"),
            ("../../a/../b/report.txt", "_up/_up/b/report.txt"),
            ("a/../../report.txt", "_up/report.txt"),
            ("/srv/report.txt", "_root/srv/report.txt"),
            ("/../srv/report.txt", "_root/srv/report.txt"),
            ("C:\\data\\report.txt", "_drive/C/data/report.txt"),
            ("C:/data/report.txt", "_drive/C/data/report.txt"),
            ("\\\\?\\C:\\data\\report.txt", "_drive/C/data/report.txt"),
            ("C:report.txt", "_cwd/C/report.txt"),
            ("C:..\\report.txt", "_cwd/C/_up/report.txt"),
            ("\\\\server\\share\\report.txt", "_unc/server/share/report.txt"),
            ("_up/report.txt", "__up/report.txt"),
            ("__root/report.txt", "___root/report.txt"),
        ] {
            assert_eq!(stored_name(path), name, "{path}");
        }
    }

    /// Every path of up to four of these pieces, each way it can start: two
    /// with one name are the same place, and no name climbs or is absolute.
    #[test]
    fn different_places_never_share_a_name_and_every_name_is_safe() {
        // The place a path means: what it starts from, how far up it goes,
        // and the folders down from there.
        fn place(start: &str, pieces: &[&str]) -> (String, usize, Vec<String>) {
            let (mut up, mut down) = (0, Vec::new());
            for piece in pieces {
                match *piece {
                    ".." if down.pop().is_some() => {}
                    ".." => up += 1,
                    "." => {}
                    piece => down.push(piece.to_string()),
                }
            }
            // Nothing is above a root.
            (start.to_string(), if ["", "C:"].contains(&start) { up } else { 0 }, down)
        }
        const PIECES: [&str; 10] = ["a", "b.txt", ".", "..", "_up", "__up", "_root", "_drive", "C", "_x"];
        let mut seen: HashMap<String, (String, usize, Vec<String>)> = HashMap::new();
        let mut paths: Vec<Vec<&str>> = vec![Vec::new()];
        for _ in 0..4 {
            paths = paths.iter().flat_map(|p| PIECES.iter().map(|piece| [&p[..], &[piece]].concat())).chain([Vec::new()]).collect();
            for pieces in paths.iter().filter(|p| !p.is_empty()) {
                for start in ["", "/", "C:", "C:/", "//"] {
                    let path = format!("{start}{}", pieces.join("/"));
                    let name = stored_name(&path);
                    assert!(name.split('/').all(|part| part != "." && part != ".." && !part.contains([':', '\\'])), "{path} -> {name}");
                    assert!(!name.starts_with('/'), "{path} -> {name}");
                    let here = place(start, pieces);
                    let there = seen.entry(name.clone()).or_insert_with(|| here.clone());
                    assert_eq!(*there, here, "{path} -> {name}");
                }
            }
        }
        assert!(seen.len() > 10_000, "only {} names", seen.len());
    }
}
