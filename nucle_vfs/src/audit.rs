//! # System-wide audit log
//!
//! An append-only, system-wide "who did what, when" trail — `pool_dir/
//! audit.log`, one JSON line per `dna_write`/`dna_read`/`dna_delete`
//! event, including failed ones. This is a different durability shape
//! from `syscall::NucleOS::persist`'s atomic rewrite of `state.json`:
//! there's no "current state" here to atomically replace, only a
//! sequence of things that happened, so the log is opened in append mode
//! and never rewritten — a crash immediately after a write can at worst
//! leave one trailing malformed line, never corrupt an earlier entry, and
//! the next entry starts a line of its own after it.
//!
//! A change to the pool is only in memory until the pool is saved, so its
//! entry waits for that ([`Trail`]) and says what came of it: saved, with
//! the version of the pool it is in (`saved_as`), or not saved and why.
//!
//! A migration (`migrate::migrate_object`) doesn't get its own event
//! kind: it's implemented as a `dna_read` + versioned `dna_write` against
//! the same filename, and both already append their own events. The old
//! content remains readable as a prior version rather than being deleted.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

const AUDIT_LOG_NAME: &str = "audit.log";

/// One recorded event: an operation attempted against a named file,
/// whether it succeeded, and a short human-readable detail (the success
/// summary or the error message).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEvent {
    pub timestamp: u64,
    pub operation: String,
    pub filename: String,
    pub archive_id: Option<String>,
    pub success: bool,
    pub detail: String,
    /// The version of the pool state a change was saved in. `None` for a
    /// read, for a change that failed or was not saved, and for entries from
    /// before this was recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_as: Option<u64>,
    /// The number of the primer pair that a stored file took.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair: Option<u32>,
}

impl AuditEvent {
    pub fn new(operation: &str, filename: &str, archive_id: Option<String>, success: bool, detail: String) -> Self {
        Self {
            timestamp: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            operation: operation.to_string(),
            filename: filename.to_string(),
            archive_id,
            success,
            detail,
            saved_as: None,
            pair: None,
        }
    }

    /// Whether it says that the pool was changed. Releases up to v0.1.98 log
    /// that before saving, so for one of theirs it may not have come to it.
    pub fn is_change(&self) -> bool {
        self.success && self.operation != "read"
    }
}

/// One open pool's entries on their way to its log.
///
/// While a change waits to be saved, the entries after it wait behind it, so
/// the log keeps the order things happened in. If the pool is dropped with
/// changes still waiting, they are logged as never saved.
#[derive(Debug)]
pub struct Trail {
    pool_dir: PathBuf,
    waiting: Vec<Waiting>,
}

#[derive(Debug)]
struct Waiting {
    event: AuditEvent,
    /// Whether it changed the pool, and so has to be saved to be true.
    changes: bool,
}

impl Trail {
    pub fn new(pool_dir: &Path) -> Self {
        Self { pool_dir: pool_dir.to_path_buf(), waiting: Vec::new() }
    }

    /// Logs `event` now, or when the changes before it are saved.
    pub fn record(&mut self, event: AuditEvent, changes: bool) {
        self.waiting.push(Waiting { event, changes });
        if !self.waiting.iter().any(|w| w.changes) {
            let _ = self.write(|event, _| event);
        }
    }

    /// Everything waiting is in the pool state of this version. If a change among it
    /// cannot be logged, this gives what to say of that: the log is what later
    /// commands go by when they look for files that were lost.
    pub fn saved(&mut self, version: u64) -> Option<String> {
        let changes: Vec<AuditEvent> = self.waiting.iter().filter(|w| w.changes).map(|w| w.event.clone()).collect();
        let why = self.write(|event, changes| AuditEvent { saved_as: changes.then_some(version), ..event }).err()?;
        if changes.is_empty() {
            return None;
        }
        let mut said = format!("The audit log could not be written: {why}. What this command did is saved, and the log does not have it.");
        for event in &changes {
            let name = &event.filename;
            let argument = if name.contains(char::is_whitespace) { format!("\"{name}\"") } else { name.clone() };
            let will_say = format!("ater commands will say that '{name}' is not there any more, as if it had been lost. Once the log can be written again, `nucle delete {argument} --confirm` settles that.");
            match (event.operation.as_str(), renamed_to(event)) {
                ("delete", _) => said += &format!(" L{will_say}"),
                (_, Some(to)) => said += &format!(" If '{to}' is deleted, l{will_say}"),
                _ => {}
            }
        }
        Some(said)
    }

    /// The pool could not be saved, so the changes waiting did not happen as
    /// far as anyone else can see.
    pub fn not_saved(&mut self, why: &str) {
        let _ = self.write(|event, changes| {
            if !changes {
                return event;
            }
            let detail = format!("not saved: {why} ({})", event.detail);
            AuditEvent { success: false, detail, ..event }
        });
    }

    fn write(&mut self, as_logged: impl Fn(AuditEvent, bool) -> AuditEvent) -> Result<(), String> {
        let events: Vec<AuditEvent> = self.waiting.drain(..).map(|w| as_logged(w.event, w.changes)).collect();
        append_all(&self.pool_dir, &events)
    }
}

impl Drop for Trail {
    fn drop(&mut self) {
        if !self.waiting.is_empty() {
            self.not_saved("the pool was closed first");
        }
    }
}

/// Appends `event` as one JSON line to `pool_dir/audit.log`, creating the
/// file (and `pool_dir` itself) if this is the first event ever logged there.
pub fn append(pool_dir: &Path, event: &AuditEvent) -> Result<(), String> {
    append_all(pool_dir, std::slice::from_ref(event))
}

/// Appends `events` in order and flushes them to the disk.
pub fn append_all(pool_dir: &Path, events: &[AuditEvent]) -> Result<(), String> {
    if events.is_empty() {
        return Ok(());
    }
    std::fs::create_dir_all(pool_dir)
        .map_err(|e| format!("failed to create pool directory '{}': {}", pool_dir.display(), e))?;

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open(pool_dir.join(AUDIT_LOG_NAME))
        .map_err(|e| format!("failed to open audit log at '{}': {}", pool_dir.display(), e))?;

    let mut lines = String::new();
    if ends_mid_line(&mut file).unwrap_or(false) {
        lines.push('\n');
    }
    for event in events {
        lines.push_str(&serde_json::to_string(event).map_err(|e| format!("failed to serialize audit event: {}", e))?);
        lines.push('\n');
    }
    file.write_all(lines.as_bytes())
        .and_then(|()| file.sync_data())
        .map_err(|e| format!("failed to append to audit log at '{}': {}", pool_dir.display(), e))
}

/// Whether a crash cut the log's last line short.
fn ends_mid_line(file: &mut std::fs::File) -> std::io::Result<bool> {
    if file.seek(SeekFrom::End(0))? == 0 {
        return Ok(false);
    }
    file.seek(SeekFrom::End(-1))?;
    let mut last = [0];
    file.read_exact(&mut last)?;
    Ok(last != *b"\n")
}

/// The changes `events` has that are not in the pool as it was saved as
/// `version`, oldest first: what is gone when that is all there is left.
///
/// An entry with the version it was saved in settles itself. Releases up to
/// v0.1.98 log changes without one, so for those the place in the log counts,
/// and what the pool `shows`. One before the last entry of this version or an
/// earlier one is in the pool. One after it can be as well, because an older
/// release may have made the very save this is. So it is gone only if the
/// pool does not show it, and no later delete explains that.
pub fn changes_after(events: &[AuditEvent], version: u64, shows: impl Fn(&AuditEvent) -> bool) -> Vec<&AuditEvent> {
    let events = after(events, version);
    // A write that a later delete undid.
    let undone = |i: usize| {
        let deletes = |e: &AuditEvent| e.is_change() && e.operation == "delete" && e.filename == events[i].filename;
        events[i].operation == "write" && events[i..].iter().any(deletes)
    };
    (0..events.len())
        .filter(|&i| events[i].is_change())
        .filter(|&i| match events[i].saved_as {
            Some(saved_as) => saved_as > version,
            None => !shows(&events[i]) && !undone(i),
        })
        .map(|i| &events[i])
        .collect()
}

/// The entries after the last one that is in the pool as it was saved as
/// `version`; all of them if none says so.
fn after(events: &[AuditEvent], version: u64) -> &[AuditEvent] {
    let since = events.iter().rposition(|e| e.saved_as.is_some_and(|v| v <= version)).map_or(0, |last| last + 1);
    &events[since..]
}

/// The new name in "renamed to 'b.txt' with 2 version(s)".
fn renamed_to(event: &AuditEvent) -> Option<&str> {
    let rest = event.detail.strip_prefix("renamed to '").filter(|_| event.operation == "rename")?;
    rest.rsplit_once("' with ").map(|(to, _)| to)
}

/// Whether the log says of this file that a damaged state took it, and nothing
/// after that.
pub(crate) fn is_missed(events: &[AuditEvent], filename: &str) -> bool {
    let is_of_it = |e: &&AuditEvent| e.filename == filename && (e.is_change() || e.operation == MISSED);
    events.iter().rev().find(is_of_it).is_some_and(|e| e.operation == MISSED)
}

/// What an entry is called that says that a file is missed: something newer was
/// stored under the name, and lost with a damaged state. It is no change.
const MISSED: &str = "missed";

/// The entry for a file that is missed since the pool was saved as `version`, with
/// the archive ID that was lost if the log has it.
pub(crate) fn missed(events: &[AuditEvent], filename: &str, version: u64) -> AuditEvent {
    let is_of_content = |e: &&AuditEvent| e.is_change() && !["delete", "rename"].contains(&e.operation.as_str());
    let id = events.iter().rev().filter(is_of_content).find(|e| e.filename == filename).and_then(|e| e.archive_id.clone());
    let detail = "the pool goes on from an older copy of its state, and what was stored last under this name is not in it".to_string();
    AuditEvent { saved_as: Some(version), ..AuditEvent::new(MISSED, filename, id, false, detail) }
}

/// Whether the log has got as far as the save of this version.
pub(crate) fn has_save(events: &[AuditEvent], version: u64) -> bool {
    events.iter().any(|e| e.saved_as.is_some_and(|v| v >= version))
}

/// The stores among `events`: each took a primer pair.
fn stores(events: &[AuditEvent]) -> impl Iterator<Item = &AuditEvent> {
    events.iter().filter(|e| e.is_change() && ["write", "extend-fountain"].contains(&e.operation.as_str()))
}

/// The most primer pairs that can have been given out since the pool was saved as
/// `version`, besides those that the log names ([`pairs_taken`]): one for each file or
/// version stored that it has no pair of. Some of those can be in the pool already,
/// and leaving out a pair too many does no harm.
pub fn pairs_taken_after(events: &[AuditEvent], version: u64) -> usize {
    stores(after(events, version)).filter(|e| e.pair.is_none()).count()
}

/// How many pairs had been given out or passed over by the end of `events`, as far as
/// they say: one for each file or version that was stored, and all up to the last.
pub fn pairs_taken(events: &[AuditEvent]) -> usize {
    let last = stores(events).filter_map(|e| e.pair).max().map_or(0, |last| last as usize + 1);
    stores(events).count().max(last)
}

/// The files whose newest content the pool does not have, though the log has it as
/// saved by `version` and as neither replaced nor deleted since. That is so when
/// the pool's state was damaged and an older copy of it was opened. `has` says
/// whether the pool holds an archive ID.
///
/// Releases up to v0.1.98 log a change before it is saved, so what theirs say of a
/// file is no ground for missing it. What was found missing when a damaged state was
/// opened has an entry of its own.
pub fn lost_writes(events: &[AuditEvent], version: u64, has: impl Fn(&str) -> bool) -> Vec<String> {
    let mut newest: BTreeMap<&str, &str> = BTreeMap::new();
    for event in events.iter().filter(|event| event.is_change() || event.operation == MISSED) {
        let before = newest.remove(event.filename.as_str());
        match (event.operation.as_str(), event.archive_id.as_deref(), event.saved_as) {
            ("delete", ..) => {}
            ("rename", ..) => newest.extend(renamed_to(event).zip(before)),
            (MISSED, id, Some(saved_as)) if saved_as <= version => drop(newest.insert(&event.filename, id.unwrap_or_default())),
            (_, Some(id), Some(saved_as)) if saved_as <= version => drop(newest.insert(&event.filename, id)),
            _ => {}
        }
    }
    newest.into_iter().filter(|(_, id)| !has(id)).map(|(name, _)| name.to_string()).collect()
}

/// Reads every event logged for `pool_dir`, oldest first, skipping any
/// line that doesn't parse (e.g. a truncated trailing line left by a crash
/// mid-append) rather than failing the whole read over it.
pub fn read_events(pool_dir: &Path) -> Result<Vec<AuditEvent>, String> {
    let path = pool_dir.join(AUDIT_LOG_NAME);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(format!("failed to read audit log at '{}': {}", path.display(), e)),
    };
    Ok(bytes.split(|&b| b == b'\n').filter_map(|line| serde_json::from_slice(line).ok()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("nucle_vfs_audit_test_{}_{}", name, std::process::id()))
    }

    #[test]
    fn reading_a_log_that_does_not_exist_yet_returns_empty_not_an_error() {
        let dir = scratch_dir("missing");
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(read_events(&dir).unwrap().len(), 0);
    }

    #[test]
    fn appended_events_are_read_back_in_order() {
        let dir = scratch_dir("roundtrip");
        let _ = std::fs::remove_dir_all(&dir);

        append(&dir, &AuditEvent::new("write", "a.txt", Some("archive-1".into()), true, "ok".into())).unwrap();
        append(&dir, &AuditEvent::new("delete", "a.txt", Some("archive-1".into()), true, "removed".into())).unwrap();
        append(&dir, &AuditEvent::new("read", "b.txt", None, false, "file 'b.txt' not found".into())).unwrap();

        let events = read_events(&dir).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].operation, "write");
        assert_eq!(events[1].operation, "delete");
        assert_eq!(events[2].operation, "read");
        assert!(!events[2].success);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_trailing_malformed_line_is_skipped_not_fatal() {
        let dir = scratch_dir("malformed");
        let _ = std::fs::remove_dir_all(&dir);

        append(&dir, &AuditEvent::new("write", "a.txt", Some("archive-1".into()), true, "ok".into())).unwrap();

        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(dir.join(AUDIT_LOG_NAME))
            .unwrap();
        writeln!(file, "{{\"timestamp\":1,\"operation\":\"write\"").unwrap(); // truncated JSON

        let events = read_events(&dir).unwrap();
        assert_eq!(events.len(), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
