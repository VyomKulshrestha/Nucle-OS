//! The files of `simulate store`, kept apart from the pool a run works on.
//!
//! The program goes on with a simulated file as with any other: it finds it,
//! copies it and deletes it. The pool never holds one. It may be one that is
//! kept on disk, and then not even a primer pair or a line in the audit log
//! comes from a simulation.
//!
//! A pool can really hold a file that the program also simulates. What a name
//! or a file then stands for is decided here, in [`is_meant`]:
//!
//! - The `DnaFile` a `simulate store` gives is the simulated file, until this run
//!   really stores one of its name.
//! - A name is the simulated file as well, unless this run has really stored
//!   the file: a program that simulates a file and deletes it has not said that
//!   it knows of a real one, which another run may have left.
//! - `retrieve` and `files of` list the pool's own files, and a simulated one
//!   only where there is no real file of its name.

use crate::recovery::{profile_to_hardware, MOST_READS_SIMULATED};
use crate::ast::Profile;
use nucle_synth::noise::SimulationConfig;
use nucle_vfs::file::DnaFile;
use nucle_vfs::syscall::{CodecKind, DeleteResult, NucleOS, WriteResult};
use std::cell::RefCell;
use std::collections::HashSet;

/// What a run has simulated, and what it has done to its pool.
#[derive(Default)]
pub(crate) struct Simulated {
    files: Option<NucleOS>,
    /// The files this run has really stored, by `<pool>/<name>`.
    stored: HashSet<String>,
    /// Whether the run has stored into its pool or deleted from it, or tried.
    pub(crate) changed: bool,
}

thread_local! {
    static OF_RUN: RefCell<Simulated> = RefCell::default();
}

/// What the run on this thread has simulated so far, which starts anew.
pub(crate) fn take() -> Simulated {
    OF_RUN.take()
}

pub(crate) fn set(of: Simulated) {
    OF_RUN.set(of);
}

/// The simulated files of the last `execute_program` on this thread, in a pool
/// of their own. For tests that look into it.
pub fn take_simulated_files() -> Option<NucleOS> {
    take().files
}

/// Runs `look` on the simulated files, if there are any.
fn look<T>(look: impl FnOnce(&mut NucleOS) -> T) -> Option<T> {
    OF_RUN.with_borrow_mut(|of| of.files.as_mut().map(look))
}

pub(crate) fn holds(path: &str) -> bool {
    look(|files| files.catalog.contains_name(path)).unwrap_or(false)
}

/// The simulated files whose names start with `prefix`.
pub(crate) fn files_in(prefix: &str) -> Vec<DnaFile> {
    look(|files| files.catalog.list_prefixed(prefix).into_iter().cloned().collect()).unwrap_or_default()
}

/// The simulated files that are left, by name.
pub(crate) fn names() -> Vec<String> {
    let mut names: Vec<String> = files_in("").into_iter().map(|file| file.filename).collect();
    names.sort();
    names
}

/// Whether `path` stands for the simulated file of that name. `by_file` is for
/// a `DnaFile`, and says whether a `simulate store` gave it.
pub(crate) fn is_meant(path: &str, by_file: Option<bool>, os: &NucleOS) -> bool {
    let stored = OF_RUN.with_borrow(|of| of.stored.contains(path));
    match by_file {
        Some(true) => holds(path) || !stored,
        Some(false) => holds(path) && !os.catalog.contains_name(path),
        None => holds(path) && !stored,
    }
}

/// How the strands of a simulated store are made and read.
pub(crate) struct Channel {
    pub(crate) profile: Profile,
    pub(crate) coverage: usize,
    pub(crate) redundancy: usize,
    pub(crate) codec: CodecKind,
}

/// Writes the file's strands through the noise of its pool's profile and reads
/// them back. Gives back what was written, and a line on how it went.
pub(crate) fn store(path: &str, data: &[u8], channel: &Channel, tags: &[String], os: &NucleOS) -> Result<(WriteResult, String), String> {
    let coverage = channel.coverage.min(MOST_READS_SIMULATED);
    let (result, came_back) = OF_RUN.with_borrow_mut(|of| {
        let files = of.files.get_or_insert_with(|| NucleOS::new(1));
        files.simulate_noise = true;
        files.noise_config = SimulationConfig::realistic(profile_to_hardware(channel.profile), coverage as u32, 42);
        let written = files.dna_write_with_codec(path, data, channel.redundancy, channel.codec);
        files.simulate_noise = false;
        let result = written?;
        files.dna_tag(path, tags.to_vec())?;
        let came_back = match files.dna_read(path) {
            Ok(read) if read == data => "came back".to_string(),
            Ok(_) => "came back with other contents".to_string(),
            Err(why) => format!("did not come back ({why})"),
        };
        Ok::<_, String>((result, came_back))
    })?;
    let kept = if os.catalog.contains_name(path) { "; the pool keeps the file it really holds under that name" } else { "" };
    let reads = if coverage == 1 { "1 read".to_string() } else { format!("{coverage} reads") };
    let asked = if channel.coverage > coverage { format!(" (of the {} asked for: the simulator makes no more)", channel.coverage) } else { String::new() };
    Ok((result, format!("  simulated with {reads} per strand{asked}: '{path}' {came_back}, and no real strand was written{kept}")))
}

/// The bytes of a simulated file, from its noisy strands. If those do not give
/// them, and the pool really holds a file of the same name and contents, from
/// that one.
pub(crate) fn read(path: &str, os: &mut NucleOS) -> Result<Vec<u8>, String> {
    let read = look(|files| files.dna_read(path)).unwrap_or_else(|| Err(format!("file '{path}' not found")));
    let contents = |of: &NucleOS| of.catalog.get_by_name(path).map(|file| (file.size, file.content_hash.clone()));
    if read.is_err() && contents(os).is_some() && contents(os) == look(|files| contents(files)).flatten() {
        return os.dna_read(path);
    }
    read
}

pub(crate) fn delete(path: &str) -> Result<DeleteResult, String> {
    look(|files| files.dna_delete(path)).unwrap_or_else(|| Err(format!("file '{path}' not found")))
}

/// The run stores `path` in its pool, or tries to. A simulated file of the name
/// is over with.
pub(crate) fn really_stored(path: &str) {
    let _ = delete(path);
    OF_RUN.with_borrow_mut(|of| {
        of.stored.insert(path.to_string());
        of.changed = true;
    });
}

/// The run deletes `path` from its pool, or tries to.
pub(crate) fn really_deleted(path: &str) {
    let _ = delete(path);
    OF_RUN.with_borrow_mut(|of| {
        of.stored.remove(path);
        of.changed = true;
    });
}

/// Runs `look` on the pool that holds a simulated file, for how long it keeps.
pub(crate) fn with_files<T>(f: impl FnOnce(&NucleOS) -> T) -> Option<T> {
    look(|files| f(files))
}
