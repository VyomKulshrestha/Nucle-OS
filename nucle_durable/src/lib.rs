//! # Files whose loss costs data
//!
//! Pool state, pool keys, block-device images and job records are written
//! here, so that "saved" means the bytes are on the disk and a file damaged
//! later is noticed and has a copy to go back to.
//!
//! - [`write_atomic`] writes a new file beside the old one, flushes it, and
//!   renames it over the old one. Renaming without the flush is what a power
//!   cut punishes: the name can reach the disk before the bytes, and the
//!   file comes back as zeros.
//!   [`replace`] does it for a user's file, whose neighbours are the user's.
//! - [`save`] does the same and keeps the file it replaces as
//!   `<name>.previous`.
//! - [`seal`] puts a SHA-256 of a JSON document into it, and [`check_seal`]
//!   compares, however the lines end by now. A document without one, from before
//!   there were seals, passes.
//! - [`load`] reads a saved file, or the previous copy when the current one
//!   is missing or damaged, or a damaged one that can still be read when
//!   there is nothing better, saying which and why.
//! - [`locked`] runs a function while holding a lock file, so that a
//!   read-change-write by one process is not interleaved with another's.

use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(suffix);
    path.with_file_name(name)
}

/// The copy [`save`] keeps of the file it replaced.
pub fn previous_path(path: &Path) -> PathBuf {
    beside(path, ".previous")
}

/// Where [`save`] moves a current file that turned out to be damaged.
pub fn damaged_path(path: &Path) -> PathBuf {
    beside(path, ".damaged")
}

/// What else [`save`] can leave beside a file: a damaged one that was moved,
/// and what an interrupted save had written.
pub fn leftovers(path: &Path) -> [PathBuf; 4] {
    let (previous, damaged) = (previous_path(path), damaged_path(path));
    [beside(path, ".tmp"), beside(&previous, ".tmp"), beside(&damaged, ".tmp"), damaged]
}

/// Flushes the directory `path` is in, so a rename in it is on the disk too.
/// Windows has no such call for a directory; NTFS journals the rename, and
/// the bytes it points at were flushed before it.
fn sync_directory_of(path: &Path) {
    #[cfg(unix)]
    {
        let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        // Some file systems refuse to flush a directory; the file itself is
        // flushed either way.
        let _ = File::open(parent).and_then(|dir| dir.sync_all());
    }
    #[cfg(not(unix))]
    let _ = path;
}

/// Writes `bytes` to a new file beside `path` and flushes them.
fn write_beside(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let tmp = beside(path, ".tmp");
    let file = File::create(&tmp)?;
    fill(file, tmp, bytes)
}

/// The same under a name that nothing has, and that is short enough for a disk
/// if the file's is.
fn write_beside_others(path: &Path, bytes: &[u8]) -> io::Result<PathBuf> {
    let name = path.file_name().unwrap_or_default();
    let whole = if name.len() > 200 { path.with_file_name("nucle-output") } else { path.to_path_buf() };
    let names = std::iter::once(".tmp".to_string()).chain((2..).map(|n| format!(".tmp-{n}")));
    for tmp in names.map(|name| beside(&whole, &name)) {
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(file) => return fill(file, tmp, bytes),
            // It is there, or a folder is.
            Err(_) if fs::symlink_metadata(&tmp).is_ok() => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!("there is always another number")
}

/// Writes and flushes a file that was just made at `tmp`.
fn fill(mut file: File, tmp: PathBuf, bytes: &[u8]) -> io::Result<PathBuf> {
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    drop(file);
    match written {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(e)
        }
    }
}

/// Replaces `path` with `bytes`. When this returns, the bytes are on the
/// disk; until then, and if it fails, the old file is untouched. A path that
/// is something other than a file, such as `/dev/stdout`, is written to as
/// it is, and a symbolic link keeps pointing where it did.
///
/// This is for a file whose `<name>.tmp` is the program's too. See [`replace`]
/// for any other.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_through(path, bytes, write_beside)
}

/// [`write_atomic`] for a file among files of the user's, one of which may be
/// called `<name>.tmp`. None of them is touched.
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    write_through(path, bytes, write_beside_others)
}

fn write_through(path: &Path, bytes: &[u8], write_beside: impl Fn(&Path, &[u8]) -> io::Result<PathBuf>) -> io::Result<()> {
    let target = match fs::metadata(path) {
        Ok(existing) if !existing.is_file() => return fs::write(path, bytes),
        Ok(_) => fs::canonicalize(path)?,
        Err(_) => path.to_path_buf(),
    };
    let tmp = write_beside(&target, bytes)?;
    let replaced = fs::metadata(&target)
        .map_or(Ok(()), |old| fs::set_permissions(&tmp, old.permissions()))
        .and_then(|()| fs::rename(&tmp, &target));
    if replaced.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    replaced?;
    sync_directory_of(&target);
    Ok(())
}

/// Writes `bytes` to a file that must not exist yet, flushed.
pub fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    if let Err(e) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = fs::remove_file(path);
        return Err(e);
    }
    sync_directory_of(path);
    Ok(())
}

/// Whether the file [`save`] is about to replace should be kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Current {
    /// It was read and is whole: it becomes the previous copy.
    Good,
    /// It is damaged: it is moved to `<name>.damaged`, and the previous copy
    /// stays the last good one.
    Damaged,
}

/// Like [`write_atomic`], keeping the file it replaces. The current file and
/// the previous copy stay what they are until the new one has taken the
/// current one's name, and only then does the old one become the previous
/// copy: a save that fails has changed nothing.
pub fn save(path: &Path, bytes: &[u8], current: Current) -> io::Result<()> {
    let kept = match current {
        Current::Good => previous_path(path),
        Current::Damaged => damaged_path(path),
    };
    let aside = beside(&kept, ".tmp");
    let tmp = write_beside(path, bytes)?;
    let replaced = set_aside(path, &aside).and_then(|()| fs::rename(&tmp, path));
    if let Err(e) = replaced {
        let _ = fs::remove_file(&tmp);
        let _ = fs::remove_file(&aside);
        return Err(e);
    }
    // The new file is saved. If its predecessor cannot be put in place, the
    // copy that was there is an older one, and that is no reason to say the
    // save failed.
    if aside.exists() && fs::rename(&aside, &kept).is_err() {
        let _ = fs::remove_file(&aside);
    }
    sync_directory_of(path);
    Ok(())
}

/// Gives `path`, if there is one, the second name `aside`. Where there are no
/// hard links it is copied.
fn set_aside(path: &Path, aside: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    match fs::remove_file(aside) {
        Err(e) if e.kind() != ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    if fs::hard_link(path, aside).is_ok() {
        return Ok(());
    }
    fs::copy(path, aside)?;
    OpenOptions::new().write(true).open(aside)?.sync_all()
}

const SEAL_START: &str = "{\n  \"sha256\": \"";
const SEAL_END: &str = "\",\n";

/// `json`, a pretty-printed object, with the SHA-256 of itself as its first
/// field. Readers that do not know the field skip it.
pub fn seal(json: &str) -> Vec<u8> {
    let Some(fields) = json.strip_prefix("{\n") else { return json.as_bytes().to_vec() };
    format!("{SEAL_START}{}{SEAL_END}{fields}", hash(&[json.as_bytes()])).into_bytes()
}

/// [`seal`] of a compact JSON object of about `size` bytes, which `write`
/// writes. It is made in place: a large one has no room for copies.
pub fn seal_with(size: usize, write: impl FnOnce(&mut dyn io::Write) -> io::Result<()>) -> io::Result<Vec<u8>> {
    /// Leaves out the first byte, the brace that the seal's line starts with.
    struct Fields(Vec<u8>, bool);
    impl io::Write for Fields {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let skipped = usize::from(!self.1).min(bytes.len());
            self.1 |= skipped > 0;
            self.0.extend_from_slice(&bytes[skipped..]);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut document = Vec::with_capacity(size + SEALED_FROM);
    document.extend_from_slice(SEAL_START.as_bytes());
    document.extend_from_slice(&[b'0'; 64]);
    document.extend_from_slice(SEAL_END.as_bytes());
    let mut fields = Fields(document, false);
    write(&mut fields)?;
    let mut document = fields.0;
    let seal = hash(&[b"{\n", &document[SEALED_FROM..]]);
    document[SEAL_START.len()..][..64].copy_from_slice(seal.as_bytes());
    Ok(document)
}

/// Where what is sealed starts in a sealed document.
const SEALED_FROM: usize = SEAL_START.len() + 64 + SEAL_END.len();

/// `text` after a line end, whichever kind of it.
fn after_line_end(text: &[u8]) -> Option<&[u8]> {
    text.strip_prefix(b"\n").or_else(|| text.strip_prefix(b"\r\n"))
}

/// What comes after `SEAL_START`. An editor or a transfer as text can have changed
/// how the lines end, which means nothing in JSON.
fn after_seal_start(bytes: &[u8]) -> Option<&[u8]> {
    after_line_end(bytes.strip_prefix(b"{")?)?.strip_prefix(&SEAL_START.as_bytes()[2..])
}

/// Whether a document has a seal, whatever it says. [`load`] has checked it.
pub fn is_sealed(bytes: &[u8]) -> bool {
    after_seal_start(bytes).is_some()
}

/// Tells one state of a file from another, whoever wrote it.
pub fn fingerprint(bytes: &[u8]) -> String {
    hash(&[bytes])
}

fn hash(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    parts.iter().for_each(|part| hasher.update(part));
    hasher.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// Whether a document [`seal`] made is still what it was. One without a seal
/// passes: there is nothing to hold it to.
pub fn check_seal(bytes: &[u8]) -> Result<(), String> {
    if bytes.is_empty() {
        return Err("it is empty".into());
    }
    if bytes.iter().all(|&b| b == 0) {
        return Err(format!("it is {} zero bytes", bytes.len()));
    }
    let Some(rest) = after_seal_start(bytes) else {
        // Only a document from before there were seals has none.
        let fields = serde_json::from_slice::<std::collections::HashMap<String, serde::de::IgnoredAny>>(bytes);
        return if fields.is_ok_and(|fields| fields.contains_key("sha256")) {
            Err("it has a checksum, and something else has written it anew since, so that cannot be checked".into())
        } else {
            Ok(())
        };
    };
    let fields = rest.get(64..).and_then(|rest| after_line_end(rest.strip_prefix(b"\",")?));
    let is_what_was_sealed = |fields: &[u8]| hash(&[b"{\n", fields]).as_bytes() == &rest[..64];
    match fields {
        Some(fields) if is_what_was_sealed(fields) || is_what_was_sealed(&with_our_line_ends(fields)) => Ok(()),
        _ => Err("its contents do not match its checksum".into()),
    }
}

/// `text` with its lines ending as [`seal`] has them, and none after the last.
fn with_our_line_ends(text: &[u8]) -> Vec<u8> {
    let end = text.iter().rposition(|byte| !b"\r\n".contains(byte)).map_or(0, |last| last + 1);
    let is_kept = |at: &usize| text[*at] != b'\r' || text.get(at + 1) != Some(&b'\n');
    (0..end).filter(is_kept).map(|at| text[at]).collect()
}

/// Why a file could not be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unusable {
    /// It is not what was written, so an older copy is better.
    Damaged(String),
    /// It is whole, and not for this program: a later release wrote it, or
    /// another build. An older copy would hide what that one saved, and the
    /// next save would replace it.
    Foreign(String),
}

impl Unusable {
    /// The same about a file that is known to be whole. Whatever is wrong with
    /// it is then no damage.
    pub fn in_a_whole_file(self) -> Self {
        match self {
            Self::Damaged(why) => Self::Foreign(format!(
                "it matches its checksum, so it is what was saved, but not by a release like this one: {why}. Open it with the release that saved it, or a later one"
            )),
            foreign => foreign,
        }
    }

    /// Why a document that should be `what`, "a device image" for instance, is
    /// none. A checksum says whether it is damaged ([`load`]). Without one, a
    /// whole JSON document in which a field is missing is not damaged either: a
    /// wrong byte or a lost end does not leave that.
    pub fn does_not_parse(json: &[u8], what: &str, e: &serde_json::Error) -> Self {
        let why = format!("it does not parse as {what}: {e}");
        let lacks_a_field = e.is_data() && e.to_string().starts_with("missing field");
        if lacks_a_field && !is_sealed(json) && serde_json::from_slice::<serde::de::IgnoredAny>(json).is_ok() {
            return Self::Foreign(format!("{why}. No release of nucle leaves that field out, so something else saved it"));
        }
        Self::Damaged(why)
    }
}

impl From<String> for Unusable {
    fn from(why: String) -> Self {
        Self::Damaged(why)
    }
}

/// Why [`load`] did not simply return the current file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Problem {
    /// The current file is missing or damaged, as said here, and this is the
    /// previous copy.
    Previous(String),
    /// The current file does not match its checksum, as said here, and there
    /// is no good copy of it. It can still be read, so this is it.
    Unverified(String),
}

/// A file [`load`] read.
#[derive(Debug)]
pub struct Loaded<T> {
    pub value: T,
    pub problem: Option<Problem>,
}

impl<T> Loaded<T> {
    /// What [`save`] should do with the current file.
    pub fn current(&self) -> Current {
        if self.problem.is_some() { Current::Damaged } else { Current::Good }
    }
}

/// Reads `path` with `parse`, or the previous copy when the current one is
/// missing, fails its checksum or, having none, does not parse. `None` when
/// there is neither. A file that fails its checksum and still parses is better
/// than no file, so it is used when there is no good previous copy. An error
/// reading a file that is there, such as a missing permission, a file from a
/// later release, and one that matches its checksum and does not parse are
/// errors and not a reason to use older data.
pub fn load<T>(path: &Path, parse: impl Fn(&[u8]) -> Result<T, Unusable>) -> Result<Option<Loaded<T>>, String> {
    let read = |path: &Path| -> Result<Option<Vec<u8>>, String> {
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("failed to read '{}': {e}", path.display())),
        }
    };
    let whole = |bytes: &[u8]| {
        check_seal(bytes).map_err(Unusable::Damaged)?;
        parse(bytes).map_err(|why| if is_sealed(bytes) { why.in_a_whole_file() } else { why })
    };
    let previous = previous_path(path);
    let foreign = |why: String| {
        let kept = if previous.exists() { format!(". It stays as it is, and so does the copy of the save before, '{}'", previous.display()) } else { String::new() };
        format!("'{}' cannot be used: {why}{kept}", path.display())
    };
    let current = read(path)?;
    let why = match &current {
        Some(bytes) => match whole(bytes) {
            Ok(value) => return Ok(Some(Loaded { value, problem: None })),
            Err(Unusable::Foreign(why)) => return Err(foreign(why)),
            Err(Unusable::Damaged(why)) => format!("'{}' is damaged: {why}", path.display()),
        },
        None => format!("'{}' is missing", path.display()),
    };
    let older = match read(&previous)? {
        Some(bytes) => match whole(&bytes) {
            Ok(value) => return Ok(Some(Loaded { value, problem: Some(Problem::Previous(why)) })),
            Err(Unusable::Damaged(older) | Unusable::Foreign(older)) => {
                format!("the previous copy '{}' cannot be used either: {older}", previous.display())
            }
        },
        None => "there is no previous copy".to_string(),
    };
    match current.map(|bytes| parse(&bytes)) {
        None if !previous.exists() => Ok(None),
        Some(Ok(value)) => Ok(Some(Loaded { value, problem: Some(Problem::Unverified(why)) })),
        Some(Err(Unusable::Foreign(why))) => Err(foreign(why)),
        _ => Err(format!("{why}, and {older}")),
    }
}

/// How long [`locked`] waits for another process.
pub const LOCK_WAIT: Duration = Duration::from_secs(60);

/// Runs `f` while holding an exclusive lock on `lock_file`, waiting up to
/// [`LOCK_WAIT`] for any other process that holds it. The file is created and
/// stays: removing it would let two processes lock two different files of one
/// name.
pub fn locked<T>(lock_file: &Path, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    locked_within(lock_file, LOCK_WAIT, f)?.unwrap_or_else(|| {
        Err(format!("another process has held the lock '{}' for {} seconds", lock_file.display(), LOCK_WAIT.as_secs()))
    })
}

/// [`locked`] with a wait of its own. `None` if another process still held
/// the lock at the end of it, and `f` was not run.
pub fn locked_within<T>(lock_file: &Path, wait: Duration, f: impl FnOnce() -> T) -> Result<Option<T>, String> {
    let failed = |e: io::Error| format!("failed to lock '{}': {e}", lock_file.display());
    let file = OpenOptions::new().create(true).truncate(false).write(true).open(lock_file).map_err(failed)?;
    let mut lock = fd_lock::RwLock::new(file);
    let start = Instant::now();
    loop {
        match lock.try_write() {
            Ok(_guard) => return Ok(Some(f())),
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            Err(e) => return Err(failed(e)),
        }
        let left = wait.saturating_sub(start.elapsed());
        if left.is_zero() {
            return Ok(None);
        }
        std::thread::sleep(left.min(Duration::from_millis(15)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nucle_durable_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn text(bytes: &[u8]) -> Result<String, Unusable> {
        let text = std::str::from_utf8(bytes).map_err(|e| e.to_string())?;
        if text.contains("later") {
            return Err(Unusable::Foreign("a later release wrote it".into()));
        }
        if text.ends_with('}') { Ok(text.to_string()) } else { Err("cut short".to_string().into()) }
    }

    const ONE: &str = "{\n  \"n\": 1\n}";
    const TWO: &str = "{\n  \"n\": 2\n}";

    #[test]
    fn a_document_sealed_in_place_is_the_one_sealed_from_a_string() {
        for fields in ["\"a\":[1,2],\"b\":\"\u{e9}\"}", "}"] {
            // In pieces, as a serializer writes them.
            let sealed = seal_with(3, |out| {
                out.write_all(b"{")?;
                fields.as_bytes().chunks(3).try_for_each(|bytes| out.write_all(bytes))
            });
            let sealed = sealed.unwrap();
            assert_eq!(sealed, seal(&format!("{{\n{fields}")));
            assert!(is_sealed(&sealed) && check_seal(&sealed).is_ok());
        }
        assert!(!is_sealed(b"{\"a\":1}"));
    }

    #[test]
    fn a_seal_notices_every_changed_byte_and_old_documents_pass() {
        let sealed = seal(ONE);
        check_seal(&sealed).unwrap();
        for i in 0..sealed.len() {
            let mut damaged = sealed.clone();
            damaged[i] ^= 1;
            // Inside the opening of the document the seal is no longer
            // recognised, and the JSON is no longer JSON or no longer ours.
            assert!(i < SEAL_START.len() || check_seal(&damaged).is_err(), "byte {i}");
        }
        assert!(check_seal(&sealed[..sealed.len() - 3]).is_err());
        assert!(check_seal(&sealed[..40]).is_err());
        assert!(check_seal(b"").is_err() && check_seal(&[0; 900]).unwrap_err().contains("900 zero bytes"));
        check_seal(ONE.as_bytes()).unwrap();
    }

    /// An editor, or a transfer as text, changes the ends of the lines. The document
    /// was taken for one without a seal then, whatever else was changed in it.
    #[test]
    fn a_seal_is_read_however_the_lines_end() {
        let with = |bytes: &[u8], end: &str| String::from_utf8(bytes.to_vec()).unwrap().replace('\n', end).into_bytes();
        let compact = seal_with(3, |out| out.write_all(b"{\"n\":[1,2]}")).unwrap();
        for sealed in [seal(ONE), compact] {
            for (end, last) in [("\n", ""), ("\r\n", ""), ("\n", "\n"), ("\r\n", "\r\n")] {
                let text = [with(&sealed, end), last.as_bytes().to_vec()].concat();
                assert!(is_sealed(&text) && check_seal(&text).is_ok(), "{:?}", String::from_utf8_lossy(&text));
                let digit = text.iter().rposition(u8::is_ascii_digit).unwrap();
                let mut damaged = text.clone();
                damaged[digit] ^= 1;
                assert!(is_sealed(&damaged) && check_seal(&damaged).is_err(), "{:?}", String::from_utf8_lossy(&damaged));
            }
            // Written anew by something else, so nothing says that it is what was
            // saved. It does not pass for a document from before there were seals.
            let value: serde_json::Value = serde_json::from_slice(&sealed).unwrap();
            let n = value["n"].clone();
            for text in [value.to_string(), serde_json::to_string_pretty(&value).unwrap().replace("  ", "\t"), format!("{{\"n\":{n},\"sha256\":{}}}", value["sha256"])] {
                assert!(check_seal(text.as_bytes()).unwrap_err().contains("checksum"), "{text}");
            }
        }
        for old in ["{\r\n  \"n\": 1\r\n}", "{\"n\":{\"sha256\":\"0\"}}", "[\"sha256\"]", "\"sha256\""] {
            assert!(!is_sealed(old.as_bytes()) && check_seal(old.as_bytes()).is_ok(), "{old}");
        }
    }

    /// Every state a crash can leave the pair of files in.
    #[test]
    fn a_damaged_or_missing_current_file_falls_back_to_the_previous_one() {
        let path = scratch("fallback").join("state.json");
        assert!(load(&path, text).unwrap().is_none());
        save(&path, &seal(ONE), Current::Good).unwrap();
        assert!(!previous_path(&path).exists());
        save(&path, &seal(TWO), Current::Good).unwrap();
        let good = fs::read(&path).unwrap();
        let loaded = load(&path, text).unwrap().unwrap();
        assert!(loaded.value.contains("\"n\": 2") && loaded.problem.is_none());

        let half = good[..good.len() / 2].to_vec();
        let zeros = vec![0; good.len()];
        let mut torn = good.clone();
        let len = torn.len();
        torn[len - 6..].fill(0);
        for (damage, why) in [(half, "checksum"), (zeros, "zero bytes"), (torn, "checksum"), (Vec::new(), "empty")] {
            fs::write(&path, &damage).unwrap();
            let loaded = load(&path, text).unwrap().unwrap();
            assert!(loaded.value.contains("\"n\": 1"));
            assert!(matches!(&loaded.problem, Some(Problem::Previous(said)) if said.contains(why)), "{:?}", loaded.problem);
            assert_eq!(loaded.current(), Current::Damaged);
        }
        fs::remove_file(&path).unwrap();
        assert!(matches!(load(&path, text).unwrap().unwrap().problem, Some(Problem::Previous(said)) if said.contains("is missing")));
        fs::write(previous_path(&path), b"\0\0").unwrap();
        assert!(load(&path, text).unwrap_err().contains("the previous copy"));
        fs::write(&path, b"").unwrap();
        fs::remove_file(previous_path(&path)).unwrap();
        assert!(load(&path, text).unwrap_err().contains("no previous copy"));
    }

    /// One wrong byte and nothing to go back to: what can be read is better
    /// than nothing.
    #[test]
    fn a_readable_file_that_fails_its_checksum_is_the_last_resort() {
        let path = scratch("unverified").join("state.json");
        let mut damaged = seal(TWO);
        let digit = damaged.len() - 3;
        damaged[digit] = b'7';
        fs::write(&path, &damaged).unwrap();
        for previous in [None, Some(&b"\0\0"[..])] {
            if let Some(bytes) = previous {
                fs::write(previous_path(&path), bytes).unwrap();
            }
            let loaded = load(&path, text).unwrap().unwrap();
            assert!(loaded.value.contains("\"n\": 7"));
            assert!(matches!(&loaded.problem, Some(Problem::Unverified(said)) if said.contains("checksum")), "{:?}", loaded.problem);
            assert_eq!(loaded.current(), Current::Damaged);
        }
        fs::write(previous_path(&path), seal(ONE)).unwrap();
        assert!(load(&path, text).unwrap().unwrap().value.contains("\"n\": 1"));
    }

    /// Its checksum says that it is what was written, so what is wrong with it
    /// is not damage, and the older copy would hide a save.
    #[test]
    fn a_whole_file_that_does_not_read_is_not_a_reason_to_go_back() {
        let path = scratch("whole").join("state.json");
        save(&path, &seal(ONE), Current::Good).unwrap();
        save(&path, &seal("{\n  \"n\": [2"), Current::Good).unwrap();
        let err = load(&path, text).unwrap_err();
        assert!(err.contains("matches its checksum") && err.contains("cut short") && err.contains("state.json.previous"), "{err}");
        // One without a checksum can have been cut short.
        fs::write(&path, "{\n  \"n\": [2").unwrap();
        assert!(load(&path, text).unwrap().unwrap().value.contains("\"n\": 1"));
    }

    #[test]
    fn a_file_from_a_later_release_is_an_error_and_not_a_reason_to_go_back() {
        let path = scratch("later").join("state.json");
        save(&path, &seal(ONE), Current::Good).unwrap();
        save(&path, &seal("{\n  \"later\": 1\n}"), Current::Good).unwrap();
        assert!(load(&path, text).unwrap_err().contains("later release"));
        // Damaged, it is one like any other.
        fs::write(&path, [0; 9]).unwrap();
        assert!(load(&path, text).unwrap().unwrap().value.contains("\"n\": 1"));
    }

    #[test]
    fn a_damaged_file_never_becomes_the_previous_copy() {
        let path = scratch("damaged").join("state.json");
        save(&path, &seal(ONE), Current::Good).unwrap();
        save(&path, &seal(ONE), Current::Good).unwrap();
        fs::write(&path, [0; 50]).unwrap();
        save(&path, &seal(TWO), Current::Damaged).unwrap();
        assert_eq!(fs::read(previous_path(&path)).unwrap(), seal(ONE));
        assert_eq!(fs::read(damaged_path(&path)).unwrap(), [0; 50]);
        assert_eq!(fs::read(&path).unwrap(), seal(TWO));
    }

    /// A save that stopped after writing its new file, or after renewing the
    /// previous copy, leaves the current file as it was.
    #[test]
    fn an_interrupted_save_leaves_the_current_file() {
        let path = scratch("interrupted").join("state.json");
        save(&path, &seal(ONE), Current::Good).unwrap();
        write_beside(&path, &seal(TWO)).unwrap();
        fs::hard_link(&path, previous_path(&path)).unwrap();
        assert!(load(&path, text).unwrap().unwrap().value.contains("\"n\": 1"));
        save(&path, &seal(TWO), Current::Good).unwrap();
        assert!(load(&path, text).unwrap().unwrap().value.contains("\"n\": 2"));
        assert_eq!(fs::read(previous_path(&path)).unwrap(), seal(ONE));
    }

    /// Another program holds the current file open, so nothing can take its
    /// name. The older copy has to be there after that too.
    #[cfg(windows)]
    #[test]
    fn a_save_that_fails_at_the_last_step_changes_nothing() {
        use std::os::windows::fs::OpenOptionsExt;
        let path = scratch("held").join("state.json");
        save(&path, &seal(ONE), Current::Good).unwrap();
        save(&path, &seal(TWO), Current::Good).unwrap();
        const FILE_SHARE_READ: u32 = 1;
        for current in [Current::Good, Current::Damaged] {
            let held = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ).open(&path).unwrap();
            assert!(save(&path, &seal("{\n  \"n\": 3\n}"), current).is_err());
            drop(held);
            assert_eq!(fs::read(previous_path(&path)).unwrap(), seal(ONE), "{current:?}");
            assert_eq!(fs::read(&path).unwrap(), seal(TWO), "{current:?}");
            assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 2, "{current:?}: nothing else is left");
        }
    }

    #[test]
    fn write_atomic_replaces_and_write_new_refuses() {
        let dir = scratch("write");
        let path = dir.join("out.bin");
        write_new(&path, b"first").unwrap();
        assert_eq!(write_new(&path, b"second").unwrap_err().kind(), ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"first");
        write_atomic(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "nothing is left beside it");
        assert!(write_atomic(&dir.join("no/such/dir"), b"x").is_err());
    }

    #[test]
    fn replace_leaves_what_is_beside_the_file() {
        let dir = scratch("replace");
        let path = dir.join("a.txt");
        fs::write(&path, "old").unwrap();
        fs::write(dir.join("a.txt.tmp"), "a file").unwrap();
        fs::create_dir(dir.join("a.txt.tmp-2")).unwrap();
        replace(&path, b"new").unwrap();
        assert_eq!((fs::read(&path).unwrap(), fs::read(dir.join("a.txt.tmp")).unwrap()), (b"new".to_vec(), b"a file".to_vec()));
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3, "something was left behind");
        // The longest name a disk takes leaves no room for `.tmp`.
        let long = dir.join("n".repeat(255));
        for bytes in [b"1", b"2"] {
            replace(&long, bytes).unwrap();
            assert_eq!(fs::read(&long).unwrap(), bytes);
        }
        fs::remove_file(&long).unwrap();
        // And a file that is not there yet.
        replace(&dir.join("b.txt"), b"b").unwrap();
        assert_eq!(fs::read(dir.join("b.txt")).unwrap(), b"b");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_lock_keeps_two_threads_apart() {
        let dir = scratch("lock");
        let (lock, counter) = (dir.join(".lock"), dir.join("n"));
        fs::write(&counter, "0").unwrap();
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..10 {
                        locked(&lock, || {
                            let n: u32 = fs::read_to_string(&counter).unwrap().parse().unwrap();
                            fs::write(&counter, (n + 1).to_string()).map_err(|e| e.to_string())
                        })
                        .unwrap();
                    }
                });
            }
        });
        assert_eq!(fs::read_to_string(&counter).unwrap(), "40");
    }

    #[test]
    fn a_wait_for_a_lock_ends() {
        let lock = scratch("wait").join(".lock");
        let inner = locked(&lock, || {
            assert_eq!(locked_within(&lock, Duration::ZERO, || "ran"), Ok(None));
            let start = Instant::now();
            let inner = locked_within(&lock, Duration::from_millis(80), || "ran");
            assert!(start.elapsed() >= Duration::from_millis(80));
            Ok(inner)
        });
        assert_eq!(inner, Ok(Ok(None)));
        assert_eq!(locked_within(&lock, Duration::ZERO, || "ran"), Ok(Some("ran")));
    }
}
