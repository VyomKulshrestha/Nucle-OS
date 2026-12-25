//! A directory that a command writes files into by names it did not choose:
//! they come from a pool, or from DNA. Two of them can be one file here. Windows
//! and macOS take `a.txt` and `A.TXT` for the same, Windows drops a dot or a
//! space at the end, has no file called `NUL` or `q?.txt`, and hides what is
//! written to `ab:cd`.
//!
//! Every name gets a file of its own. Whether two are one is asked of the disk,
//! which knows, and not worked out from the names.

use crate::output_file::OutputFile;
use std::path::{Path, PathBuf};

pub struct OutputDir<'a> {
    root: &'a Path,
    /// Whether a file that was there before may be replaced. One that was
    /// written here never is.
    force: bool,
    written: Vec<FileId>,
}

/// Which file on the disk a path leads to.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FileId(#[cfg(unix)] (u64, u64), #[cfg(not(unix))] PathBuf);

impl FileId {
    fn of(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(path).ok().map(|file| Self((file.dev(), file.ino())))
        }
        // The path as the disk has it, in its own spelling.
        #[cfg(not(unix))]
        path.canonicalize().ok().map(Self)
    }
}

impl<'a> OutputDir<'a> {
    pub fn new(root: &'a Path, force: bool) -> Self {
        Self { root, force, written: Vec::new() }
    }

    /// Writes a file by its name under the directory, and gives the path it has.
    /// That is the first of `name-2`, `name-3`, ... if a file written before has
    /// the name, or a folder has. A folder that a file is in the way of is
    /// numbered in the same way.
    pub fn write(&mut self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        let parts = parts(name);
        let (last, folders) = parts.split_last().ok_or("it has no name")?;
        let mut folder = self.root.to_path_buf();
        for name in folders {
            folder = first_of(&folder, name, Path::is_file);
        }
        std::fs::create_dir_all(&folder).map_err(|e| format!("could not create '{}': {e}", folder.display()))?;
        let path = first_of(&folder, last, |path| self.is_ours(path) || path.is_dir());
        OutputFile { path: &path, force: self.force }.write(bytes)?;
        let written = FileId::of(&path).filter(|_| std::fs::metadata(&path).is_ok_and(|file| file.is_file() && file.len() == bytes.len() as u64));
        self.written.push(written.ok_or_else(|| format!("'{}' does not hold it after it was written", path.display()))?);
        Ok(path)
    }

    /// Whether a path leads to a file that was written here.
    fn is_ours(&self, path: &Path) -> bool {
        path.is_file() && FileId::of(path).is_some_and(|file| self.written.contains(&file))
    }
}

/// The most bytes that every disk takes for a name.
const LONGEST: usize = 255;

/// `name` and `end`, with as much taken off `name` as it takes to fit.
fn fitting(name: &str, end: &str) -> String {
    let mut most = name.len().min(LONGEST - end.len());
    while !name.is_char_boundary(most) {
        most -= 1;
    }
    format!("{}{end}", &name[..most])
}

/// `name` in `folder`, or the first of `name-2`, `name-3`, ... that is not
/// `taken`.
fn first_of(folder: &Path, name: &str, taken: impl Fn(&Path) -> bool) -> PathBuf {
    let numbered = (2..).map(|n| fitting(name, &format!("-{n}")));
    let mut paths = std::iter::once(name.to_string()).chain(numbered).map(|name| folder.join(name));
    paths.find(|path| !taken(path)).unwrap_or_else(|| folder.join(name))
}

/// The folders of `name` and its last part, as this system can have them under
/// a directory. The name is not trusted: what leads out of the directory is
/// given a folder that says so, as the language does for the path of a file that
/// a program stores. No name is refused, since the bytes that were rebuilt have
/// no other way out.
fn parts(name: &str) -> Vec<String> {
    let separator = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    let root = name.starts_with(separator).then(|| "_root".to_string());
    let mut parts: Vec<String> = root.into_iter().collect();
    parts.extend(name.split(separator).filter(|part| !["", "."].contains(part)).map(|part| {
        let part = if part == ".." { "_up".to_string() } else if cfg!(windows) { on_windows(part) } else { part.replace('\0', "_") };
        fitting(&part, "")
    }));
    if parts.is_empty() {
        parts.push("_".to_string());
    }
    parts
}

/// Whether a file at `path` under `root` is called what `name` says.
pub fn is_called(root: &Path, path: &Path, name: &str) -> bool {
    path.strip_prefix(root).is_ok_and(|path| path.components().map(|part| part.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/") == name)
}

/// The nearest name to `part` that Windows can give a file. Not for `.` and `..`.
pub fn on_windows(part: &str) -> String {
    let part: String = part.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    let part = part.trim_end_matches(['.', ' ']);
    // `NUL.txt` is the device as well.
    let stem = part.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let device = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"].contains(&stem.as_str())
        || stem.strip_prefix("COM").or(stem.strip_prefix("LPT")).is_some_and(|n| n.chars().count() == 1 && n.contains(|c: char| c.is_ascii_digit() || "¹²³".contains(c)));
    if part.is_empty() || device { format!("_{part}") } else { part.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nucle_output_dir_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_name_written_before_is_numbered() {
        let root = scratch("numbered");
        let mut out = OutputDir::new(&root, true);
        for (content, expected) in [("1", "a.txt"), ("2", "a.txt-2"), ("3", "a.txt-3")] {
            assert_eq!(out.write("a.txt", content.as_bytes()).unwrap(), root.join(expected));
            assert_eq!(std::fs::read_to_string(root.join(expected)).unwrap(), content);
        }
        // A file where a folder is to be, and the other way round, also if this
        // command wrote neither.
        assert_eq!(out.write("a.txt/b.txt", b"4").unwrap(), root.join("a.txt-4").join("b.txt"));
        assert_eq!(out.write("a.txt/c.txt", b"5").unwrap(), root.join("a.txt-4").join("c.txt"));
        assert_eq!(out.write("a.txt-4", b"6").unwrap(), root.join("a.txt-4-2"));
        let mut again = OutputDir::new(&root, false);
        assert_eq!(again.write("a.txt-4", b"6").unwrap_err(), format!("'{}' already exists; use --force to replace it", root.join("a.txt-4-2").display()));
        assert_eq!(again.write("a.txt-2/x.txt", b"7").unwrap(), root.join("a.txt-2-2").join("x.txt"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn a_name_that_leaves_the_directory_is_given_one_inside_it() {
        for (name, expected) in [
            ("../escape.txt", &["_up", "escape.txt"][..]), ("pilot/../../escape.txt", &["pilot", "_up", "_up", "escape.txt"]), ("/etc/passwd", &["_root", "etc", "passwd"]), ("..", &["_up"]),
            ("./pilot.txt", &["pilot.txt"]), ("a//b", &["a", "b"]), ("a/", &["a"]), ("", &["_"]), (".", &["_"]), ("/", &["_root"]), ("a\0b", &["a_b"]), ("pilot/pilot.txt", &["pilot", "pilot.txt"]),
        ] {
            assert_eq!(parts(name), expected, "{name:?}");
        }
        let windows: &[&str] = if cfg!(windows) { &["_up", "C_", "x.txt"] } else { &["..\\C:\\x.txt"] };
        assert_eq!(parts("..\\C:\\x.txt"), windows);
    }

    /// The longest name a disk takes has no room for `-2`.
    #[test]
    fn a_long_name_can_be_numbered_too() {
        let root = scratch("long");
        let mut out = OutputDir::new(&root, true);
        for name in ["n".repeat(255), "n".repeat(255), format!("{}.v1", "n".repeat(255)), "\u{e9}".repeat(127), "\u{e9}".repeat(127)] {
            let path = out.write(&name, b"x").unwrap();
            assert!(path.file_name().unwrap().len() <= 255, "{}", path.display());
        }
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 5);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn windows_gets_names_it_can_have() {
        for (name, expected) in [
            ("a.txt", "a.txt"), ("a.txt. .", "a.txt"), ("ab:cd", "ab_cd"), ("C:", "C_"), ("q?.txt", "q_.txt"), ("NUL", "_NUL"), ("nul.tar.gz", "_nul.tar.gz"), ("com1", "_com1"),
            ("com10", "com10"), ("LPT\u{b2}.x", "_LPT\u{b2}.x"), ("console", "console"), ("...", "_"), ("a\nb", "a_b"), ("\u{e9}", "\u{e9}"),
        ] {
            assert_eq!(on_windows(name), expected, "{name:?}");
        }
    }
}
