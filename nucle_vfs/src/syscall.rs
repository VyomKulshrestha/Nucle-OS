//! # Syscall-Style API — `dna_write()`, `dna_read()`, `dna_stat()`
//!
//! The top-level API that ties **every** layer together:
//!
//! ```text
//! dna_write(name, data, redundancy)
//!   → Codec encode → RS ECC parity → Primer tag → Pool store
//!
//! dna_read(name)
//!   → Catalog lookup → CRISPR retrieve → Primer untag
//!   → RS ECC decode → Codec decode → data
//!
//! dna_stat()  → Pool stats, file listing, health metrics
//! dna_delete() → Remove from Pool + Catalog + Search
//! ```
//!
//! Full stack: VFS → Index → ECC → Codec → Synth

use crate::pool::{DnaPool, PoolEntry};
use crate::file::{DnaFile, StorageManifest, SimulationAssumptions};
use crate::catalog::Catalog;
use crate::state::{PersistedState, StateToSave};
use crate::droplet_plan::PIECE;
use crate::restore::{PoolReads, StrandReads};
use nucle_codec::base::{DnaCodec, DnaError, DnaStrand, StrandCollection};
use nucle_codec::bootstrap::{codec_id, FileEntry};
use nucle_codec::fountain::{FountainCodec, FountainConfig};
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use nucle_codec::screened::{outside_practice, ScreenedTernary, ScreenedYinYang};
use nucle_codec::yinyang::{YinYangCodec, YinYangConfig};
use nucle_ecc::hedges_strands::{hedges_codec, hedges_codec_for, hedges_correct_rows, hedges_decode_rows, hedges_parity_strands, hedges_rows};
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig};
use nucle_ecc::parallel::parallel_map;
use nucle_ecc::realdata::edit_distance;
use nucle_ecc::pipeline::{
    pack_bases, retry_decode_within, Place, vote_groups_of_lengths, ObservedErrors, Recovered, RecoveryManifest, RetryLimit, Slot, StrandLayout, RETRY_WORK,
};
use nucle_index::primer::{PrimerLibrary, PrimerPair};
use nucle_index::crispr_sim::{CrisprSimulator, CrisprConfig};
use nucle_index::search::{SearchEngine, FileMeta, SearchResult};
use nucle_synth::noise::{Channel, NoiseEngine, SimulationConfig};
use nucle_synth::planning::{share_without_a_read, unread_share, ParityPlan, StrandOutcomes, StrandTrial, DEFAULT_LOSS_SAMPLES};
use nucle_synth::strand::SynthStrand;
use crate::screened::Screened;
use serde::{Serialize, Deserialize};
use sha2::{Sha256, Digest};
use std::borrow::Cow;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

// ---------------------------------------------------------------------------
// CodecKind — which binary <-> DNA codec a write/read pass uses
// ---------------------------------------------------------------------------

/// Selects which [`DnaCodec`] implementation `dna_write_with_codec` uses.
///
/// `dna_read` doesn't take one of these: it recovers the codec a file was
/// written with from the name stored on its [`DnaFile`] record, so encoding
/// choice is a write-time decision only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecKind {
    Ternary,
    Fountain,
    YinYang,
    /// HEDGES (Press et al. 2020): decodes each read on its own, indels
    /// included, so `dna_read` repairs HEDGES strands read by read before
    /// falling back to consensus.
    Hedges,
    /// Yin-Yang strands within the vendors' limits whatever the file holds
    /// ([`nucle_codec::screened`]).
    YinYangScreened,
    /// Ternary strands with parity strands within the vendors' limits.
    TernaryScreened,
}

impl CodecKind {
    pub const ALL: [Self; 6] = [Self::Ternary, Self::Fountain, Self::YinYang, Self::Hedges, Self::YinYangScreened, Self::TernaryScreened];

    /// The codec to order a file in that a program stored in this one: the same
    /// layout in strands a vendor can make, where there is one.
    pub fn to_order(self) -> Self {
        match self {
            Self::YinYang => Self::YinYangScreened,
            Self::Ternary => Self::TernaryScreened,
            other => other,
        }
    }
}

/// The codecs [`CodecKind::from_codec_name`] takes, for messages about one it
/// does not.
pub const CODECS: &str = "ternary, fountain, yin-yang, or hedges, or yin-yang-screened or ternary-screened, whose strands a vendor can make whatever the file holds";

impl CodecKind {
    /// The codec for a file of `size` bytes with `parity` strands of it per
    /// stripe, which decide how wide HEDGES numbers its strands. They will
    /// stand between the primers of `pair`.
    fn to_boxed(self, fountain_config: Option<FountainConfig>, size: usize, parity: usize, pair: &PrimerPair) -> Box<dyn DnaCodec> {
        match self {
            Self::Ternary => Box::new(TernaryCodec::new(TernaryConfig::no_overlap())),
            Self::Fountain => Box::new(FountainCodec::new(
                fountain_config.unwrap_or_default(),
            )),
            Self::YinYang => Box::new(YinYangCodec::new(YinYangConfig::default())),
            Self::Hedges => Box::new(hedges_codec(size, parity)),
            Self::YinYangScreened => Box::new(ScreenedYinYang::between(&pair.forward, &pair.reverse.reverse_complement())),
            Self::TernaryScreened => Box::new(ScreenedTernary::between(&pair.forward, &pair.reverse.reverse_complement())),
        }
    }

    /// Parse either a codec's canonical persisted name (reported by
    /// [`DnaCodec::name`]) or a user-facing CLI alias.
    pub fn from_codec_name(name: &str) -> Option<Self> {
        match name {
            "ternary" | "ternary-rotating-cipher" => Some(Self::Ternary),
            "fountain" | "dna-fountain" => Some(Self::Fountain),
            "yin-yang" | "yinyang" => Some(Self::YinYang),
            "hedges" => Some(Self::Hedges),
            "yin-yang-screened" => Some(Self::YinYangScreened),
            "ternary-screened" => Some(Self::TernaryScreened),
            _ => None,
        }
    }
}

/// Droplets a stored Fountain file can lose, whichever they are, and still
/// decode from the rest without Reed-Solomon parity. The encoder checks the
/// droplets it chose and adds more until this holds
/// ([`FountainCodec::encode_between`]).
pub const FOUNTAIN_LOSSES_SURVIVED: usize = 2;

/// The data strands `codec` writes a file as, before `pair` tags them: at
/// least `at_least` of them for Fountain, whose droplet count is open. Only
/// Fountain has a `fountain_config`.
///
/// Fountain screens droplet cores itself. Pool storage also screens the
/// final primer-tagged molecule, including both boundaries, because that is
/// the sequence that would be sent to synthesis.
pub(crate) fn encode_for_pool(
    data: &[u8],
    codec: &dyn DnaCodec,
    fountain_config: Option<&FountainConfig>,
    at_least: usize,
    pair: &PrimerPair,
) -> Result<StrandCollection, NotEncoded> {
    match fountain_config {
        Some(config) => {
            FountainCodec::new(config.clone()).encode_between(&pair.forward, &pair.reverse.reverse_complement(), data, at_least, FOUNTAIN_LOSSES_SURVIVED)
        }
        None => codec.encode(data),
    }
    .map_err(|e| {
        let why = format!("encoding failed: {e}");
        if matches!(e, DnaError::TooFewWithinLimits(_)) { NotEncoded::WithThisPair(why) } else { NotEncoded::AtAll(why) }
    })
}

/// Why a file was not encoded.
#[derive(Debug)]
pub(crate) enum NotEncoded {
    /// Its strands do not go with the bases of the primer pair.
    WithThisPair(String),
    AtAll(String),
}

impl From<NotEncoded> for String {
    fn from(why: NotEncoded) -> Self {
        match why {
            NotEncoded::WithThisPair(why) | NotEncoded::AtAll(why) => why,
        }
    }
}

/// A file's data strands, and the primer pair they are for.
struct Encoded {
    /// The pair's number.
    number: usize,
    pair: PrimerPair,
    codec: Box<dyn DnaCodec>,
    strands: Vec<DnaStrand>,
    /// The numbers of pairs that did not suit the file.
    passed_over: Vec<usize>,
}

/// New primer pairs to try for a file. Of 200 pairs two do not suit a small Fountain
/// file.
const PAIRS_TRIED: usize = 32;

/// Reads a file's tagged strands back as [`NucleOS::dna_read`] would with
/// none lost and none damaged, and refuses the write if they do not give
/// `data`. Whatever goes wrong between encoding and storing, a write that
/// succeeds is one whose strands hold the file.
fn check_strands_hold(data: &[u8], tagged: &[DnaStrand], pair: &PrimerPair, codec: &dyn DnaCodec) -> Result<(), String> {
    let refused = |why: String| Err(format!("nothing was stored: the {} strands do not read back as the file ({why})", codec.name()));
    let Some(strands) = parallel_map(tagged, |s| pair.untag_strand(s)).into_iter().collect::<Option<Vec<DnaStrand>>>() else {
        return refused("a strand's primers were not found".into());
    };
    match codec.decode(&StrandCollection::from_strands(strands, data.len())) {
        Ok(back) if back == data => Ok(()),
        Ok(back) => refused(format!("{} of {} bytes came back, not all of them right", back.len(), data.len())),
        Err(e) => refused(e.to_string()),
    }
}

/// The reads `noise_config` gives of `strands`, each with the number of the
/// strand it is of. If `raw`, they are as a sequencer gives them
/// ([`NoiseEngine::sequence`]), and the number, which no sequencer says, is
/// there for measuring. Copies the older channel lost (`!is_intact`) carry no
/// information and are left out.
pub(crate) fn simulated_reads(noise_config: &SimulationConfig, raw: bool, strands: &[DnaStrand]) -> Vec<SynthStrand> {
    let collection = StrandCollection::from_strands(strands.to_vec(), 0);
    let engine = NoiseEngine::new(noise_config.clone());
    let result = if raw { engine.sequence(&collection) } else { engine.simulate(&collection) };
    result.pool.strands.into_iter().filter(|s| s.is_intact && !s.is_truncated).collect()
}

/// A file as an archive header lists it.
fn file_entry(f: &DnaFile) -> FileEntry {
    let mut hash_prefix = [0u8; 4];
    for (slot, b) in hash_prefix.iter_mut().zip(&f.content_hash) {
        *slot = *b;
    }
    FileEntry {
        name: f.filename.clone(),
        codec: codec_id(&f.codec),
        size: u32::try_from(f.size).unwrap_or(u32::MAX),
        version: f.version,
        data_strands: u32::try_from(f.data_strand_count).unwrap_or(u32::MAX),
        parity_strands: u32::try_from(f.parity_strand_count).unwrap_or(u32::MAX),
        hash_prefix,
        primer: f.primer_number(),
        rs_parity: Some(f.rs_parity_per_stripe.min(u8::MAX as usize) as u8),
    }
}

/// A way to tell which strand each read of a file is of.
#[derive(Clone, Copy, PartialEq)]
enum Way {
    /// By the number the pool has beside it.
    ByLabel,
    /// By the first bases alone ([`PoolReads::by_start`]).
    ByStart,
    /// In every way `nucle restore` has ([`PoolReads::rebuilt`]).
    Rebuilt,
}

/// What came of reading a file one way.
struct Attempt {
    decoded: Result<Vec<u8>, String>,
    recovery_manifest: RecoveryManifest,
    /// The stripes that failed and the retries made.
    said: String,
}

/// Reads a [`observed_error_rate`] compares, at most.
const READS_COMPARED: usize = 2_000;

/// Errors per base of a file's reads: the substitutions, insertions and
/// deletions between each read and the strand it is of, over the bases of
/// those strands. Of a file with many reads, evenly spaced ones are compared.
fn observed_error_rate(reads: &[(usize, &DnaStrand)], strands: &[Option<&DnaStrand>]) -> f64 {
    let pairs: Vec<(&DnaStrand, &DnaStrand)> = reads.iter().filter_map(|&(i, read)| Some((read, strands[i]?))).collect();
    let compared: Vec<(&DnaStrand, &DnaStrand)> = pairs.iter().step_by(pairs.len().div_ceil(READS_COMPARED).max(1)).copied().collect();
    let edits: usize = parallel_map(&compared, |(read, strand)| edit_distance(read.bases(), strand.bases())).iter().sum();
    let bases: usize = compared.iter().map(|(_, strand)| strand.len()).sum();
    if bases == 0 { 0.0 } else { edits as f64 / bases as f64 }
}

/// One read of each of `strands` strands, not always the first: those that
/// were told by their number alone have none wrong there.
fn one_read_of_each<'a>(reads: &[(usize, &'a DnaStrand)], strands: usize) -> Vec<Option<&'a DnaStrand>> {
    let mut count = vec![0usize; strands];
    reads.iter().for_each(|&(i, _)| count[i] += 1);
    let mut chosen = vec![None; strands];
    let mut seen = vec![0usize; strands];
    for &(i, read) in reads {
        if seen[i] == i % count[i] {
            chosen[i] = Some(read);
        }
        seen[i] += 1;
    }
    chosen
}

/// Bases of a data strand per Reed-Solomon symbol in files written now
/// (see `DnaFile::rs_bases_per_symbol`).
const RS_BASES_PER_SYMBOL: usize = 4;

/// Strands [`NucleOS::plan_parity`] sends through the decoder, as whole
/// noisy copies of the file, to see how often a strand that was read still
/// comes back missing or wrong.
pub(crate) const PLAN_DECODE_SAMPLES: usize = 512;

/// Parity strands for each stripe that take part where they are written in
/// another way than the data.
const PLAN_PARITY_SAMPLED: usize = 16;

// ---------------------------------------------------------------------------
// Durable persistence — see NucleOS::open/persist
// ---------------------------------------------------------------------------

/// Filename a pool's durable state is written under, inside its pool
/// directory (see [`NucleOS::open`]/[`NucleOS::persist`]).
pub const STATE_FILE_NAME: &str = "state.json";

/// Advisory lock file `persist()` holds for its check-then-write sequence.
/// The optimistic version check alone has a real TOCTOU race: two
/// processes can both observe "no conflict" before either one's write
/// reaches disk, and the second `rename()` would then silently clobber the
/// first's already-persisted state (confirmed empirically -- a real,
/// if rare, race in this project's own concurrency test before this lock
/// was added). The lock doesn't replace the version check; it just makes
/// check-then-write atomic with respect to any other process's persist().
pub(crate) const LOCK_FILE_NAME: &str = ".lock";

/// Runs `f` under the pool's lock, or straight away if this process already
/// holds it (see [`crate::update`]).
pub(crate) fn under_lock<T>(pool_dir: &std::path::Path, held: bool, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if held { f() } else { nucle_durable::locked(&pool_dir.join(LOCK_FILE_NAME), f) }
}

/// How long to wait for what a process has saved and not logged while it goes on
/// having the pool.
const LOG_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The audit log, read after the pool as it was saved as `version`, with the
/// changes of that save in it. They are logged after it, by the process that has
/// the lock, so a log that lacks them is read again when that has given it back.
/// If they are not there then, they never will be: the process was killed, or the
/// disk was full.
fn log_of_save(pool_dir: &std::path::Path, version: u64) -> Vec<crate::audit::AuditEvent> {
    let lock = pool_dir.join(LOCK_FILE_NAME);
    let start = std::time::Instant::now();
    loop {
        // Asked before the log is read. A pool that cannot be locked can be saved
        // by someone else all the same.
        let is_free = !lock.exists() || matches!(nucle_durable::locked_within(&lock, std::time::Duration::ZERO, || ()), Ok(Some(())));
        let events = crate::audit::read_events(pool_dir).unwrap_or_default();
        if is_free || crate::audit::has_save(&events, version) || start.elapsed() >= LOG_WAIT {
            return events;
        }
        std::thread::sleep(std::time::Duration::from_millis(15));
    }
}

/// Droplets of a Fountain file for each of its segments that can be of use, and how
/// many the smallest file can have.
const DROPLETS_OF_USE: usize = 16;
const LEAST_MOST_DROPLETS: usize = 1_024;

pub(crate) const MIN_PRIMER_CAPACITY: usize = 10;
pub(crate) const PRIMER_LENGTH: usize = 20;
pub(crate) const PRIMER_SEED: u64 = 42;
/// Pairs of files that are gone again which opening a pool makes all the same.
const GIVEN_OUT_AND_NOT_IN_USE: usize = 64;
/// Primer pairs a pool can give out. Generating this many takes minutes, and
/// the time grows with their square. No pool or header has more.
pub const MOST_PRIMER_PAIRS: usize = 1 << 16;

/// Reads and parses `pool_dir/state.json`, or the copy from the save before
/// it when that file is missing or damaged, or `None` if there is neither (a
/// brand-new pool). If `dek` is `Some`, the bytes have to decrypt with it, or be
/// a state in plain text that `encrypt-pool` or `decrypt-pool` was at work on
/// when it was cut off, which the key file says (see [`crate::crypto`]).
fn read_persisted_state(
    pool_dir: &std::path::Path,
    dek: Option<&crate::crypto::Dek>,
) -> Result<Option<nucle_durable::Loaded<(PersistedState, String)>>, String> {
    read_state_with(pool_dir, dek, crate::state::read)
}

/// Tells one saved state from every other, by its checksum or its nonce, or all of
/// it if it has neither.
fn identity(state: &[u8]) -> String {
    let start = nucle_durable::is_sealed(state) || !state.starts_with(b"{");
    nucle_durable::fingerprint(if start { &state[..state.len().min(128)] } else { state })
}

/// [`read_persisted_state`], with another reader of its contents. Gives the
/// file's [`identity`] too.
fn read_state_with<T>(
    pool_dir: &std::path::Path,
    dek: Option<&crate::crypto::Dek>,
    read: impl Fn(&[u8]) -> Result<T, nucle_durable::Unusable>,
) -> Result<Option<nucle_durable::Loaded<(T, String)>>, String> {
    let read = |raw: &[u8], contents: &[u8]| Ok((read(contents)?, identity(raw)));
    nucle_durable::load_rewritten(&pool_dir.join(STATE_FILE_NAME), crate::state::rewrite, |raw| {
        let Some(dek) = dek else { return read(raw, raw) };
        match crate::crypto::decrypt_bytes(dek, raw) {
            // What decrypts is what was encrypted.
            Ok(opened) => read(raw, &opened).map_err(nucle_durable::Unusable::in_a_whole_file),
            Err(_) if crate::crypto::is_allowed_plain(pool_dir, dek, raw) => read(raw, raw),
            Err(_) if crate::crypto::is_plain_state(raw) => Err(nucle_durable::Unusable::Foreign(NOT_THE_POOLS.to_string())),
            Err(_) => Err("it does not decrypt with the pool's key".to_string().into()),
        }
    })
    .map_err(|e| format!("failed to read the pool's state: {e}"))
}

/// Why a state in plain text is not read in an encrypted pool.
const NOT_THE_POOLS: &str = "it is not encrypted, and the pool is, so it was not written with the pool's key. If you do not know where it is from, move it away: the copy of \
     the save before is opened then, if that is encrypted. If you know that `encrypt-pool` or `decrypt-pool` of a release up to v0.1.98 was cut off here, \
     `nucle encrypt-pool --finish` takes it for the pool's state";

/// The IDs of each file's versions in the pool as it is now, saved or being
/// saved by whoever has the lock.
pub(crate) fn ids_on_disk(pool_dir: &std::path::Path, passphrase: Option<&str>) -> Result<std::collections::BTreeMap<String, Vec<String>>, String> {
    let dek = match passphrase {
        Some(passphrase) if crate::crypto::is_encrypted(pool_dir) => Some(crate::crypto::unlock_key_file(pool_dir, passphrase)?),
        _ => None,
    };
    Ok(read_persisted_state(pool_dir, dek.as_ref())?.map(|loaded| loaded.value.0.catalog.ids()).unwrap_or_default())
}

/// The message for a pool whose state file was not simply opened. For one
/// opened from the copy of a save before, it says what the audit log has as
/// changed since. That is the least there is: the log can lack an entry. Also
/// which files are older than they were.
fn recovery_message(pool_dir: &std::path::Path, events: &[crate::audit::AuditEvent], problem: &nucle_durable::Problem, state: &PersistedState) -> (String, Older) {
    let why = match problem {
        nucle_durable::Problem::Previous(why) => why,
        nucle_durable::Problem::Unverified(why) => {
            let message = format!(
                "{why}. There is no good copy of it, so the pool was opened as it is (version {}, {} files). `nucle scan` shows which files can still be read.",
                state.version,
                state.catalog.len()
            );
            return (message, Older::These(Vec::new()));
        }
    };
    // A delete or a rename leaves nothing under the name; a write leaves the
    // file with its archive ID.
    let shows = |event: &crate::audit::AuditEvent| {
        let mut versions = state.catalog.get_by_name(&event.filename).into_iter().chain(state.catalog.history(&event.filename));
        match event.operation.as_str() {
            "delete" | "rename" => versions.next().is_none(),
            _ => versions.any(|file| file.manifest.as_ref().map(|m| &m.archive_id) == event.archive_id.as_ref()),
        }
    };
    let changes = crate::audit::changes_after(events, state.version, shows);
    // The log itself says what became of those with a version (`lost_writes`).
    let written = changes.iter().filter(|event| event.saved_as.is_none() && !["delete", "rename"].contains(&event.operation.as_str()));
    let older = if changes.is_empty() && !events.iter().any(|event| event.saved_as.is_some()) { Older::Any } else { Older::These(written.map(|event| event.filename.clone()).collect()) };
    let lost: Vec<String> = changes.into_iter().map(|e| format!("{} '{}'", e.operation, e.filename)).collect();
    let lost = if lost.is_empty() && events.iter().any(|event| event.saved_as.is_some()) {
        // After a delete, for one, the copy is of the same save.
        "By the audit log no file was stored, renamed or deleted after that save, so no file is missing. A limit set since with `nucle capacity`, or what reading files had noted, can be."
            .to_string()
    } else if lost.is_empty() {
        "If anything was saved since, it is lost; the audit log does not say.".to_string()
    } else {
        format!("Lost with it, by the audit log, at least: {}.", lost.join(", "))
    };
    let message = format!(
        "{why}. The pool was opened from the copy of an earlier save (version {}, {} files). {lost} The next save keeps the damaged file as '{}'.",
        state.version,
        state.catalog.len(),
        nucle_durable::next_damaged_path(&pool_dir.join(STATE_FILE_NAME)).file_name().unwrap_or_default().to_string_lossy()
    );
    (message, older)
}

/// Files whose content was stored after what the pool has of them, or that it
/// has nothing of.
#[derive(Debug, Clone)]
enum Older {
    These(Vec<String>),
    /// An older copy of the state was opened, and nothing says what came after.
    Any,
}

/// What to say about a directory with no pool state in it that is not a new
/// pool either: its audit log has changes that were made.
fn state_is_gone(pool_dir: &std::path::Path) -> Option<String> {
    let events = crate::audit::read_events(pool_dir).unwrap_or_default();
    let changes: Vec<_> = events.iter().filter(|e| e.is_change()).collect();
    let last = changes.last()?;
    let state = pool_dir.join(STATE_FILE_NAME);
    Some(format!(
        "its state is gone: '{}' and '{}' are both missing, and its audit log has {} changes, the last of them {} '{}'. Put the files back from \
         a backup. To start an empty pool here, move 'audit.log' out of the directory first",
        state.display(),
        nucle_durable::previous_path(&state).display(),
        changes.len(),
        last.operation,
        last.filename
    ))
}

/// A version for the first save after some were lost, above any they had. An
/// older release logs its saves without their versions, so what it used is
/// not known; but a pool is not saved more than once a second from 1970 on.
fn version_after_lost_saves(pool_dir: &std::path::Path, version: u64) -> u64 {
    let logged = crate::audit::read_events(pool_dir).unwrap_or_default().iter().filter_map(|e| e.saved_as).max().unwrap_or(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    version.max(logged).saturating_add(1).max(now)
}

fn remove_all(files: &[std::path::PathBuf]) -> Result<(), String> {
    files.iter().try_for_each(|path| match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("'{}' could not be removed: {e}", path.display())),
        _ => Ok(()),
    })
}

/// What beside a state that was just saved is not the same state, and so can
/// have files that this one no longer has.
fn still_with_deleted(state: &std::path::Path) -> Vec<std::path::PathBuf> {
    let saved = std::fs::read(state).ok();
    let copy = [nucle_durable::previous_path(state)].into_iter().filter(|path| path.exists() && std::fs::read(path).ok() != saved);
    copy.chain(nucle_durable::leftovers(state)).collect()
}

/// What becomes of the state a save replaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Previous {
    /// It is kept to go back to.
    Keep,
    /// The new state is written there too, because files were deleted, and the
    /// old one still has their strands.
    WithoutDeleted,
    /// The new state is written there too. When encryption is turned on the
    /// old state would stay behind in plain text, and when it is turned off
    /// under a key that is about to be removed.
    Rewrite,
}

// ---------------------------------------------------------------------------
// NucleOS — the unified DNA storage OS
// ---------------------------------------------------------------------------

/// The main DNA storage operating system.
///
/// Integrates all 6 layers:
/// 1. **Codec** — binary ↔ DNA encoding (ternary rotating cipher)
/// 2. **Synth** — synthesis/sequencing noise simulation
/// 3. **ECC** — Reed-Solomon strand-level erasure recovery
/// 4. **Index** — primer addressing + CRISPR retrieval + vector search
/// 5. **VFS** — pool, catalog, file metadata
/// 6. **Agent** — natural-language operation planning
pub struct NucleOS {
    /// DNA strand storage pool.
    pub pool: DnaPool,
    /// File metadata catalog.
    pub catalog: Catalog,
    /// Primer library for file addressing.
    pub primers: PrimerLibrary,
    /// Search engine for metadata-similarity file lookup.
    pub search: SearchEngine,
    /// CRISPR simulator for selective retrieval.
    crispr: CrisprSimulator,
    /// Whether to simulate synthesis/sequencing noise on write.
    pub simulate_noise: bool,
    /// Noise simulation config (used when simulate_noise is true).
    pub noise_config: SimulationConfig,
    /// Whether simulated reads are stored as clean strands with the number of
    /// the strand each is of, for [`Self::dna_read`] to sort them by. A
    /// sequencer gives no such number; this is for measuring what sorting
    /// reads by what is in them costs.
    pub labelled_reads: bool,
    /// The number of the next primer pair that no file has been tried with. All before
    /// it have been given out, but for those in `passed_over`.
    primers_used: usize,
    /// Pairs that no file has been given, because their bases did not suit the one that
    /// was to have them, and the size of the largest they did not suit.
    passed_over: std::collections::BTreeMap<usize, usize>,
    /// The `PersistedState::version` this instance last loaded or wrote --
    /// 0 for an instance that's never touched a pool directory. Used by
    /// `persist()`'s optimistic-concurrency check; irrelevant otherwise.
    loaded_version: u64,
    /// Maximum total nucleotides this pool may hold, or `None` for
    /// unlimited (today's behavior, unchanged unless explicitly set via
    /// `set_max_nucleotides`). Checked in `dna_write_with_codec`.
    max_nucleotides: Option<usize>,
    /// This instance's part in the pool's `audit.log`, or `None` for an
    /// ephemeral in-memory instance (`NucleOS::new`) that was never opened
    /// against a real pool directory — such instances (benchmarks, `nucle
    /// doctor`'s roundtrip probe) don't have anywhere durable to log to, and
    /// aren't real user activity worth an audit trail anyway. Set by
    /// `open()`.
    audit: Option<crate::audit::Trail>,
    /// The directory it is kept in, and which state there it was opened from or
    /// last saved as. How often a pool was saved does not tell it from another.
    kept_in: Option<std::path::PathBuf>,
    state_identity: Option<String>,
    /// See [`Self::recovery_notice`].
    recovery_notice: Option<String>,
    /// See [`Self::may_be_older`].
    older: Older,
    /// See [`Self::state_is_damaged`].
    state_is_damaged: bool,
    /// See [`Self::not_logged`].
    not_logged: Option<String>,
    /// Names that files of the pool had by the audit log, or in this instance.
    names_before: std::collections::HashSet<String>,
    /// Whether the pool's lock is held for as long as this instance lives
    /// (see [`crate::update`]), so that saving must not wait for it.
    lock_held: bool,
    /// What reading files found out about them, by file ID, and is not saved
    /// yet (see [`Self::take_reads`]).
    reads: Vec<(String, RecoveryManifest)>,
    /// Whether a file was deleted since the last save.
    deleted: bool,
    /// See [`Self::may_hold_deleted`].
    may_hold_deleted: Vec<std::path::PathBuf>,
    /// The data-encryption key for this pool, if it's encrypted -- `None`
    /// for a plain, unencrypted pool (today's unchanged default). Set by
    /// `open_encrypted`/`enable_encryption`; used by `persist()` to decide
    /// whether `state.json` is written as ciphertext. Not wiped from
    /// memory on drop (no `zeroize`) -- a known, honest limitation, not
    /// an oversight; see `crypto`'s own doc comment for what this
    /// feature does and doesn't protect against.
    dek: Option<crate::crypto::Dek>,
}

impl NucleOS {
    /// Initialize a new NucleOS instance.
    ///
    /// `max_files`: maximum number of files (determines primer library size).
    pub fn new(max_files: usize) -> Self {
        let primers = PrimerLibrary::generate(max_files.max(MIN_PRIMER_CAPACITY), PRIMER_LENGTH, PRIMER_SEED);
        let search = SearchEngine::new(primers.clone());
        Self {
            pool: DnaPool::new(),
            catalog: Catalog::new(),
            primers,
            search,
            crispr: CrisprSimulator::new(CrisprConfig::ideal()),
            simulate_noise: false,
            noise_config: SimulationConfig::pristine(),
            labelled_reads: false,
            primers_used: 0,
            passed_over: std::collections::BTreeMap::new(),
            loaded_version: 0,
            max_nucleotides: None,
            audit: None,
            kept_in: None,
            state_identity: None,
            recovery_notice: None,
            older: Older::These(Vec::new()),
            state_is_damaged: false,
            not_logged: None,
            names_before: std::collections::HashSet::new(),
            lock_held: false,
            reads: Vec::new(),
            deleted: false,
            may_hold_deleted: Vec::new(),
            dek: None,
        }
    }

    /// Create with default capacity (100 files).
    pub fn default_os() -> Self {
        Self::new(100)
    }

    /// Leave simulated reads labelled ([`Self::labelled_reads`]).
    pub fn with_labelled_reads(mut self) -> Self {
        self.labelled_reads = true;
        self
    }

    /// Enable noise simulation with a given config.
    pub fn with_noise(mut self, config: SimulationConfig) -> Self {
        self.simulate_noise = true;
        self.noise_config = config;
        self
    }

    /// Set CRISPR retrieval config (for simulating imperfect retrieval).
    pub fn with_crispr(mut self, config: CrisprConfig) -> Self {
        self.crispr = CrisprSimulator::new(config);
        self
    }

    /// The pool's configured capacity limit in total nucleotides, or
    /// `None` for unlimited.
    pub fn max_nucleotides(&self) -> Option<usize> {
        self.max_nucleotides
    }

    /// Sets (or, with `None`, clears) this pool's capacity limit. This is
    /// pool-level configuration, not a per-write setting -- call
    /// `persist()` afterward for it to actually stick and apply to later
    /// invocations against the same `pool_dir`.
    pub fn set_max_nucleotides(&mut self, max_nucleotides: Option<usize>) {
        self.max_nucleotides = max_nucleotides;
    }

    /// Whether this instance currently holds a data-encryption key for
    /// its pool -- true only after `open_encrypted`/`enable_encryption`
    /// against an actually-encrypted pool.
    pub fn is_encrypted(&self) -> bool {
        self.dek.is_some()
    }

    /// Primer pairs given out so far, counting those of deleted files and
    /// superseded versions, whose strands may still be in the tube.
    pub fn primers_used(&self) -> usize {
        self.primers_used
    }

    /// Leaves the library's first `count` primer pairs alone, for files
    /// that will share a tube with others written under those.
    pub fn skip_primers(&mut self, count: usize) {
        self.primers_used = self.primers_used.max(count);
    }

    // -----------------------------------------------------------------------
    // open / persist — durable, cross-process state
    // -----------------------------------------------------------------------

    /// Opens a pool directory, loading whatever was persisted there by a
    /// previous [`Self::persist`] call, or initializing fresh state if the
    /// directory has no `state.json` yet (a brand-new pool). This is what
    /// makes a `nucle store` in one process visible to a `nucle retrieve`
    /// in a later, separate one — [`Self::new`] alone never touches disk.
    ///
    /// `primers`/`search`/`crispr`/`simulate_noise`/`noise_config` are never
    /// persisted directly: `primers` regenerates identically from the same
    /// deterministic seed given the same `max_files` (see [`Self::new`]),
    /// and `search` is rebuilt by replaying every file already in the
    /// restored `catalog` — only `pool`, `catalog`, and the primer-index
    /// counter (`primers_used`, which must survive deletions to avoid
    /// ever reassigning an in-use primer, and a lost state too, see
    /// `primers.json`) are real, undiscoverable state.
    pub fn open(pool_dir: &std::path::Path, max_files: usize) -> Result<Self, String> {
        Self::open_as(pool_dir, max_files, None, false)
    }

    /// [`Self::open`] or [`Self::open_encrypted`], and whether the caller
    /// holds the pool's lock and goes on holding it.
    pub(crate) fn open_as(pool_dir: &std::path::Path, max_files: usize, passphrase: Option<&str>, lock_held: bool) -> Result<Self, String> {
        if let Some(gone) = crate::crypto::key_is_gone(pool_dir) {
            return Err(gone);
        }
        let mut os = match passphrase {
            Some(passphrase) => Self::open_with_key(pool_dir, max_files, passphrase, lock_held)?,
            None => Self::open_plain(pool_dir, max_files, lock_held)?,
        };
        if let Some(problem) = crate::primers_given::problem(pool_dir) {
            os.notice(format!("{problem}. The primer pairs given out were counted from the pool and its audit log."));
        }
        Ok(os)
    }

    fn open_plain(pool_dir: &std::path::Path, max_files: usize, lock_held: bool) -> Result<Self, String> {
        if crate::crypto::is_encrypted(pool_dir) {
            return Err(format!(
                "pool at '{}' is encrypted -- open it with a passphrase instead \
                 (NucleOS::open_encrypted, or the CLI's --pool-key flag / \
                 NUCLEOS_POOL_PASSPHRASE environment variable)",
                pool_dir.display()
            ));
        }
        Self::open_impl(pool_dir, max_files, None, lock_held)
    }

    /// Like [`Self::open`], but for a pool protected by
    /// [`Self::enable_encryption`]: unlocks its data-encryption key with
    /// `passphrase` before loading `state.json`. Works transparently
    /// against an unencrypted pool too (the passphrase is simply unused),
    /// so a caller that always has *some* passphrase available (e.g. from
    /// a CLI flag/env var) doesn't need to check `is_encrypted` itself
    /// first.
    pub fn open_encrypted(pool_dir: &std::path::Path, max_files: usize, passphrase: &str) -> Result<Self, String> {
        Self::open_as(pool_dir, max_files, Some(passphrase), false)
    }

    fn open_with_key(pool_dir: &std::path::Path, max_files: usize, passphrase: &str, lock_held: bool) -> Result<Self, String> {
        if !crate::crypto::is_encrypted(pool_dir) {
            return Self::open_impl(pool_dir, max_files, None, lock_held);
        }
        let (dek, problem) = crate::crypto::unlock(pool_dir, passphrase)?;
        let mut os = Self::open_impl(pool_dir, max_files, Some(dek), lock_held)?;
        let state_opened = !os.state_is_damaged;
        let state = pool_dir.join(STATE_FILE_NAME);
        let plain: Vec<String> = [nucle_durable::previous_path(&state), state.clone()]
            .iter()
            .chain(&nucle_durable::damaged_paths(&state))
            .filter(|path| crate::crypto::is_plain_file(path))
            .map(|path| format!("'{}'", path.display()))
            .collect();
        if !plain.is_empty() {
            os.notice(format!("The pool is encrypted, and of its files these are not encrypted: {}. The next save encrypts them.", plain.join(", ")));
        }
        // A copy that did not open the state itself may be of an earlier key.
        let put_back = if state_opened { crate::crypto::keep_two_keys(pool_dir, problem.is_some(), lock_held) } else { Err("it did not open the pool's state".into()) };
        if let Some(why) = problem {
            os.notice(match put_back {
                Ok(()) => format!("{why}. It was put back from its copy."),
                Err(e) => format!("{why}. The key was read from its copy, and the file was not put back: {e}."),
            });
        }
        Ok(os)
    }

    /// An error for any directory but the one this instance is kept in. Its log and
    /// its key are there, and what is in another is another pool.
    fn belongs_in(&self, pool_dir: &std::path::Path) -> Result<(), String> {
        let Some(kept_in) = &self.kept_in else { return Ok(()) };
        let is_same = std::path::absolute(pool_dir).is_ok_and(|dir| dir == *kept_in) || pool_dir.canonicalize().is_ok_and(|dir| kept_in.canonicalize().is_ok_and(|kept_in| dir == kept_in));
        is_same.then_some(()).ok_or_else(|| format!("this pool was opened from '{}', and cannot be saved in '{}'", kept_in.display(), pool_dir.display()))
    }

    /// Whether something newer was stored under this name than what the pool has,
    /// or can have been: its state was damaged, now or before, and an older copy of
    /// it was opened. True also for a file that the pool has nothing of for that
    /// reason. Storing the file again settles it, or deleting it.
    pub fn may_be_older(&self, filename: &str) -> bool {
        match &self.older {
            Older::These(names) => names.iter().any(|name| name == filename),
            Older::Any => true,
        }
    }

    /// Whether the pool had a file called exactly that and has none now: it was
    /// deleted, or it has another name.
    pub(crate) fn is_gone(&self, filename: &str) -> bool {
        self.names_before.contains(filename) && !self.catalog.contains_name(filename)
    }

    /// Files that the audit log has as stored and neither replaced nor deleted, and
    /// that the pool has nothing of: they were lost with a damaged state, or their
    /// deletion could not be logged.
    pub fn files_lost(&self) -> Vec<&str> {
        match &self.older {
            Older::These(names) => names.iter().map(String::as_str).filter(|name| !self.catalog.contains_name(name)).collect(),
            Older::Any => Vec::new(),
        }
    }

    /// An error for a file that is older than what was stored last under its name,
    /// or can be. A new version made of its bytes would pass for that.
    pub(crate) fn is_the_last_stored(&self, filename: &str) -> Result<(), String> {
        if !self.may_be_older(filename) {
            return Ok(());
        }
        Err(format!(
            "'{filename}' is older than what was stored last under that name, or can be: that was lost with a damaged state of the pool. A new version made of this one would \
             pass for it. Store the file again first"
        ))
    }

    /// Notes in the log what is missed when the pool goes on from an older copy of its
    /// state. Without it a file that a damaged state took looks like one whose
    /// deletion was not logged; and the log of a release up to v0.1.98, which has no
    /// versions, is gone by only as long as the state is damaged.
    fn log_what_is_missed(&self, pool_dir: &std::path::Path, version: u64) {
        let Older::These(missed) = &self.older else { return };
        let events = crate::audit::read_events(pool_dir).unwrap_or_default();
        let names: std::collections::BTreeSet<&String> = missed.iter().collect();
        let entries: Vec<_> = names.into_iter().map(|name| crate::audit::missed(&events, name, version)).collect();
        let _ = crate::audit::append_all(pool_dir, &entries);
    }

    /// What to say if the audit log could not be written, and lacks what the last
    /// saves changed. The pool has it.
    pub fn not_logged(&self) -> Option<&str> {
        self.not_logged.as_deref()
    }

    /// After a write or a delete nothing newer is missing under a name.
    fn is_settled(&mut self, filename: &str, done: bool) {
        if let (Older::These(names), true) = (&mut self.older, done) {
            names.retain(|name| name != filename);
        }
    }

    /// Whether `state.json` is damaged, and this is an older copy of it or what
    /// can still be read of it. A save puts that in its place, so what only
    /// reads the pool does not save it.
    pub fn state_is_damaged(&self) -> bool {
        self.state_is_damaged
    }

    /// Adds to what [`Self::recovery_notice`] says.
    fn notice(&mut self, what: String) {
        let before = self.recovery_notice.take().map_or_else(String::new, |notice| format!("{notice} "));
        self.recovery_notice = Some(before + &what);
    }

    fn open_impl(pool_dir: &std::path::Path, max_files: usize, dek: Option<crate::crypto::Dek>, lock_held: bool) -> Result<Self, String> {
        let look = || Ok((read_persisted_state(pool_dir, dek.as_ref())?, crate::audit::read_events(pool_dir).unwrap_or_default()));
        let (mut loaded, mut events) = look()?;
        if loaded.as_ref().map_or_else(|| events.iter().any(|e| e.is_change()), |l| l.problem.is_some()) {
            // Where there are no hard links a save leaves an instant with no
            // current file, and the first save of a pool can have come after the
            // look for one. Look again once no save is under way; a pool
            // that cannot be locked, such as a read-only one, is not being
            // saved.
            if let Ok(again) = under_lock(pool_dir, lock_held, look) {
                (loaded, events) = again;
            }
        }
        let Some(loaded) = loaded else {
            if let Some(gone) = state_is_gone(pool_dir) {
                return Err(gone);
            }
            let mut os = Self::new(max_files);
            os.primers_used = crate::primers_given::count(pool_dir, &events);
            os.passed_over = crate::primers_given::passed_over(pool_dir, os.primers_used);
            os.audit = Some(crate::audit::Trail::new(pool_dir));
            os.kept_in = std::path::absolute(pool_dir).ok();
            os.dek = dek;
            os.lock_held = lock_held;
            return Ok(os);
        };
        let (mut persisted, state_identity) = loaded.value;
        let wrong_numbers = match &persisted.wrong_numbers {
            wrong if wrong.is_empty() => None,
            wrong => Some(format!("the pool's state has numbers that cannot be right: {}. The files concerned may not be readable; the others are not affected", wrong.join(", "))),
        };
        // What the pool lacks of what was stored: since an older copy of its state
        // was opened now, and since one was before that it has gone on from.
        let ids: std::collections::HashSet<String> = persisted.catalog.ids().into_values().flatten().collect();
        let lost_by = |events: &[crate::audit::AuditEvent], version| crate::audit::lost_writes(events, version, |id| ids.contains(id));
        let mut before = lost_by(&events, persisted.version);
        if !before.is_empty() && loaded.problem.is_none() && !lock_held {
            events = log_of_save(pool_dir, persisted.version);
            before = lost_by(&events, persisted.version);
        }
        let recovered = loaded.problem.as_ref().map(|problem| recovery_message(pool_dir, &events, problem, &persisted));
        let state_is_damaged = recovered.is_some();
        let (recovered, mut older) = recovered.map_or((None, Older::These(Vec::new())), |(message, older)| (Some(message), older));
        let named = |names: &[&String]| names.iter().map(|name| format!("'{name}'")).collect::<Vec<_>>().join(", ");
        let (still_there, gone): (Vec<&String>, Vec<&String>) = before.iter().partition(|name| persisted.catalog.contains_name(name));
        let what = [
            (!still_there.is_empty()).then(|| format!("something newer was stored as {} than the pool has", named(&still_there))),
            (!gone.is_empty()).then(|| format!("what was stored as {} is not there any more", named(&gone))),
        ];
        let lost_before = what.into_iter().flatten().reduce(|a, b| format!("{a}, and {b}")).map(|what| {
            // A file that is there is older only if something newer was lost.
            let was_damaged = !still_there.is_empty() || gone.iter().any(|name| crate::audit::is_missed(&events, name));
            let settle = "To settle it, store it again or delete it";
            if was_damaged {
                format!("The pool was damaged once and goes on from an older copy of it: by the audit log {what}. {settle}")
            } else {
                format!("By the audit log {what}. A damaged state took it, or it was deleted by a command that could not log that or was cut off before it did. {settle}")
            }
        });
        if let Older::These(names) = &mut older {
            names.extend(if state_is_damaged { lost_by(&events, u64::MAX) } else { before });
        }
        let recovery_notice = [recovered, wrong_numbers, lost_before].into_iter().flatten().reduce(|a, b| format!("{a} And {b}"));
        if loaded.problem.is_some() {
            persisted.primers_used += crate::audit::pairs_taken_after(&events, persisted.version);
        }
        persisted.primers_used = persisted.primers_used.max(crate::primers_given::count(pool_dir, &events));

        let mut passed_over = crate::primers_given::passed_over(pool_dir, persisted.primers_used);
        for pair in persisted.catalog.versions().filter_map(DnaFile::primer_number) {
            passed_over.remove(&(pair as usize));
        }

        // A caller may reopen an older pool with a smaller max_files value.
        // Generate enough of the deterministic sequence to resolve every
        // primer that the persisted catalog references, and the next one:
        // most commands that open a pool store one file. Where many more have
        // been given out than files have, or the state only says so, a store
        // makes them ([`Self::ensure_primer_capacity`]) and a read need not.
        let in_use = persisted.catalog.pairs_in_use().min(MOST_PRIMER_PAIRS);
        let next = persisted.primers_used.min(in_use + GIVEN_OUT_AND_NOT_IN_USE);
        let primer_capacity = max_files.max(in_use).max(next + 1).max(MIN_PRIMER_CAPACITY);
        let primers = PrimerLibrary::generate(primer_capacity, PRIMER_LENGTH, PRIMER_SEED);
        if primers.len() < in_use {
            return Err(format!("could not regenerate {in_use} persisted primer addresses (generated {})", primers.len()));
        }
        let mut search = SearchEngine::new(primers.clone());
        for file in persisted.catalog.list() {
            search.register_file(FileMeta {
                file_id: file.file_id.clone(),
                filename: file.filename.clone(),
                size: file.size,
                content_hash: file.content_hash.clone(),
                primer_id: file.primer_id.clone(),
                strand_count: file.total_strands(),
            });
        }

        Ok(Self {
            pool: persisted.pool,
            catalog: persisted.catalog,
            primers,
            search,
            crispr: CrisprSimulator::new(CrisprConfig::ideal()),
            simulate_noise: false,
            noise_config: SimulationConfig::pristine(),
            labelled_reads: false,
            primers_used: persisted.primers_used,
            passed_over,
            loaded_version: persisted.version,
            max_nucleotides: persisted.max_nucleotides,
            audit: Some(crate::audit::Trail::new(pool_dir)),
            kept_in: std::path::absolute(pool_dir).ok(),
            state_identity: Some(state_identity),
            recovery_notice,
            older,
            state_is_damaged,
            not_logged: None,
            names_before: events.into_iter().filter(|event| event.is_change()).map(|event| event.filename).collect(),
            lock_held,
            reads: Vec::new(),
            deleted: false,
            may_hold_deleted: Vec::new(),
            dek,
        })
    }

    /// Turns on encryption for this pool: generates a new data-encryption
    /// key, wraps it under `passphrase` into a new `pool_dir/key.json`,
    /// then immediately re-persists the current state encrypted under it
    /// (so the on-disk `state.json` never sits in plaintext once this
    /// returns `Ok`). Errors if the pool is already encrypted.
    ///
    /// If this is cut off after the key is written, the pool opens with it.
    pub fn enable_encryption(&mut self, pool_dir: &std::path::Path, passphrase: &str) -> Result<(), String> {
        self.holding_the_lock(pool_dir, |os| {
            if crate::crypto::is_encrypted(pool_dir) {
                return Err(format!("pool at '{}' is already encrypted", pool_dir.display()));
            }
            let state = || std::fs::read(pool_dir.join(STATE_FILE_NAME)).ok();
            let (before, plain) = (state(), crate::crypto::plain_states_in(pool_dir));
            let dek = crate::crypto::create_key_file_for(pool_dir, passphrase, &plain)?;
            let encrypted = os.persist_inner(pool_dir, Some(&dek), Previous::Rewrite);
            // Nothing was saved with the key. If the state is another one now,
            // only the key opens it.
            if encrypted.is_err() && state() == before {
                crate::crypto::remove_key_file(pool_dir)?;
            }
            encrypted
        })
    }

    /// Encrypts what a release up to v0.1.98 left in plain text in an encrypted
    /// pool when its `encrypt-pool` or `decrypt-pool` was cut off. It opens only
    /// here, on the word of someone who has the key: a stranger can put such a
    /// state there too, and the pool itself cannot tell. Gives how many files
    /// the pool has with it.
    pub fn finish_encryption(pool_dir: &std::path::Path, max_files: usize, passphrase: &str) -> Result<usize, String> {
        under_lock(pool_dir, false, || {
            let (dek, _) = crate::crypto::unlock(pool_dir, passphrase)?;
            let plain = crate::crypto::plain_states_in(pool_dir);
            if plain.is_empty() {
                return Err(format!("the state of the pool at '{}' is encrypted, so there is nothing to finish", pool_dir.display()));
            }
            crate::crypto::allow_plain(pool_dir, &dek, &plain)?;
            let finished = Self::open_as(pool_dir, max_files, Some(passphrase), true).and_then(|mut os| {
                os.persist_inner(pool_dir, Some(&dek), Previous::Rewrite)?;
                Ok(os.catalog.len())
            });
            if finished.is_err() {
                crate::crypto::allow_plain(pool_dir, &dek, &[])?;
            }
            finished
        })
    }

    /// Runs `change` while no other process can save the pool.
    fn holding_the_lock(&mut self, pool_dir: &std::path::Path, change: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        std::fs::create_dir_all(pool_dir).map_err(|e| format!("failed to create pool directory '{}': {e}", pool_dir.display()))?;
        let held = std::mem::replace(&mut self.lock_held, true);
        let changed = under_lock(pool_dir, held, || change(self));
        self.lock_held = held;
        changed
    }

    /// Turns off encryption for this pool: re-persists the current state
    /// in plaintext, then removes `pool_dir/key.json`. `self` must already
    /// hold the pool's data-encryption key (i.e. this instance was opened
    /// via [`Self::open_encrypted`] with the right passphrase) -- errors
    /// if the pool isn't encrypted in the first place.
    pub fn disable_encryption(&mut self, pool_dir: &std::path::Path) -> Result<(), String> {
        self.holding_the_lock(pool_dir, |os| {
            if !crate::crypto::is_encrypted(pool_dir) {
                return Err(format!("pool at '{}' is not encrypted", pool_dir.display()));
            }
            os.persist_inner(pool_dir, None, Previous::Rewrite)?;
            crate::crypto::remove_key_file(pool_dir)
        })
    }

    /// What was wrong with the pool's state file, and what went with it, if
    /// [`Self::open`] had to go back to the copy from the save before. Show
    /// it to whoever owns the pool: something they stored may be gone.
    pub fn recovery_notice(&self) -> Option<&str> {
        self.recovery_notice.as_deref()
    }

    /// Best-effort audit-log entry, a no-op for an ephemeral instance that
    /// was never `open()`ed against a real directory. A failure to write the
    /// entry is deliberately swallowed rather than surfaced as an error from
    /// `dna_write`/`dna_read`/`dna_delete`: it's an observability trail, not
    /// a data-durability guarantee like `persist()`.
    ///
    /// A change waits in the trail until `persist()` has saved it or failed
    /// to, and is logged as what happened (see [`crate::audit::Trail`]).
    fn record_audit(&mut self, operation: &str, filename: &str, archive_id: Option<String>, success: bool, detail: String) {
        if let Some(trail) = &mut self.audit {
            let changes = success && operation != "read";
            let is_stored = changes && ["write", "extend-fountain"].contains(&operation);
            let pair = self.catalog.get_by_name(filename).filter(|_| is_stored).and_then(DnaFile::primer_number);
            trail.record(crate::audit::AuditEvent { pair, ..crate::audit::AuditEvent::new(operation, filename, archive_id, success, detail) }, changes);
        }
    }

    /// Logs the changes that are not saved yet as not saved, and why.
    pub(crate) fn give_up(&mut self, why: &str) {
        self.audit.iter_mut().for_each(|trail| trail.not_saved(why));
    }

    /// This instance as one to try something on: it has no part in the pool it was
    /// opened from any more. Reads are not logged there, and nothing can be saved.
    pub fn apart(mut self) -> Self {
        self.audit = None;
        // No directory is this one.
        self.kept_in = Some(std::path::PathBuf::new());
        self
    }

    /// What this instance has learned from reading files and nobody has
    /// saved: the recovery manifests that differ from the ones in the pool.
    /// [`Self::record_reads`] puts them into another instance of it.
    pub fn take_reads(&mut self) -> Vec<(String, RecoveryManifest)> {
        std::mem::take(&mut self.reads)
    }

    /// Records what another instance found out by reading. Files that are not
    /// in this one are left out: they were deleted in the meantime.
    pub fn record_reads(&mut self, reads: &[(String, RecoveryManifest)]) {
        for file in self.catalog.versions_mut() {
            let read = reads.iter().rfind(|(id, _)| *id == file.file_id);
            if let (Some((_, read)), Some(manifest)) = (read, file.manifest.as_mut()) {
                manifest.recovery_manifest = Some(read.clone());
            }
        }
    }

    /// Persists `pool`/`catalog`/the primer-index counter to `pool_dir`,
    /// creating it if needed. Writes to a temporary file, flushes it to the
    /// disk and `rename`s it over the real path — an atomic swap on both
    /// Windows and Unix — so neither a process killed mid-write nor a power
    /// cut leaves a half-written `state.json` behind (see
    /// [`nucle_durable::save`]). The state it replaces is kept as
    /// `state.json.previous`, which [`Self::open`] goes back to if the
    /// current one is ever missing or fails its checksum.
    ///
    /// **Optimistic concurrency check, made atomic by a real file lock**:
    /// before writing, re-reads whatever version is *currently* on disk.
    /// If it's moved past the version this instance last loaded (or
    /// wrote), some other process has persisted a newer state since —
    /// writing now would silently discard that write, so this refuses
    /// instead with a clear, retryable error. Two `open()`s against the
    /// same directory racing is now a real scenario (pools are durable),
    /// where it wasn't when every process got its own empty,
    /// throwaway state. On success, `self.loaded_version` advances, so a
    /// second `persist()` call on the same instance (no intervening
    /// external change) succeeds too, rather than conflicting with itself.
    ///
    /// The check-then-write above isn't safe on its own -- two processes
    /// could both pass the check before either one's `rename()` lands,
    /// and the second write would then silently clobber the first. An
    /// exclusive lock on `pool_dir/.lock`, held for this whole sequence,
    /// closes that window: whichever process gets the lock first runs its
    /// entire check-and-write before the other even starts checking.
    pub fn persist(&mut self, pool_dir: &std::path::Path) -> Result<(), String> {
        let write_dek = self.dek;
        let previous = if self.deleted { Previous::WithoutDeleted } else { Previous::Keep };
        self.persist_inner(pool_dir, write_dek.as_ref(), previous)
    }

    /// The pool's files that can still hold strands of the files deleted before
    /// the last save. A state that was damaged is kept, since it can be all that
    /// is left of other files; and a copy that could not be written stays what
    /// it was until the next save.
    pub fn may_hold_deleted(&self) -> &[std::path::PathBuf] {
        &self.may_hold_deleted
    }

    /// The real implementation behind `persist()`, `enable_encryption()`,
    /// and `disable_encryption()`. Reading the *existing* on-disk state
    /// (for the version check) always uses `self.dek` -- the key this
    /// instance already knows is correct for whatever's there right now
    /// -- while `write_dek` decides how the *new* state gets encoded.
    /// These two are almost always the same key (an ordinary `persist()`
    /// call), but deliberately differ during the one-time moment
    /// encryption is turned on or off: `enable_encryption` reads the old
    /// plaintext file with `self.dek` still `None` while writing under a
    /// brand-new `write_dek`; `disable_encryption` reads the old
    /// ciphertext with `self.dek` still `Some(old_key)` while writing
    /// with `write_dek: None`. The key file names the plain state that is
    /// there in between, so that it can be opened if a run was cut off.
    fn persist_inner(&mut self, pool_dir: &std::path::Path, write_dek: Option<&crate::crypto::Dek>, previous: Previous) -> Result<(), String> {
        let saved = self
            .belongs_in(pool_dir)
            .and_then(|()| std::fs::create_dir_all(pool_dir).map_err(|e| format!("failed to create pool directory '{}': {}", pool_dir.display(), e)))
            .and_then(|()| {
                under_lock(pool_dir, self.lock_held, || {
                    let saved = self.save_state(pool_dir, write_dek, previous)?;
                    // No one else gets the lock before the log has it, so whoever
                    // does can go by the log (`log_of_save`).
                    if let Some(said) = self.audit.as_mut().and_then(|trail| trail.saved(saved.0)) {
                        self.not_logged = Some(said);
                    }
                    if self.state_is_damaged {
                        self.log_what_is_missed(pool_dir, saved.0);
                    }
                    Ok(saved)
                })
            });
        match &saved {
            Ok((version, identity, _)) => {
                self.loaded_version = *version;
                self.state_identity = Some(identity.clone());
                self.kept_in = self.kept_in.take().or_else(|| std::path::absolute(pool_dir).ok());
                self.state_is_damaged = false;
                self.dek = write_dek.copied();
                self.reads.clear();
                self.may_hold_deleted = if self.deleted { still_with_deleted(&pool_dir.join(STATE_FILE_NAME)) } else { Vec::new() };
                self.deleted = false;
            }
            Err(e) => self.audit.iter_mut().for_each(|trail| trail.not_saved(e)),
        }
        let (.., beside) = saved?;
        match (previous, beside) {
            // Whoever encrypts a pool counts on it.
            (Previous::Rewrite, Err(e)) => Err(format!("the pool was saved, but {e}")),
            // The pool is saved, and opening it says what is left in plain text.
            _ => Ok(()),
        }
    }

    /// The part of [`Self::persist_inner`] done under the pool's lock:
    /// checks that nobody else saved in the meantime, and writes. Returns
    /// the version written, and whether the copies beside it are in the same
    /// form, plain or encrypted.
    fn save_state(&self, pool_dir: &std::path::Path, write_dek: Option<&crate::crypto::Dek>, previous: Previous) -> Result<(u64, String, Result<(), String>), String> {
        let existing = read_state_with(pool_dir, self.dek.as_ref(), crate::state::read_version)?;
        let mut current = nucle_durable::Current::Good;
        let mut new_version = self.loaded_version.saturating_add(1);
        match &existing {
            Some(existing) => {
                let (version, identity) = &existing.value;
                if *version != self.loaded_version {
                    return Err(format!(
                        "pool at '{}' was changed by another process since this one opened it \
                         (on-disk version {}, expected {}) -- retry the command",
                        pool_dir.display(), version, self.loaded_version
                    ));
                }
                if Some(identity) != self.state_identity.as_ref() {
                    return Err(format!("the pool at '{}' is another one than was opened, though it was saved as often -- retry the command", pool_dir.display()));
                }
                current = existing.current();
                if existing.problem.is_some() {
                    new_version = version_after_lost_saves(pool_dir, self.loaded_version);
                }
            }
            None if self.loaded_version != 0 => {
                return Err(format!(
                    "pool state at '{}' is missing but this instance expected version {} -- retry the command",
                    pool_dir.display(), self.loaded_version
                ));
            }
            None => {}
        }

        let sealed = crate::state::write(StateToSave {
            version: new_version,
            pool: &self.pool,
            catalog: &self.catalog,
            primers_used: self.primers_used,
            max_nucleotides: self.max_nucleotides,
        })?;
        let bytes: Vec<u8> = match write_dek {
            Some(dek) => crate::crypto::encrypt_bytes(dek, &sealed)?,
            None => sealed,
        };

        // Before the state, so that no pair in use is ever left uncounted.
        // A count that cannot be right stays out of that file.
        if self.primers_used <= MOST_PRIMER_PAIRS {
            crate::primers_given::raise(pool_dir, self.primers_used, &self.passed_over)?;
        }
        if let (Some(dek), None) = (&self.dek, write_dek) {
            crate::crypto::allow_plain(pool_dir, dek, std::slice::from_ref(&bytes))?;
        }
        let state_path = pool_dir.join(STATE_FILE_NAME);
        let failed = |e: std::io::Error| format!("failed to write pool state to '{}': {}", state_path.display(), e);
        nucle_durable::save(&state_path, &bytes, current).map_err(failed)?;
        let copied = match previous {
            Previous::Keep => Ok(()),
            _ => nucle_durable::write_atomic(&nucle_durable::previous_path(&state_path), &bytes).map_err(failed),
        };
        let beside = copied.and_then(|()| match (previous, write_dek) {
            (Previous::Rewrite, _) => remove_all(&nucle_durable::unfinished(&state_path)).and_then(|()| crate::crypto::rewrite_the_damaged(&state_path, self.dek.as_ref(), write_dek)),
            (_, None) => {
                crate::crypto::forget_the_copy(pool_dir);
                Ok(())
            }
            (_, Some(dek)) => crate::crypto::encrypt_what_is_beside(&state_path, &bytes, dek),
        });
        if previous == Previous::WithoutDeleted {
            // What a save that was cut off had written. Not the damaged state.
            let _ = remove_all(&nucle_durable::unfinished(&state_path));
        }
        // From here on nothing in plain text belongs to the pool. If that is not
        // noted now, the next save does.
        if let (Some(dek), Ok(())) = (write_dek, &beside) {
            let _ = crate::crypto::allow_plain(pool_dir, dek, &[]);
        }
        Ok((new_version, identity(&bytes), beside))
    }

    // -----------------------------------------------------------------------
    // dna_write — store a file into DNA
    // -----------------------------------------------------------------------

    /// Store binary data as a file in DNA storage, using the default
    /// Ternary codec. See [`Self::dna_write_with_codec`] to pick a codec.
    ///
    /// `redundancy`: number of RS parity strands (0 = no ECC).
    pub fn dna_write(
        &mut self,
        filename: &str,
        data: &[u8],
        redundancy: usize,
    ) -> Result<WriteResult, String> {
        self.dna_write_with_codec(filename, data, redundancy, CodecKind::Ternary)
    }

    /// Store binary data as a file in DNA storage.
    ///
    /// Full pipeline:
    /// 1. **Codec**: encode binary → DNA strands (`codec`)
    /// 2. **ECC**: compute RS parity strands (if redundancy > 0)
    /// 3. **Primers**: tag each strand with unique file primer pair
    /// 4. **Synth** (optional): simulate synthesis noise
    /// 5. **Pool**: store all tagged strands
    ///
    /// `redundancy`: number of RS parity strands (0 = no ECC).
    pub fn dna_write_with_codec(
        &mut self,
        filename: &str,
        data: &[u8],
        redundancy: usize,
        codec_kind: CodecKind,
    ) -> Result<WriteResult, String> {
        self.dna_write_of_droplets(filename, data, redundancy, codec_kind, 0)
    }

    /// [`Self::dna_write_with_codec`], with at least `droplets` data strands if
    /// it is a Fountain file ([`Self::plan_droplets`]). The other codecs write
    /// what a file takes.
    pub fn dna_write_of_droplets(&mut self, filename: &str, data: &[u8], redundancy: usize, codec_kind: CodecKind, droplets: usize) -> Result<WriteResult, String> {
        let more = (codec_kind == CodecKind::Fountain && droplets > 0).then(|| (FountainConfig::default(), droplets));
        let result = self.dna_write_with_codec_config_impl(filename, data, redundancy, codec_kind, more);
        let archive_id = result.as_ref().ok().map(|r| r.file_id.clone());
        let detail = match &result {
            Ok(r) if r.version > 1 => format!(
                "stored version {} ({} bytes across {} strands, {} data + {} parity), superseding the prior version's catalog entry",
                r.version, data.len(), r.total_strand_count, r.data_strand_count, r.parity_strand_count
            ),
            Ok(r) => format!(
                "stored {} bytes across {} strands ({} data + {} parity)",
                data.len(), r.total_strand_count, r.data_strand_count, r.parity_strand_count
            ),
            Err(e) => e.clone(),
        };
        self.is_settled(filename, result.is_ok());
        self.record_audit("write", filename, archive_id, result.is_ok(), detail);
        result
    }

    /// The Reed-Solomon parity per stripe that `data`, written with
    /// `codec_kind`, needs through this pool's noise channel so that the
    /// chance of losing it stays at or below `max_failure`, from what
    /// [`Self::try_strands`] finds. Without simulated noise nothing is lost
    /// and the plan is zero parity. Not for a Fountain file, which cannot use its
    /// parity once a droplet is lost ([`Self::plan_droplets`]).
    pub fn plan_parity(&self, data: &[u8], codec_kind: CodecKind, max_failure: f64) -> Result<ParityPlan, String> {
        if codec_kind == CodecKind::Fountain {
            return Err("no parity brings a Fountain file back that has lost a droplet; more droplets do (plan_droplets)".into());
        }
        if !(max_failure > 0.0 && max_failure < 1.0) {
            return Err(format!("failure target must be between 0 and 1, got {}", max_failure));
        }
        // Of HEDGES, a strand whose number is misread counts as lost here. That
        // errs on the safe side, and saves decoding every read.
        let trial = self.trial(data, codec_kind, PLAN_DECODE_SAMPLES, false)?;
        let outcomes = if self.simulate_noise { trial.at_worst() } else { StrandOutcomes::default() };
        ParityPlan::new(trial.data_strands, outcomes, max_failure).ok_or_else(|| {
            format!(
                "no parity a Reed-Solomon stripe can hold keeps the chance of losing this file under {}: {:.1}% of strands come back missing and {:.1}% wrong",
                max_failure,
                outcomes.missing() * 100.0,
                outcomes.wrong * 100.0
            )
        })
    }

    /// About what [`Self::plan_parity`] plans, from how the strands of the first 8
    /// KB fare, which takes a second whatever the size: to name a codec that
    /// would do.
    pub fn plan_parity_roughly(&self, data: &[u8], codec_kind: CodecKind, max_failure: f64) -> Option<ParityPlan> {
        let trial = self.trial(&data[..data.len().min(PIECE)], codec_kind, PLAN_DECODE_SAMPLES, false).ok()?;
        let pair = self.primers.assign_next(0)?;
        let codec = codec_kind.to_boxed(None, data.len(), 0, pair);
        let strands = encode_for_pool(data, codec.as_ref(), None, 0, pair).ok()?.strands.len();
        ParityPlan::new(strands, trial.at_worst(), max_failure)
    }

    /// How the strands of `data` fare through this pool's noise channel.
    ///
    /// The channel says how many strands get no read. Whole noisy copies of the
    /// file, of `decoded` strands or more in all, then go through the sorting of
    /// [`Self::dna_read`] and the decoder it uses for each strand (HEDGES per
    /// read or per consensus, the other codecs' consensus vote) to find how
    /// often a strand that was read still comes back missing or wrong. The parity strands of `ternary-screened` are written in another
    /// way than its data, so some of those take part.
    pub fn try_strands(&self, data: &[u8], codec_kind: CodecKind, decoded: usize) -> Result<StrandTrial, String> {
        self.trial(data, codec_kind, decoded, true)
    }

    fn trial(&self, data: &[u8], codec_kind: CodecKind, decoded: usize, decode_reads: bool) -> Result<StrandTrial, String> {
        let fountain_config = (codec_kind == CodecKind::Fountain).then(FountainConfig::default);
        let pair = self.pair_to_plan_with(data, fountain_config.as_ref())?;
        let codec = codec_kind.to_boxed(fountain_config.clone(), data.len(), 0, pair);
        let encoded = encode_for_pool(data, codec.as_ref(), fountain_config.as_ref(), 0, pair)?;
        let data_strands = encoded.strands.len();
        let mut strands = encoded.strands;
        let screened = Screened::of(codec_kind);
        if let Some(Screened::Ternary) = screened {
            strands.extend(Screened::Ternary.parity_strands(data, &strands, PLAN_PARITY_SAMPLED, pair)?);
        }
        let strands = &strands;
        // What a strand comes to beside the others of its stripe.
        let held = |i: usize, strand: DnaStrand| -> Option<DnaStrand> {
            let place = if i < data_strands { Place::Data(i) } else { Place::Parity(i - data_strands) };
            match screened {
                Some(screened) => screened.holds(place, data_strands, Cow::Owned(strand)).map(Cow::into_owned),
                None => Some(strand),
            }
        };
        let trial = if self.simulate_noise && !strands.is_empty() {
            let tagged: Vec<DnaStrand> = strands.iter().map(|s| pair.tag_strand(s)).collect();
            let entry = FileEntry {
                name: String::new(),
                codec: codec_id(codec.name()),
                size: data.len() as u32,
                version: 1,
                data_strands: strands.len() as u32,
                parity_strands: 0,
                hash_prefix: [0; 4],
                primer: None,
                rs_parity: Some(0),
            };
            let raw = !self.labelled_reads && self.noise_config.gives_raw_reads();
            let of = |read: &SynthStrand| [Some(read.source), read.joined_to].into_iter().flatten();

            // A strand whose reads are of no use counts below as one that
            // did not decode, so here it is only those without one.
            let unread = share_without_a_read(&self.noise_config, tagged[0].len()).filter(|_| raw).unwrap_or_else(|| {
                let samples: Vec<DnaStrand> = tagged.iter().cycle().take(DEFAULT_LOSS_SAMPLES).cloned().collect();
                unread_share(&self.noise_config, &samples, |read| pair.untag_strand(read).is_some())
            });

            // Decode trial: whole noisy copies of the file through the
            // read path's sorting and per-strand step, each strand
            // checked against what was written.
            let expected_rows = (codec_kind == CodecKind::Hedges).then(|| hedges_rows(data, strands.len()));
            let lengths: Vec<usize> = strands.iter().map(DnaStrand::len).collect();
            let places = expected_rows.as_ref().map_or_else(|| lengths[0].div_ceil(RS_BASES_PER_SYMBOL), |rows| rows[0].len());
            let mut trial = StrandTrial { data_strands, unread, places, ..StrandTrial::default() };
            for run in 0..decoded.div_ceil(strands.len()) {
                let mut config = self.noise_config.clone();
                config.seed ^= 0xA076_1D64_78BD_642F_u64.wrapping_add(run as u64);
                let reads = simulated_reads(&config, raw, &tagged);
                let mut had_reads = vec![false; strands.len()];
                let mut groups = vec![Vec::new(); strands.len()];
                if raw {
                    // A strand whose reads nothing could place counts as
                    // one that did not decode.
                    reads.iter().flat_map(of).for_each(|strand| had_reads[strand] = true);
                    let reads: Vec<DnaStrand> = reads.into_iter().map(|read| read.sequence).collect();
                    groups = PoolReads::find(&reads, pair, &entry, fountain_config.as_ref(), true).as_a_read_sorts(strands, decode_reads);
                } else {
                    for read in reads {
                        if let Some(untagged) = pair.untag_strand(&read.sequence) {
                            had_reads[read.source] = true;
                            groups[read.source].push(untagged);
                        }
                    }
                }
                // Of each strand that came back, how many of its
                // Reed-Solomon symbols are wrong.
                let differing = |got: &[u8], want: &[u8]| got.iter().zip(want).filter(|(got, want)| got != want).count() + got.len().abs_diff(want.len());
                let off: Vec<Option<usize>> = match &expected_rows {
                    Some(rows) => {
                        let slices: Vec<&[DnaStrand]> = groups.iter().map(Vec::as_slice).collect();
                        hedges_decode_rows(&hedges_codec(data.len(), 0), &slices).into_iter().zip(rows).map(|(got, want)| got.map(|got| differing(&got, want))).collect()
                    }
                    None => vote_groups_of_lengths(&groups, &lengths)
                        .into_iter()
                        .zip(strands)
                        .enumerate()
                        .map(|(i, (got, want))| {
                            let symbols = |strand: DnaStrand| Some(pack_bases(held(i, strand)?.bases(), RS_BASES_PER_SYMBOL));
                            Some(differing(&symbols(got?.sequence)?, &symbols(want.clone())?))
                        })
                        .collect(),
                };
                for (_, off) in had_reads.iter().zip(off).filter(|(had_reads, _)| **had_reads) {
                    trial.attempts += 1;
                    match off {
                        None => trial.undecoded += 1,
                        Some(off) => trial.count_wrong(off),
                    }
                }
            }
            trial
        } else {
            StrandTrial { data_strands, ..StrandTrial::default() }
        };
        Ok(trial)
    }

    /// The strands of a file in a screened codec that none of the ways to write
    /// them brought within what published pools kept to
    /// ([`outside_practice`]), named as an order names them: `d3` is the fourth
    /// data strand, and of a file with four `p4` is the first of parity.
    pub fn strands_outside_practice(&self, filename: &str) -> Vec<String> {
        let Some(file) = self.catalog.get_by_name(filename) else { return Vec::new() };
        let Some(screened) = CodecKind::from_codec_name(&file.codec).and_then(Screened::of) else { return Vec::new() };
        let strands = self.pool.get_file_strands(&file.file_id).into_iter().filter(|entry| screened.is_chosen(entry.is_parity) && outside_practice(entry.strand.bases()) > 0);
        strands.map(|entry| format!("{}{}", if entry.is_parity { 'p' } else { 'd' }, entry.strand_index)).collect()
    }

    /// Sets the words a file can be found by, in place of the ones it has.
    pub fn dna_tag(&mut self, filename: &str, tags: Vec<String>) -> Result<(), String> {
        let file = self.catalog.get_by_name_mut(filename).ok_or_else(|| format!("file '{filename}' not found"))?;
        file.tags = tags;
        Ok(())
    }

    /// Re-encode the current Fountain representation with additional
    /// droplets as a new version. Historical versions and their strands stay
    /// intact, matching normal NucleOS migration/version semantics.
    pub fn dna_extend_fountain(
        &mut self,
        filename: &str,
        additional_droplets: usize,
    ) -> Result<WriteResult, String> {
        if additional_droplets == 0 {
            return Err("additional droplet count must be positive".into());
        }
        let current = self
            .catalog
            .get_by_name(filename)
            .ok_or_else(|| format!("file '{}' not found", filename))?
            .clone();
        if CodecKind::from_codec_name(&current.codec) != Some(CodecKind::Fountain) {
            return Err(format!(
                "file '{}' uses codec '{}'; only Fountain representations can be extended",
                filename, current.codec
            ));
        }

        self.is_the_last_stored(filename)?;
        let config = current
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.fountain_config.clone())
            .unwrap_or_default();
        // Before any is made: every one takes a core some time.
        let segments = current.size.div_ceil(config.segment_size.max(1)).max(1);
        let most = segments.saturating_mul(DROPLETS_OF_USE).max(LEAST_MOST_DROPLETS);
        let more = most.saturating_sub(current.data_strand_count);
        if additional_droplets > more {
            return Err(format!(
                "{additional_droplets} more droplets are more than '{filename}' can use: it is {segments} segments, is read from about as many droplets, and has {}. With {most} it comes \
                 back when {} of {DROPLETS_OF_USE} are lost. Add at most {more} to it",
                current.data_strand_count,
                DROPLETS_OF_USE - 1
            ));
        }
        let data = self.dna_read(filename)?;

        let result = self.dna_write_with_codec_config_impl(
            filename,
            &data,
            current.rs_parity_per_stripe,
            CodecKind::Fountain,
            Some((config, current.data_strand_count.saturating_add(additional_droplets))),
        );
        if result.is_ok() {
            self.dna_tag(filename, current.tags)?;
        }
        let archive_id = result.as_ref().ok().map(|write| write.file_id.clone());
        let detail = result
            .as_ref()
            .map(|write| {
                format!(
                    "extended to version {} with {} Fountain droplets",
                    write.version, write.data_strand_count
                )
            })
            .unwrap_or_else(|error| error.clone());
        self.record_audit(
            "extend-fountain",
            filename,
            archive_id,
            result.is_ok(),
            detail,
        );
        result
    }


    fn dna_write_with_codec_config_impl(
        &mut self,
        filename: &str,
        data: &[u8],
        redundancy: usize,
        codec_kind: CodecKind,
        extended_fountain: Option<(FountainConfig, usize)>,
    ) -> Result<WriteResult, String> {
        crate::pool_name::check(filename)?;
        // A write to an existing filename is a new version, not a
        // rejected duplicate -- `Catalog::register` (below) archives
        // whatever was current into that filename's history rather than
        // deleting it, so `dna_history`/`dna_read_version` can still
        // reach it. This file's own version number is one past whatever
        // was current (1 if this filename has never been written).
        let previous = self.catalog.get_by_name(filename).map(|f| (f.version, f.file_id.clone()));
        let next_version = previous.as_ref().map_or(Some(1), |(v, _)| v.checked_add(1)).ok_or_else(|| {
            format!("the pool's entry for '{filename}' cannot be right: it says version {}, and there is no number after that", u32::MAX)
        })?;

        // ── Layer 1: Codec ── encode binary → DNA strands
        if let Some(screened) = Screened::of(codec_kind) {
            screened.fits(data.len(), redundancy)?;
        }
        let (fountain_config, at_least) = match extended_fountain {
            Some((config, at_least)) => (Some(config), at_least),
            None => ((codec_kind == CodecKind::Fountain).then(FountainConfig::default), 0),
        };
        let encoded = self.encode_under_a_pair(data, codec_kind, redundancy, fountain_config.as_ref(), at_least)?;
        let Encoded { number, pair: primer_pair, codec, strands: data_strands, passed_over } = encoded;

        let data_strand_count = data_strands.len();

        // ── Layer 3: ECC ── compute RS parity strands
        let mut parity_strands: Vec<DnaStrand> = Vec::new();
        if redundancy > 0 && codec_kind == CodecKind::Hedges {
            parity_strands = hedges_parity_strands(data, data_strand_count, redundancy)?;
        } else if let Some(screened) = Screened::of(codec_kind).filter(|_| redundancy > 0) {
            parity_strands = screened.parity_strands(data, &data_strands, redundancy, &primer_pair)?;
        } else if redundancy > 0 {
            let rs = ReedSolomon::new(RsConfig::new(redundancy));

            // Each Reed-Solomon symbol is four consecutive bases of a data
            // strand, so a parity row has a quarter of a data strand's
            // length in symbols and, written back at 4 bases per byte, the
            // same length in bases. One base per symbol made parity strands
            // four times longer, and so about four times as likely to come
            // out of noisy reads wrong: on the measured low-fidelity array
            // channel, 55% of 648 nt parity strands for 162 nt ternary
            // strands survived consensus.
            let strand_bytes: Vec<Vec<u8>> = data_strands.iter()
                .map(|s| pack_bases(s.bases(), RS_BASES_PER_SYMBOL))
                .collect();

            let parity_bytes = rs.encode_block(&strand_bytes)
                .map_err(|e| format!("ECC encoding failed: {}", e))?;

            // Parity symbols span the full 0-255 range, so each is written
            // as 4 bases.
            for parity in &parity_bytes {
                parity_strands.push(DnaStrand::from_packed_bytes(parity));
            }
        }

        // ── Layer 4: Index ── tag each strand with primer pair. The untagged
        // ones go as they are tagged: a large file has no room for both.
        let tagged_data: Vec<DnaStrand> = data_strands.into_iter()
            .map(|s| primer_pair.tag_strand(&s))
            .collect();
        check_strands_hold(data, &tagged_data, &primer_pair, codec.as_ref())?;
        let tagged_parity: Vec<DnaStrand> = parity_strands.iter()
            .map(|s| primer_pair.tag_strand(s))
            .collect();

        // ── Layer 2: Synth (optional) ── simulate noise
        //
        // What the pool holds of a simulated file is the reads of its
        // strands. The number of the strand each is of is kept beside it for
        // measuring; `dna_read` looks at it only for a file whose reads were
        // left labelled (`labelled_reads`).
        //
        // Data and parity are one tube and go through one simulation. Apart,
        // each from the start of the same random stream, parity strand `i`
        // lost the reads data strand `i` lost.
        let all_tagged: Vec<DnaStrand> = tagged_data.into_iter().chain(tagged_parity).collect();
        let as_sequenced = self.simulate_noise && !self.labelled_reads && self.noise_config.gives_raw_reads();
        let entries: Vec<(DnaStrand, usize)> = if self.simulate_noise {
            simulated_reads(&self.noise_config, as_sequenced, &all_tagged).into_iter().map(|read| (read.sequence, read.source)).collect()
        } else {
            all_tagged.into_iter().enumerate().map(|(i, strand)| (strand, i)).collect()
        };

        // ── Compute content hash
        let mut hasher = Sha256::new();
        hasher.update(data);
        let hash = hasher.finalize();
        let content_hash = hash[..8].to_vec();

        // ── Timestamp
        let created_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        // ── Generate file ID (archive ID)
        // Hash of filename + content_hash + codec + profile + created_at +
        // primer pair. The time is in seconds, so two versions with one
        // content could share the rest; a pool gives each write a primer
        // pair of its own and never gives it again.
        let mut id_hasher = Sha256::new();
        id_hasher.update(filename.as_bytes());
        id_hasher.update(&content_hash);
        id_hasher.update(codec.name().as_bytes());
        let profile_str = if self.simulate_noise {
            self.noise_config.synthesis_profile.name()
        } else {
            "pristine"
        };
        id_hasher.update(profile_str.as_bytes());
        id_hasher.update(created_at.to_be_bytes());
        id_hasher.update(primer_pair.id.as_bytes());
        let id_hash = id_hasher.finalize();
        let file_id = format!("archive-{}", &id_hash.iter().map(|b| format!("{:02x}", b)).collect::<String>()[..16]);

        // ── Capacity check ── refuse before touching the pool at all if a
        // limit is set and this file's real, final strand set (post-codec,
        // post-ECC, post-noise-simulation -- the exact nucleotide count
        // that would actually be stored) would exceed it. Checked here
        // rather than against an upfront estimate from `data.len()`: the
        // codec/ECC/noise work above is pure, in-memory, and has no effect
        // on the persisted pool by itself, so there's no real cost to
        // computing the exact figure first -- only the actual insertion
        // below is the thing capacity is protecting.
        if let Some(max) = self.max_nucleotides {
            let incoming: usize = entries.iter().map(|(strand, _)| strand.len()).sum();
            let used = self.pool.total_nucleotides();
            if used + incoming > max {
                return Err(format!(
                    "pool capacity exceeded: storing '{}' needs {} more nucleotides, \
                     but only {} of {} remain ({} already used)",
                    filename, incoming, max.saturating_sub(used), max, used
                ));
            }
        }

        // ── Layer 5: VFS ── store in pool
        for (strand_index, (strand, source)) in entries.into_iter().enumerate() {
            let is_parity = source >= data_strand_count;
            let source_index = if is_parity { source - data_strand_count } else { source };
            self.pool.add_strand(PoolEntry { strand, file_id: file_id.clone(), strand_index, source_index, is_parity });
        }

        // Logical counts describe the file structure that was asked for
        // (data strands + requested parity), not the physical footprint
        // once coverage simulation multiplies strand copies -- that
        // physical total is what `dna_stat()`'s pool-wide numbers report,
        // by counting actual stored entries rather than these fields.
        let parity_count = parity_strands.len();
        let total_strands = data_strand_count + parity_count;
        let redundancy_ratio = if data_strand_count == 0 {
            0.0
        } else {
            total_strands as f64 / data_strand_count as f64
        };

        let simulation_assumptions = if self.simulate_noise {
            Some(SimulationAssumptions {
                seed: self.noise_config.seed,
                channel: self.noise_config.channel.name().to_string(),
                coverage_depth: self.noise_config.coverage_depth,
                copies: (self.noise_config.channel == Channel::Molecules).then_some(self.noise_config.copies),
                as_sequenced,
                synthesis_profile: self.noise_config.synthesis_profile.name().to_string(),
                sequencing_profile: self.noise_config.sequencing_profile.name().to_string(),
            })
        } else {
            None
        };

        let manifest = StorageManifest {
            archive_id: file_id.clone(),
            codec: codec.name().to_string(),
            profile: profile_str.to_string(),
            redundancy: parity_count,
            primer_set: primer_pair.id.clone(),
            index_strategy: "primer-addressing".to_string(),
            simulation_assumptions,
            created_at: created_at as i64,
            fountain_config,
            recovery_manifest: None,
        };

        // ── Register in catalog
        let dna_file = DnaFile {
            file_id: file_id.clone(),
            filename: filename.to_string(),
            size: data.len(),
            content_hash: content_hash.clone(),
            created_at,
            primer_id: primer_pair.id.clone(),
            data_strand_count,
            parity_strand_count: parity_count,
            rs_parity_per_stripe: redundancy,
            rs_bases_per_symbol: RS_BASES_PER_SYMBOL,
            codec: codec.name().to_string(),
            redundancy: redundancy_ratio,
            manifest: Some(manifest),
            manifest_history: Vec::new(),
            version: next_version,
            tags: Vec::new(),
        };
        self.catalog.register(dna_file);

        // ── Register in search engine. If this write superseded a
        // previous version, drop that version's own search entry first --
        // search should only ever surface the current version of a
        // filename, the same "one visible entry per name" principle
        // `Catalog::register` already applies to `list()`/`dna_stat()`.
        // The superseded strands/catalog entry stay fully intact in
        // `dna_history`; only the search index stops pointing at them.
        if let Some((_, old_file_id)) = &previous {
            self.search.remove_file(old_file_id);
        }
        self.search.register_file(FileMeta {
            file_id: file_id.clone(),
            filename: filename.to_string(),
            size: data.len(),
            content_hash,
            primer_id: primer_pair.id.clone(),
            strand_count: total_strands,
        });
        for pair in passed_over {
            let size = self.passed_over.entry(pair).or_default();
            *size = data.len().max(*size);
        }
        self.passed_over.remove(&number);
        self.primers_used = self.primers_used.max(number + 1);

        Ok(WriteResult {
            file_id,
            filename: filename.to_string(),
            data_size: data.len(),
            data_strand_count,
            parity_strand_count: parity_count,
            total_strand_count: total_strands,
            primer_id: primer_pair.id,
            codec: codec.name().to_string(),
            redundancy: redundancy_ratio,
            version: next_version,
        })
    }

    /// Encodes a file under a primer pair of its own. The bases of a pair can leave
    /// too few strands that are within the limits for a small Fountain file: that pair is
    /// passed over for the next, and is there for a file that it does suit. A larger
    /// file than the last it did not suit, or one in another codec, is tried with it.
    ///
    /// The constructor's `max_files` is an initial capacity hint, not a lifetime write
    /// limit: versioned writes and deleted archives still need distinct physical
    /// addresses, so the deterministic library expands before it is exhausted.
    fn encode_under_a_pair(&mut self, data: &[u8], codec_kind: CodecKind, redundancy: usize, fountain_config: Option<&FountainConfig>, at_least: usize) -> Result<Encoded, String> {
        let again = self.passed_over.iter().filter(|(_, size)| fountain_config.is_none() || data.len() > **size).map(|(pair, _)| *pair);
        let pairs: Vec<usize> = again.chain(self.primers_used..=self.primers_used.saturating_add(PAIRS_TRIED - 1)).collect();
        let (mut passed_over, mut last) = (Vec::new(), String::new());
        for number in pairs {
            self.ensure_primer_capacity(number)?;
            let pair = self.primers.assign_next(number).ok_or("failed to allocate a primer pair")?.clone();
            let codec = codec_kind.to_boxed(fountain_config.cloned(), data.len(), redundancy, &pair);
            match encode_for_pool(data, codec.as_ref(), fountain_config, at_least, &pair) {
                Ok(encoded) => return Ok(Encoded { number, pair, codec, strands: encoded.strands, passed_over }),
                Err(NotEncoded::WithThisPair(why)) => {
                    passed_over.push(number);
                    last = why;
                }
                Err(NotEncoded::AtAll(why)) => return Err(why),
            }
        }
        Err(format!("{last}, and so with each of {} primer pairs", passed_over.len()))
    }

    /// The primer pair that a store of `data` is planned with. Of the larger files every
    /// pair suits every one, and to choose their droplets twice takes long.
    pub(crate) fn pair_to_plan_with(&self, data: &[u8], fountain_config: Option<&FountainConfig>) -> Result<&PrimerPair, String> {
        const SMALL: usize = 1_024;
        let suits = |pair: &&PrimerPair| match fountain_config.filter(|_| data.len() <= SMALL) {
            Some(config) => !matches!(encode_for_pool(data, &FountainCodec::new(config.clone()), Some(config), 0, pair), Err(NotEncoded::WithThisPair(_))),
            None => true,
        };
        self.primers.primers.iter().find(suits).ok_or_else(|| "the pool has no primer pair to plan with".to_string())
    }

    /// Expand the deterministic primer sequence without changing any
    /// previously assigned address: the library goes on from where it
    /// stopped. The search engine receives the same expanded library so
    /// physical-address resolution remains consistent across both subsystems.
    fn ensure_primer_capacity(&mut self, number: usize) -> Result<(), String> {
        if number < self.primers.len() {
            return Ok(());
        }
        if number >= MOST_PRIMER_PAIRS {
            return Err(format!(
                "the pool has given out {} primer pairs, and there are {MOST_PRIMER_PAIRS} for one, so nothing more can be written to it, a new version included. \
                 Store in a new pool, another directory given with `--pool-dir`. The files in this one can still be read: `nucle retrieve` gets one out to store it there",
                number
            ));
        }

        let target = self
            .primers
            .len()
            .saturating_mul(2)
            .max(number.saturating_add(1))
            .clamp(MIN_PRIMER_CAPACITY, MOST_PRIMER_PAIRS);
        self.primers.grow(target);
        if self.primers.len() <= number {
            return Err(format!(
                "primer address space exhausted after {} assignments",
                number
            ));
        }

        self.search.primers = self.primers.clone();
        Ok(())
    }

    // -----------------------------------------------------------------------
    // dna_read — retrieve a file from DNA
    // -----------------------------------------------------------------------

    /// Read a file back from DNA storage.
    ///
    /// Full pipeline:
    /// 1. **Catalog**: look up file metadata
    /// 2. **CRISPR**: selectively retrieve strands by primer matching
    /// 3. **Primers**: untag strands (remove primer flanking regions)
    /// 4. **ECC**: RS decode to recover any missing strands
    /// 5. **Codec**: decode DNA → binary data
    pub fn dna_read(&mut self, filename: &str) -> Result<Vec<u8>, String> {
        // Looked up before the real read so a failure (corruption, missing
        // strands) still logs the archive_id the read was actually for --
        // this lookup can't be affected by anything dna_read_impl does,
        // since a read never removes or renames a catalog entry.
        let archive_id = self.catalog.get_by_name(filename).map(|f| f.file_id.clone());
        let result = self.dna_read_impl(filename);
        let detail = match &result {
            Ok(bytes) => format!("read {} bytes", bytes.len()),
            Err(e) => e.clone(),
        };
        self.record_audit("read", filename, archive_id, result.is_ok(), detail);
        result
    }

    /// Read a specific past version of `filename` -- the one `dna_write`
    /// reported as `version` in its `WriteResult`, or that `dna_history`
    /// lists -- rather than whatever is current. Runs the exact same
    /// decode pipeline as `dna_read`, just against a different catalog
    /// entry; `version` may name the current version too (equivalent to
    /// `dna_read`, just spelled explicitly).
    pub fn dna_read_version(&mut self, filename: &str, version: u32) -> Result<Vec<u8>, String> {
        let archive_id = self.catalog.get_version(filename, version).map(|f| f.file_id.clone());
        let result = self.dna_read_version_impl(filename, version);
        let detail = match &result {
            Ok(bytes) => format!("read {} bytes from version {}", bytes.len(), version),
            Err(e) => e.clone(),
        };
        self.record_audit("read", filename, archive_id, result.is_ok(), detail);
        result
    }

    /// Every version of `filename` that has ever existed, oldest first,
    /// ending with the current one -- the current version is included so
    /// callers don't need a separate `dna_stat`/`dna_list` lookup just to
    /// see where the chain ends. Empty result on a nonexistent filename.
    pub fn dna_history(&self, filename: &str) -> Vec<VersionInfo> {
        let mut versions: Vec<VersionInfo> = self.catalog.history(filename).iter().map(version_info).collect();
        if let Some(current) = self.catalog.get_by_name(filename) {
            let mut info = version_info(current);
            info.is_current = true;
            versions.push(info);
        }
        versions
    }

    /// Rename a file and its complete version chain. Physical strands,
    /// archive IDs, primers, and stored bytes are unchanged; only catalog and
    /// search metadata move to the new logical name.
    pub fn dna_rename(&mut self, old_name: &str, new_name: &str) -> Result<RenameResult, String> {
        let archive_id = self.catalog.get_by_name(old_name).map(|file| file.file_id.clone());
        let result = self.dna_rename_impl(old_name, new_name);
        let detail = match &result {
            Ok(rename) => format!(
                "renamed to '{}' with {} version(s)",
                rename.new_name, rename.versions_moved
            ),
            Err(error) => error.clone(),
        };
        self.record_audit("rename", old_name, archive_id, result.is_ok(), detail);
        result
    }

    fn dna_rename_impl(&mut self, old_name: &str, new_name: &str) -> Result<RenameResult, String> {
        crate::pool_name::check(new_name)?;
        let current = self
            .catalog
            .get_by_name(old_name)
            .ok_or_else(|| format!("file '{}' not found", old_name))?
            .clone();
        if self.files_lost().contains(&new_name) {
            return Err(format!(
                "by the audit log something was stored as '{new_name}' and is missed, and '{old_name}' would pass for it. Take another name, or delete '{new_name}' first, which \
                 says that it is not missed"
            ));
        }
        let versions_moved = self.catalog.history(old_name).len() + 1;

        self.catalog.rename(old_name, new_name)?;
        self.names_before.insert(old_name.to_string());
        if let Older::These(names) = &mut self.older {
            names.iter_mut().filter(|name| *name == old_name).for_each(|name| *name = new_name.to_string());
        }
        self.search.remove_file(&current.file_id);
        self.search.register_file(FileMeta {
            file_id: current.file_id.clone(),
            filename: new_name.to_string(),
            size: current.size,
            strand_count: current.total_strands(),
            content_hash: current.content_hash,
            primer_id: current.primer_id,
        });

        Ok(RenameResult {
            old_name: old_name.to_string(),
            new_name: new_name.to_string(),
            file_id: current.file_id,
            versions_moved,
        })
    }

    fn dna_read_impl(&mut self, filename: &str) -> Result<Vec<u8>, String> {
        // ── Layer 5: VFS ── look up file
        // Cloned (not borrowed) so the catalog can be mutably re-borrowed
        // below to persist the recovery manifest onto this object's entry.
        let dna_file = self.catalog.get_by_name(filename)
            .ok_or(format!("file '{}' not found", filename))?
            .clone();
        self.decode_dna_file(filename, &dna_file)
    }

    fn dna_read_version_impl(&mut self, filename: &str, version: u32) -> Result<Vec<u8>, String> {
        let dna_file = self.catalog.get_version(filename, version)
            .ok_or_else(|| format!("file '{}' has no version {}", filename, version))?
            .clone();
        self.decode_dna_file(filename, &dna_file)
    }

    /// The strands of a file that lie in the pool by their numbers: the
    /// strands themselves, or simulated reads that were left labelled.
    fn sorted_by_label(&self, filename: &str, dna_file: &DnaFile, primer_pair: &PrimerPair, pool_entries: &[&PoolEntry]) -> Result<StrandReads, String> {
        if self.crispr.retrieve(self.pool.all_strands(), primer_pair).target_strands.is_empty() {
            return Err(format!("CRISPR retrieval failed for file '{filename}': no strands amplified"));
        }
        // Dense: a strand no read of which arrived has an empty group.
        let mut data_groups: Vec<Vec<DnaStrand>> = vec![Vec::new(); dna_file.data_strand_count];
        let mut parity_groups: Vec<Vec<DnaStrand>> = vec![Vec::new(); dna_file.parity_strand_count];
        for entry in pool_entries {
            let Some(strand) = primer_pair.untag_strand(&entry.strand) else { continue };
            let groups = if entry.is_parity { &mut parity_groups } else { &mut data_groups };
            let Some(group) = groups.get_mut(entry.source_index) else { continue };
            // Most have one read, and a vector that grows makes room for four.
            if group.is_empty() {
                group.reserve_exact(1);
            }
            group.push(strand);
        }
        Ok(StrandReads::new(data_groups, parity_groups))
    }

    /// The reads of one file out of everything the tube gave, in the order it
    /// was read: its primers pick them, and what they hold says which strand
    /// each is of.
    fn reads_as_sequenced<'a>(&self, primer_pair: &PrimerPair, entry: &'a FileEntry, fountain_config: Option<&FountainConfig>) -> PoolReads<'a> {
        let mut entries: Vec<(u64, &PoolEntry)> = self.pool.entries().collect();
        entries.sort_unstable_by_key(|(id, _)| *id);
        let reads: Vec<&DnaStrand> = entries.into_iter().map(|(_, entry)| &entry.strand).collect();
        // Every file and version has had a pair of its own.
        let alone = self.primers_used < 2;
        PoolReads::find(&reads, primer_pair, entry, fountain_config, alone)
    }

    /// The real decode pipeline (retrieval → sorting → consensus/RS →
    /// codec decode → hash check), parameterized on an already-resolved
    /// `DnaFile` rather than always re-looking-up "whatever's current for
    /// this filename" -- shared by `dna_read_impl` (current version) and
    /// `dna_read_version_impl` (any version), since both need the exact
    /// same pipeline against different catalog entries.
    fn decode_dna_file(&mut self, filename: &str, dna_file: &DnaFile) -> Result<Vec<u8>, String> {
        let pool_entries = self.pool.get_file_strands(&dna_file.file_id);
        let longest = pool_entries.iter().map(|entry| entry.strand.len()).max().unwrap_or(0);
        if let Some(why) = dna_file.impossible(pool_entries.len(), longest) {
            return Err(why);
        }

        // ── Layer 4: Index ── the primers that pick the file's strands
        let primer_pair = self.primers.get(&dna_file.primer_id)
            .ok_or(format!("primer '{}' not found", dna_file.primer_id))?;

        // ── Layer 1: Codec ── set up ahead of the ECC step so its
        // validator can be reused as the ECC retry's ground-truth check
        // (see `retry_decode_within`'s doc comment).
        let codec_kind = CodecKind::from_codec_name(&dna_file.codec)
            .ok_or_else(|| format!("unknown codec '{}' recorded for this file", dna_file.codec))?;
        let fountain_config = dna_file
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.fountain_config.clone());
        let codec = codec_kind.to_boxed(fountain_config.clone(), dna_file.size, dna_file.rs_parity_per_stripe, primer_pair);
        let is_right = |file: &[u8]| Sha256::digest(file)[..8] == dna_file.content_hash;
        let consensus_method = if codec_kind == CodecKind::Hedges { "hedges-per-read-vote" } else { "majority-vote" };

        // The ways to sort the file's strands, the likeliest first, until one
        // gives the file's hash. What the pool says of its reads only sets the
        // order: the strands themselves and labelled reads lie there by their
        // numbers, and reads as sequenced have to be told by what they hold.
        let assumed = dna_file.manifest.as_ref().and_then(|manifest| manifest.simulation_assumptions.as_ref());
        let ways: &[Way] = match assumed.map(|assumed| assumed.as_sequenced) {
            Some(true) => &[Way::ByStart, Way::Rebuilt, Way::ByLabel],
            Some(false) => &[Way::ByLabel, Way::ByStart, Way::Rebuilt],
            None => &[Way::ByLabel],
        };
        let entry = file_entry(dna_file);
        let mut found: Option<PoolReads> = None;
        let mut first: Option<Attempt> = None;
        let mut nothing = None;
        let manifest = |sorted: &StrandReads, strands: &[Option<&DnaStrand>], way: Way, right: bool| {
            let reads = sorted.placed(strands);
            RecoveryManifest {
                observed_error_rate: observed_error_rate(&reads, strands),
                consensus_method: consensus_method.to_string(),
                sequencing_profile: if self.simulate_noise { self.noise_config.sequencing_profile.name() } else { "pristine" }.to_string(),
                recovered_strands: strands.iter().flatten().count(),
                ecc_success: right,
                // Real per-position signal: where correction actually changed
                // bases, derived from the strands themselves rather than a
                // profile estimate: one read of each against what came of it.
                observed_errors: ObservedErrors::between(one_read_of_each(&reads, strands.len()), strands.iter().copied()),
                reads_sorted_by: assumed.is_some().then(|| if way == Way::ByLabel { "labels" } else { "primers and contents" }.to_string()),
            }
        };
        for &way in ways {
            // Retries are for the way the pool says is right, and for the one
            // that has them all.
            let work = if way == ways[0] && way == Way::ByLabel { RETRY_WORK } else { RETRY_WORK / 32 };
            if way != Way::ByLabel && found.is_none() {
                found = Some(self.reads_as_sequenced(primer_pair, &entry, fountain_config.as_ref()));
            }
            let sorted = match (way, &found) {
                (Way::ByLabel, _) => self.sorted_by_label(filename, dna_file, primer_pair, &pool_entries),
                (_, Some(found)) if found.is_empty() => Err(format!("none of the pool's {} reads has the primers of file '{filename}'", self.pool.total_strands())),
                (Way::ByStart, Some(found)) => found.by_start().ok_or_else(String::new),
                (_, found) => {
                    let Some(found) = found else { continue };
                    let decoded = found.rebuilt(RETRY_WORK).ok().filter(|bytes| is_right(bytes));
                    if let Some(decoded) = decoded {
                        // What the reads were is told by writing it again.
                        let written = encode_for_pool(&decoded, codec.as_ref(), fountain_config.as_ref(), dna_file.data_strand_count, primer_pair)?.strands;
                        let recovery_manifest = manifest(&found.of_written(&written), &written.iter().map(Some).collect::<Vec<_>>(), way, true);
                        first = Some(Attempt { decoded: Ok(decoded), recovery_manifest, said: String::new() });
                        break;
                    }
                    Err(format!("{} reads have the primers of file '{filename}', and they do not decode to its hash, whichever way they are sorted", found.len()))
                }
            };
            let sorted = match sorted {
                Ok(sorted) => sorted,
                Err(why) => {
                    nothing = nothing.or(Some(why).filter(|why| !why.is_empty()));
                    continue;
                }
            };

            // The file, once some strands have given it.
            let mut right = None;
            let is_valid = |strands: &[Slot], many: bool| -> bool {
                let strands: Vec<DnaStrand> = strands.iter().flatten().map(|strand| strand.as_ref().clone()).collect();
                if strands.is_empty() {
                    return false;
                }
                let collection = StrandCollection::from_strands(strands, dna_file.size);
                right = codec.decode_right(&collection, many, &is_right);
                right.is_some()
            };

            // What was tried, for the error when the file does not come back.
            let mut retries = String::new();
            // ── Layer 3: ECC ── consensus-vote the reads of each strand, then
            // Reed-Solomon over the consensus results (see
            // `nucle_ecc::pipeline::consensus_then_rs_decode` for why this is
            // what actually lets redundancy help under substitution-heavy
            // noise, which RS alone cannot). One slot per data strand, empty
            // where nothing could be restored.
            let recovered: Recovered = if codec_kind == CodecKind::Hedges {
                let (data, parity) = (sorted.data.len(), sorted.parity.len());
                let hedges = hedges_codec_for(data, parity);
                let rows = hedges_decode_rows(&hedges, &sorted.data.iter().chain(&sorted.parity).map(Vec::as_slice).collect::<Vec<_>>());
                let recovered = hedges_correct_rows(&hedges, &rows, data, dna_file.rs_parity_per_stripe);
                // Those that do not decode take the longest.
                if let (Way::ByStart, Some(found)) = (way, &mut found) {
                    found.keep(rows);
                }
                recovered
            } else if let Some(screened) = Screened::of(codec_kind) {
                let limit = RetryLimit { work, per_check: 1_000 * dna_file.data_strand_count as u64, spare: 0 };
                let (retried, file) = screened.read((&sorted.data, &sorted.parity), dna_file.size, dna_file.rs_parity_per_stripe, limit, &is_right);
                if !retried.valid {
                    retries = format!("; {retried}");
                }
                right = file;
                retried.recovered
            } else {
                let rs_config = match sorted.parity.len() {
                    0 => RsConfig::new(0),
                    _ => RsConfig::new(dna_file.rs_parity_per_stripe).with_bases_per_symbol(dna_file.rs_bases_per_symbol),
                };
                // The codec and the file's size say how long each strand is,
                // which strands that were lost cannot.
                let lengths: Option<Vec<usize>> = (0..dna_file.data_strand_count).map(|i| codec.strand_length(dna_file.size, i)).collect();
                let layout = StrandLayout { rs_config, data_lengths: lengths.as_deref() };
                // What decoding and hashing the file takes. Of a Fountain file's
                // droplets, one in twenty is a sum over half the file.
                let strands = dna_file.data_strand_count as u64;
                let per_check = if codec_kind == CodecKind::Fountain { 1_500 * strands + strands * strands } else { 1_000 * strands };
                let spare = dna_file.data_strand_count - codec.strands_needed(dna_file.size, dna_file.data_strand_count);
                let retried = retry_decode_within(&sorted.data, &sorted.parity, layout, RetryLimit { work, per_check, spare }, is_valid);
                if !retried.valid {
                    retries = format!("; {retried}");
                }
                retried.recovered
            };

            let failures = recovered.failures();
            let recovery_manifest = manifest(&sorted, &recovered.strands.iter().map(Option::as_deref).collect::<Vec<_>>(), way, right.is_some());
            let decoded = match right {
                _ if recovery_manifest.recovered_strands == 0 => Err(format!("no data strands after ECC decode{failures}")),
                Some(decoded) => Ok(decoded),
                None => {
                    let strands = recovered.strands.into_iter().flatten().map(Cow::into_owned).collect();
                    codec.decode(&StrandCollection::from_strands(strands, dna_file.size)).map_err(|e| format!("codec decoding failed: {e}{failures}{retries}"))
                }
            };
            let right = decoded.as_ref().is_ok_and(|decoded| is_right(decoded));
            // What is said of a file that does not come back is of the way it
            // was most likely to.
            if right || first.is_none() {
                first = Some(Attempt { decoded, recovery_manifest: RecoveryManifest { ecc_success: right, ..recovery_manifest }, said: format!("{failures}{retries}") });
            }
            if right {
                break;
            }
        }
        let Some(Attempt { decoded, recovery_manifest, said }) = first else {
            return Err(nothing.unwrap_or_else(|| "no reads were sorted".to_string()));
        };
        let decoded = decoded?;
        let ecc_success = recovery_manifest.ecc_success;

        // Persist onto this object's own storage manifest (keyed by its
        // archive_id via the catalog entry, current or historical --
        // `get_version_mut` resolves either), not session-global state —
        // so reading a different file, or a different version of this
        // one, afterward can't clobber this one's history.
        if let Some(file) = self.catalog.get_version_mut(filename, dna_file.version) {
            let id = file.file_id.clone();
            if let Some(manifest) = file.manifest.as_mut().filter(|m| m.recovery_manifest.as_ref() != Some(&recovery_manifest)) {
                self.reads.push((id, recovery_manifest.clone()));
                manifest.recovery_manifest = Some(recovery_manifest);
            }
        }

        if !ecc_success {
            return Err(format!(
                "content hash mismatch: data may be corrupted (expected {:?}, got {:?}){said}",
                &dna_file.content_hash, &Sha256::digest(&decoded)[..8]
            ));
        }

        Ok(decoded)
    }

    // -----------------------------------------------------------------------
    // dna_stat — pool and file statistics
    // -----------------------------------------------------------------------

    /// The pool's self-describing header (see `nucle_codec::bootstrap`):
    /// every current file with its codec, size, version, strand counts and
    /// hash prefix, so a reader holding only the strands can find out how
    /// the rest were written.
    pub fn archive_header(&self) -> nucle_codec::bootstrap::ArchiveHeader {
        use nucle_codec::bootstrap::ArchiveHeader;
        let mut files: Vec<&DnaFile> = self.catalog.list();
        files.retain(|file| crate::pool_name::check_length(&file.filename).is_ok());
        files.sort_by(|a, b| a.filename.cmp(&b.filename));
        let entries: Vec<FileEntry> = files.iter().map(|f| file_entry(f)).collect();
        // The default codec is the one most files use.
        let mut counts = [0usize; 5];
        for e in &entries {
            counts[(e.codec as usize).min(4)] += 1;
        }
        let codec = (1..5).max_by_key(|&c| counts[c]).unwrap_or(1) as u8;
        ArchiveHeader {
            codec,
            strand_len: self.pool.avg_strand_length().round().clamp(0.0, u16::MAX as f64) as u16,
            rs_parity: files.iter().map(|f| f.rs_parity_per_stripe).max().unwrap_or(0).min(u8::MAX as usize) as u8,
            files: entries,
        }
    }

    /// Every stored strand, header strands first, for export.
    pub fn strands_with_header(&self) -> Result<Vec<DnaStrand>, String> {
        let mut out = crate::header::header_strands(&self.archive_header())?;
        out.extend(self.pool.all_strands().into_iter().cloned());
        Ok(out)
    }

    /// Get comprehensive pool statistics.
    pub fn dna_stat(&self) -> PoolStatus {
        PoolStatus {
            file_count: self.catalog.len(),
            total_strands: self.pool.total_strands(),
            data_strands: self.pool.total_data_strands(),
            parity_strands: self.pool.total_parity_strands(),
            total_nucleotides: self.pool.total_nucleotides(),
            avg_strand_length: self.pool.avg_strand_length(),
            redundancy: self.pool.redundancy_ratio(),
            encrypted: self.is_encrypted(),
            files: self.catalog.list().iter().map(|f| file_info(f)).collect(),
        }
    }

    /// Lists files whose name starts with `prefix` (an empty prefix lists
    /// everything) -- a directory-listing-style view over the catalog's
    /// flat, path-string namespace (e.g. `dna_list("docs/")` after storing
    /// under names like `"docs/report.txt"`; see `Catalog::list_prefixed`).
    pub fn dna_list(&self, prefix: &str) -> Vec<FileInfo> {
        self.catalog.list_prefixed(prefix).iter().map(|f| file_info(f)).collect()
    }

    // -----------------------------------------------------------------------
    // dna_delete — remove a file
    // -----------------------------------------------------------------------

    /// Delete a file from DNA storage. Removes strands, catalog entry, and search index.
    pub fn dna_delete(&mut self, filename: &str) -> Result<DeleteResult, String> {
        // Looked up before the real delete: once dna_delete_impl succeeds,
        // the catalog entry (and its file_id) is gone, so this is the only
        // point the archive_id is still available to attach to the event.
        let archive_id = self.catalog.get_by_name(filename).map(|f| f.file_id.clone());
        let result = self.dna_delete_impl(filename);
        let detail = match &result {
            Ok(r) if r.versions_removed > 1 => format!(
                "removed {} strands across all {} versions",
                r.strands_removed, r.versions_removed
            ),
            Ok(r) => format!("removed {} strands", r.strands_removed),
            Err(e) => e.clone(),
        };
        self.is_settled(filename, result.is_ok());
        self.record_audit("delete", filename, archive_id, result.is_ok(), detail);
        result
    }

    fn dna_delete_impl(&mut self, filename: &str) -> Result<DeleteResult, String> {
        if !self.catalog.contains_name(filename) {
            // Of one that was lost only the word is left that it is missing.
            let lost = self.files_lost().contains(&filename);
            let none = DeleteResult { filename: filename.to_string(), strands_removed: 0, versions_removed: 0 };
            return if lost { Ok(none) } else { Err(format!("file '{}' not found", filename)) };
        }

        // Deleting a filename removes its whole version chain -- there's
        // no "delete just the current version, keep the history" concept
        // here, since a history entry with no current version to point
        // back to would be an orphan nothing else in this crate expects.
        let versions = self.catalog.take_all_versions(filename);
        self.names_before.insert(filename.to_string());
        self.deleted = true;
        let mut strands_removed = 0;
        for version in &versions {
            strands_removed += self.pool.remove_file(&version.file_id);
            self.search.remove_file(&version.file_id);
        }

        Ok(DeleteResult {
            filename: filename.to_string(),
            strands_removed,
            versions_removed: versions.len(),
        })
    }

    // -----------------------------------------------------------------------
    // dna_search — search for files
    // -----------------------------------------------------------------------

    /// Search for files matching a query.
    pub fn dna_search(&self, query: &str, top_k: usize) -> Vec<SearchResult> {
        self.search.search(query, top_k)
    }

    // -----------------------------------------------------------------------
    // dna_scan — proactive integrity scanning across the whole pool
    // -----------------------------------------------------------------------

    /// Proactively scans every file whose name starts with `prefix` (an
    /// empty prefix scans everything, matching `dna_list`'s own
    /// convention) for silent corruption, rather than waiting to
    /// discover it passively on the next `dna_read`. For each file:
    /// records how many strands the pool actually holds for it versus
    /// how many `DnaFile::total_strands()` says it should (catches
    /// strands that vanished outside the normal `dna_delete` path), then
    /// attempts a real `dna_read` -- the same decode/consensus/
    /// hash-check pipeline retrieve itself uses -- to catch corruption
    /// *within* an otherwise-complete strand set that only ECC/consensus
    /// can actually detect. See `nucle_vfs::scan`'s own doc comment for
    /// why this reuses `dna_read` rather than a separate, side-effect-free
    /// pipeline.
    pub fn dna_scan(&mut self, prefix: &str) -> crate::scan::ScanReport {
        let filenames: Vec<String> = self.catalog.list_prefixed(prefix).iter().map(|f| f.filename.clone()).collect();
        self.dna_scan_files(&filenames)
    }

    /// [`Self::dna_scan`] of the files with these names.
    pub fn dna_scan_files(&mut self, filenames: &[String]) -> crate::scan::ScanReport {
        let mut results = Vec::with_capacity(filenames.len());
        let mut healthy = 0usize;

        for filename in filenames {
            let Some((file_id, expected_strands)) = self.catalog.get_by_name(filename)
                .map(|f| (f.file_id.clone(), f.total_strands()))
            else {
                // Removed by something else mid-scan (e.g. a concurrent
                // delete) -- skip rather than report a bogus result for a
                // file that no longer exists.
                continue;
            };
            let present_strands = self.pool.get_file_strands(&file_id).len();

            let (recoverable, detail) = match self.dna_read(filename) {
                Ok(_) => (true, "recovered successfully".to_string()),
                Err(e) => (false, e),
            };
            if recoverable {
                healthy += 1;
            }

            results.push(crate::scan::FileScanResult {
                filename: filename.clone(),
                file_id,
                expected_strands,
                present_strands,
                recoverable,
                detail,
            });
        }

        let corrupted = results.len() - healthy;
        crate::scan::ScanReport {
            total_files: results.len(),
            healthy,
            corrupted,
            results,
        }
    }
}

// ---------------------------------------------------------------------------
// Result Types
// ---------------------------------------------------------------------------

/// Result of a dna_write operation.
#[derive(Debug, Clone, Serialize)]
pub struct WriteResult {
    pub file_id: String,
    pub filename: String,
    pub data_size: usize,
    pub data_strand_count: usize,
    pub parity_strand_count: usize,
    pub total_strand_count: usize,
    pub primer_id: String,
    pub codec: String,
    pub redundancy: f64,
    /// This write's version number for `filename` -- 1 the first time it's
    /// written, incremented on every write that reuses an existing name
    /// instead of being rejected. See `NucleOS::dna_history`/`dna_read_version`.
    pub version: u32,
}

/// Result of a metadata-only rename operation.
#[derive(Debug, Clone, Serialize)]
pub struct RenameResult {
    pub old_name: String,
    pub new_name: String,
    pub file_id: String,
    pub versions_moved: usize,
}

impl fmt::Display for WriteResult {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Stored '{}' ({} bytes → {} data + {} parity = {} strands, \
             {:.2}× redundancy, primer={}, version={})",
            self.filename,
            self.data_size,
            self.data_strand_count,
            self.parity_strand_count,
            self.total_strand_count,
            self.redundancy,
            self.primer_id,
            self.version
        )
    }
}

/// Result of a dna_delete operation. Deleting a filename removes its
/// *entire* version chain, not just the current version -- `strands_removed`
/// and `versions_removed` both total across every version that existed.
#[derive(Debug, Clone, Serialize)]
pub struct DeleteResult {
    pub filename: String,
    pub strands_removed: usize,
    pub versions_removed: usize,
}

/// A file summary in pool status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInfo {
    pub filename: String,
    pub size: usize,
    pub data_strands: usize,
    pub parity_strands: usize,
    pub total_strands: usize,
    pub codec: String,
    pub redundancy: f64,
    pub manifest: Option<StorageManifest>,
}

/// Shared by `dna_stat`/`dna_list` so both build a `FileInfo` the same way.
fn file_info(f: &DnaFile) -> FileInfo {
    FileInfo {
        filename: f.filename.clone(),
        size: f.size,
        data_strands: f.data_strand_count,
        parity_strands: f.parity_strand_count,
        total_strands: f.total_strands(),
        codec: f.codec.clone(),
        redundancy: f.redundancy,
        manifest: f.manifest.clone(),
    }
}

/// A single version's summary, as returned by `dna_history`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionInfo {
    pub version: u32,
    pub file_id: String,
    pub size: usize,
    pub created_at: u64,
    pub codec: String,
    pub redundancy: f64,
    pub is_current: bool,
}

/// Shared by `dna_history`'s history-entries and current-entry cases so
/// both build a `VersionInfo` the same way; `is_current` is filled in by
/// the caller since a bare `&DnaFile` can't tell which catalog list it
/// came from.
fn version_info(f: &DnaFile) -> VersionInfo {
    VersionInfo {
        version: f.version,
        file_id: f.file_id.clone(),
        size: f.size,
        created_at: f.created_at,
        codec: f.codec.clone(),
        redundancy: f.redundancy,
        is_current: false,
    }
}

/// Pool status report.
#[derive(Debug, Clone, Serialize)]
pub struct PoolStatus {
    pub file_count: usize,
    pub total_strands: usize,
    pub data_strands: usize,
    pub parity_strands: usize,
    pub total_nucleotides: usize,
    pub avg_strand_length: f64,
    pub redundancy: f64,
    pub encrypted: bool,
    pub files: Vec<FileInfo>,
}

impl fmt::Display for PoolStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "╔══════════════════════════════════════╗")?;
        writeln!(f, "║         NucleOS Pool Status          ║")?;
        writeln!(f, "╠══════════════════════════════════════╣")?;
        writeln!(f, "║ Files:          {:>6}               ║", self.file_count)?;
        writeln!(f, "║ Total strands:  {:>6}               ║", self.total_strands)?;
        writeln!(f, "║ Data strands:   {:>6}               ║", self.data_strands)?;
        writeln!(f, "║ Parity strands: {:>6}               ║", self.parity_strands)?;
        writeln!(f, "║ Nucleotides:    {:>6}               ║", self.total_nucleotides)?;
        writeln!(f, "║ Avg strand len: {:>6.0} nt            ║", self.avg_strand_length)?;
        writeln!(f, "║ Redundancy:     {:>5.2}×              ║", self.redundancy)?;
        writeln!(f, "║ Encrypted:      {:>6}               ║", if self.encrypted { "yes" } else { "no" })?;
        writeln!(f, "╟──────────────────────────────────────╢")?;
        writeln!(f, "║ Files:                               ║")?;
        for fi in &self.files {
            if let Some(ref m) = fi.manifest {
                let id_short = if m.archive_id.len() > 12 { &m.archive_id[..12] } else { &m.archive_id };
                writeln!(
                    f,
                    "║   {} (ID: {}, {} B, {}d+{}p strands, {:.1}×)",
                    fi.filename, id_short, fi.size, fi.data_strands, fi.parity_strands, fi.redundancy
                )?;
            } else {
                writeln!(
                    f,
                    "║   {} ({} B, {}d+{}p strands, {:.1}×)",
                    fi.filename, fi.size, fi.data_strands, fi.parity_strands, fi.redundancy
                )?;
            }
        }
        writeln!(f, "╚══════════════════════════════════════╝")?;
        for fi in &self.files {
            if let Some(r) = fi.manifest.as_ref().and_then(|m| m.recovery_manifest.as_ref()) {
                writeln!(f, "\n--- Recovery Manifest: {} ---", fi.filename)?;
                writeln!(f, "Observed Error Rate: {:.4}%", r.observed_error_rate * 100.0)?;
                writeln!(f, "Consensus Method:    {}", r.consensus_method)?;
                writeln!(f, "Sequencing Profile:  {}", r.sequencing_profile)?;
                if let Some(how) = &r.reads_sorted_by {
                    writeln!(f, "Reads Sorted By:     {how}")?;
                }
                writeln!(f, "Recovered Strands:   {}", r.recovered_strands)?;
                writeln!(f, "ECC Success:         {}", r.ecc_success)?;
                if r.observed_errors.strands > 0 {
                    writeln!(f, "Positions w/ errors: {} of {}", r.observed_errors.strands_with_errors, r.observed_errors.strands)?;
                }
            }
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // ── Basic roundtrip ──

    /// Whatever the encoder gave, a write whose strands do not hold the file
    /// is refused before the pool or the catalog changes.
    #[test]
    fn strands_that_do_not_hold_the_file_are_refused() {
        let os = NucleOS::new(10);
        let pair = os.primers.assign_next(0).unwrap();
        for kind in CodecKind::ALL {
            let config = (kind == CodecKind::Fountain).then(FountainConfig::default);
            let codec = kind.to_boxed(config.clone(), 83, 0, pair);
            let data = b"three strands or more, whichever codec writes them, so that one can go missing here".to_vec();
            let encoded = encode_for_pool(&data, codec.as_ref(), config.as_ref(), 0, pair).unwrap();
            let tagged: Vec<DnaStrand> = encoded.strands.iter().map(|s| pair.tag_strand(s)).collect();
            check_strands_hold(&data, &tagged, pair, codec.as_ref()).unwrap();
            // Fountain survives two losses, so take more than it can spare.
            let kept = if kind == CodecKind::Fountain { 4 } else { tagged.len() - 1 };
            let err = check_strands_hold(&data, &tagged[..kept], pair, codec.as_ref()).unwrap_err();
            assert!(err.starts_with("nothing was stored"), "{err}");
            let err = check_strands_hold(b"another file", &tagged, pair, codec.as_ref()).unwrap_err();
            assert!(err.starts_with("nothing was stored"), "{err}");
            let untagged = check_strands_hold(&data, &encoded.strands, pair, codec.as_ref()).unwrap_err();
            assert!(untagged.contains("primers were not found"), "{untagged}");
        }
    }

    #[test]
    fn a_stored_fountain_file_survives_any_two_lost_droplets_without_parity() {
        for (k, size) in [1usize, 16, 40, 100].into_iter().enumerate() {
            let data: Vec<u8> = (0..size).map(|i| (i * 89 + k) as u8).collect();
            let mut os = NucleOS::new(10);
            let written = os.dna_write_with_codec("f", &data, 0, CodecKind::Fountain).unwrap();
            let ids = os.pool.get_file_strand_ids(&written.file_id);
            for a in 0..ids.len() {
                for b in a + 1..ids.len() {
                    let whole = os.pool.clone();
                    assert!(os.pool.remove_strand(ids[a]) && os.pool.remove_strand(ids[b]));
                    assert_eq!(os.dna_read("f").as_ref(), Ok(&data), "{size} bytes without droplets {a} and {b}");
                    os.pool = whole;
                }
            }
        }
    }

    #[test]
    fn files_and_parity_past_a_codecs_strand_numbers_are_refused_with_the_limit() {
        let mut os = NucleOS::new(10);
        let refused = |os: &mut NucleOS, size: usize, parity: usize, codec: CodecKind| {
            let err = os.dna_write_with_codec("f", &vec![5; size], parity, codec).unwrap_err();
            assert!(os.dna_list("").is_empty() && os.dna_stat().total_strands == 0, "a refused write left something behind");
            err
        };
        // 256 stripes of 254 data strands and 2 of parity.
        let err = refused(&mut os, 2_210_813, 2, CodecKind::YinYangScreened);
        assert!(err.contains("parity included") && err.contains("up to 2210812 bytes"), "{err}");
        let err = refused(&mut os, 2_228_221, 0, CodecKind::YinYangScreened);
        assert!(err.contains("up to 2228220 bytes"), "{err}");
        let err = refused(&mut os, 2_326_525, 2, CodecKind::YinYang);
        assert!(err.contains("up to 2326524 bytes") && err.contains("ternary"), "{err}");
        for codec in [CodecKind::Ternary, CodecKind::Hedges, CodecKind::TernaryScreened, CodecKind::YinYangScreened] {
            let err = refused(&mut os, 100, 256, codec);
            assert!(err.contains("at most 255 parity strands"), "{err}");
        }
    }

    /// More wrong strands than the parity can mend: the read fails, and says
    /// how far it went.
    #[test]
    fn a_read_that_gives_up_says_what_it_tried() {
        for parity in [0, 2] {
            let mut os = NucleOS::new(10);
            let data: Vec<u8> = (0..200).map(|i| (i * 31 % 251) as u8).collect();
            let written = os.dna_write("f", &data, parity).unwrap();
            for id in os.pool.get_file_strand_ids(&written.file_id).into_iter().take(4) {
                let mut entry = os.pool.get_strand(id).unwrap().clone();
                let mut bases = entry.strand.bases().to_vec();
                bases[60..80].reverse();
                entry.strand = DnaStrand::new(bases);
                assert!(os.pool.remove_strand(id));
                os.pool.add_strand(entry);
            }
            let err = os.dna_read("f").unwrap_err();
            let expected = if parity == 0 { "no parity to correct it with" } else { "every retry there is" };
            assert!(err.contains(expected), "{err}");
        }
    }

    #[test]
    fn test_write_read_no_ecc() {
        let mut os = NucleOS::new(10);
        let data = b"Hello, NucleOS! No ECC roundtrip test.";

        let result = os.dna_write("hello.txt", data, 0).unwrap();
        assert_eq!(result.parity_strand_count, 0);
        assert!((result.redundancy - 1.0).abs() < 0.01);

        let recovered = os.dna_read("hello.txt").unwrap();
        assert_eq!(recovered, data.to_vec());
    }

    #[test]
    fn test_write_read_with_ecc() {
        let mut os = NucleOS::new(10);
        let data = b"Hello, NucleOS! With RS ECC parity strands.";

        let result = os.dna_write("ecc.txt", data, 4).unwrap();
        assert_eq!(result.parity_strand_count, 4);
        assert!(result.redundancy > 1.0);

        let recovered = os.dna_read("ecc.txt").unwrap();
        assert_eq!(recovered, data.to_vec());
    }

    // ── Capacity limits ──

    #[test]
    fn unlimited_by_default_matches_todays_behavior() {
        let mut os = NucleOS::new(10);
        assert_eq!(os.max_nucleotides(), None);
        // A reasonably large write still succeeds with no limit configured.
        assert!(os.dna_write("big.bin", &vec![0u8; 5000], 2).is_ok());
    }

    #[test]
    fn a_write_that_would_exceed_capacity_is_refused_before_touching_the_pool() {
        let mut os = NucleOS::new(10);
        os.set_max_nucleotides(Some(100));
        let before = os.pool.total_nucleotides();

        let result = os.dna_write("too_big.bin", &vec![0u8; 5000], 2);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("capacity exceeded"));

        // Nothing was added to the pool, and no catalog entry exists --
        // the refusal must be all-or-nothing, not a partial write.
        assert_eq!(os.pool.total_nucleotides(), before);
        assert!(os.catalog.get_by_name("too_big.bin").is_none());
    }

    #[test]
    fn a_write_that_fits_within_capacity_still_succeeds() {
        let mut os = NucleOS::new(10);
        // Establish real headroom by measuring one write's actual cost, so
        // this test doesn't hardcode a nucleotide count that could drift
        // if the codec's own encoding ratio ever changes.
        let mut probe = NucleOS::new(10);
        probe.dna_write("probe.bin", b"small file", 1).unwrap();
        let one_files_nucleotides = probe.pool.total_nucleotides();

        os.set_max_nucleotides(Some(one_files_nucleotides * 3));
        assert!(os.dna_write("fits.bin", b"small file", 1).is_ok());
    }

    #[test]
    fn set_max_nucleotides_persists_and_is_enforced_after_reopening() {
        let dir = scratch_pool_dir("capacity_persists");
        let _ = std::fs::remove_dir_all(&dir);

        {
            let mut os = NucleOS::open(&dir, 10).unwrap();
            os.set_max_nucleotides(Some(50));
            os.persist(&dir).unwrap();
        }

        let mut reopened = NucleOS::open(&dir, 10).unwrap();
        assert_eq!(reopened.max_nucleotides(), Some(50));
        let result = reopened.dna_write("too_big.bin", &vec![0u8; 5000], 2);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("capacity exceeded"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn clearing_the_capacity_limit_removes_the_restriction() {
        let mut os = NucleOS::new(10);
        os.set_max_nucleotides(Some(1));
        assert!(os.dna_write("blocked.bin", &vec![0u8; 5000], 2).is_err());

        os.set_max_nucleotides(None);
        assert!(os.dna_write("now_fine.bin", &vec![0u8; 5000], 2).is_ok());
    }

    // ── System-wide audit log ──

    #[test]
    fn an_ephemeral_new_instance_never_touched_a_pool_dir_logs_nothing() {
        let mut os = NucleOS::new(10);
        os.dna_write("a.txt", b"data", 0).unwrap();
        os.dna_read("a.txt").unwrap();
        os.dna_delete("a.txt").unwrap();
        // No pool_dir was ever set, so there's nowhere real to have logged
        // to -- this just proves record_audit's no-op path doesn't panic
        // or otherwise misbehave for the common in-memory-only case.
    }

    #[test]
    fn a_successful_write_read_and_delete_each_append_one_event() {
        let dir = scratch_pool_dir("audit_happy_path");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.dna_write("a.txt", b"hello audit log", 0).unwrap();
        os.dna_read("a.txt").unwrap();
        os.dna_delete("a.txt").unwrap();
        os.persist(&dir).unwrap();

        let events = crate::audit::read_events(&dir).unwrap();
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].operation, "write");
        assert!(events[0].success);
        assert!(events[0].archive_id.is_some());
        assert_eq!(events[1].operation, "read");
        assert!(events[1].success);
        assert_eq!(events[2].operation, "delete");
        assert!(events[2].success);
        // The delete event -- and its archive_id -- is the file's only
        // remaining trace once the catalog entry itself is gone.
        assert_eq!(events[2].archive_id, events[0].archive_id);
        assert!(os.catalog.get_by_name("a.txt").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_operation_still_appends_an_event() {
        let dir = scratch_pool_dir("audit_failure_path");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        assert!(os.dna_read("does_not_exist.txt").is_err());

        let events = crate::audit::read_events(&dir).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].operation, "read");
        assert!(!events[0].success);
        assert!(events[0].archive_id.is_none());
        assert!(events[0].detail.contains("not found"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_migration_logs_as_a_read_and_versioned_write_trail() {
        let dir = scratch_pool_dir("audit_migration");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.dna_write("m.txt", b"migrate me", 1).unwrap();
        crate::migrate::migrate_object(&mut os, "m.txt", Some(3), None).unwrap();
        os.persist(&dir).unwrap();

        let events = crate::audit::read_events(&dir).unwrap();
        // 1 initial write, then migrate's own read + versioned write.
        assert_eq!(events.len(), 3);
        assert_eq!(
            events.iter().map(|e| e.operation.as_str()).collect::<Vec<_>>(),
            vec!["write", "read", "write"]
        );
        assert!(events.iter().all(|e| e.success));
        assert!(events.iter().all(|e| e.filename == "m.txt"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Encryption at rest ──

    /// Two files saved one after the other, and the state in plain text.
    fn pool_to_encrypt(name: &str) -> (std::path::PathBuf, Vec<u8>) {
        let dir = scratch_pool_dir(name);
        let _ = std::fs::remove_dir_all(&dir);
        for name in ["one.txt", "two.txt"] {
            let mut os = NucleOS::open(&dir, 10).unwrap();
            os.dna_write(name, name.as_bytes(), 1).unwrap();
            os.persist(&dir).unwrap();
        }
        let state = std::fs::read(dir.join(STATE_FILE_NAME)).unwrap();
        (dir, state)
    }

    /// Whether the pool opens with its key and has both files in it.
    fn has_both(dir: &std::path::Path) -> bool {
        let mut os = NucleOS::open_encrypted(dir, 10, "a passphrase").unwrap();
        ["one.txt", "two.txt"].iter().all(|name| os.dna_read(name).unwrap() == name.as_bytes())
    }

    /// `encrypt-pool` and `decrypt-pool` cut off at each point between two
    /// writes. The pool opens with its key, the next save encrypts it, and from
    /// then on the plain state that was there is refused like a stranger's.
    #[test]
    fn a_change_of_encryption_that_was_cut_off_does_not_cost_the_pool() {
        let previous = nucle_durable::previous_path(std::path::Path::new(STATE_FILE_NAME));
        for cut in ["key written", "state encrypted", "plain state announced", "state decrypted", "both decrypted"] {
            let (dir, plain) = pool_to_encrypt("cut_off");
            let older = std::fs::read(dir.join(&previous)).unwrap();
            if cut == "key written" {
                crate::crypto::create_key_file_for(&dir, "a passphrase", &crate::crypto::plain_states_in(&dir)).unwrap();
            } else {
                NucleOS::open(&dir, 10).unwrap().enable_encryption(&dir, "a passphrase").unwrap();
            }
            let dek = crate::crypto::unlock_key_file(&dir, "a passphrase").unwrap();
            let encrypted = std::fs::read(dir.join(STATE_FILE_NAME)).unwrap();
            match cut {
                "key written" => {}
                "state encrypted" => {
                    crate::crypto::allow_plain(&dir, &dek, &[older.clone(), plain.clone()]).unwrap();
                    std::fs::write(dir.join(&previous), &older).unwrap();
                }
                _ => {
                    NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap().persist_inner(&dir, None, Previous::Rewrite).unwrap();
                    if cut != "both decrypted" {
                        std::fs::write(dir.join(&previous), &encrypted).unwrap();
                    }
                    if cut == "plain state announced" {
                        std::fs::write(dir.join(STATE_FILE_NAME), &encrypted).unwrap();
                    }
                }
            }
            assert!(NucleOS::open(&dir, 10).is_err(), "{cut}: opened without the key");
            assert!(has_both(&dir), "{cut}");
            let mut os = NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap();
            os.dna_write("three.txt", b"3", 1).unwrap();
            os.persist(&dir).unwrap();
            assert!(has_both(&dir), "{cut}");
            assert!(crate::crypto::plain_states_in(&dir).is_empty(), "{cut}: a state stayed in plain text");
            std::fs::write(dir.join(STATE_FILE_NAME), &plain).unwrap();
            let refused = NucleOS::open_encrypted(&dir, 10, "a passphrase").err().unwrap_or_else(|| panic!("{cut}: an old plain state was opened"));
            assert!(refused.contains("is not encrypted"), "{cut}: {refused}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// An older release says nowhere that it was cut off. What it left opens on
    /// the owner's word, and nobody else's: it takes the key to give it.
    #[test]
    fn a_plain_state_an_older_release_left_is_taken_when_the_owner_says_so() {
        let (dir, plain) = pool_to_encrypt("cut_off_older");
        crate::crypto::create_key_file(&dir, "a passphrase").unwrap();
        assert!(NucleOS::open_encrypted(&dir, 10, "a passphrase").err().unwrap().contains("--finish"));
        assert!(NucleOS::finish_encryption(&dir, 10, "another").is_err());
        assert_eq!(std::fs::read(dir.join(STATE_FILE_NAME)).unwrap(), plain);
        assert_eq!(NucleOS::finish_encryption(&dir, 10, "a passphrase").unwrap(), 2);
        assert!(has_both(&dir) && crate::crypto::plain_states_in(&dir).is_empty());
        assert!(NucleOS::finish_encryption(&dir, 10, "a passphrase").unwrap_err().contains("nothing to finish"));

        // What does not open is not vouched for afterwards.
        let mut broken = plain.clone();
        broken.truncate(plain.len() / 2);
        std::fs::write(dir.join(STATE_FILE_NAME), &broken).unwrap();
        std::fs::remove_file(nucle_durable::previous_path(&dir.join(STATE_FILE_NAME))).unwrap();
        assert!(NucleOS::finish_encryption(&dir, 10, "a passphrase").is_err());
        let dek = crate::crypto::unlock_key_file(&dir, "a passphrase").unwrap();
        assert!(!crate::crypto::is_allowed_plain(&dir, &dek, &broken));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The key is taken away again only if nothing was saved with it: here the
    /// state is, and what comes after it fails.
    #[test]
    fn a_failure_after_the_state_was_encrypted_leaves_the_key() {
        let dir = scratch_pool_dir("encrypt_fails_late");
        let _ = std::fs::remove_dir_all(&dir);
        let mut os = NucleOS::open(&dir, 10).unwrap();
        for name in ["one.txt", "two.txt"] {
            os.dna_write(name, name.as_bytes(), 1).unwrap();
        }
        // What is left of a damaged state is cleared last, and a folder is not.
        let damaged = dir.join("state.json.damaged");
        std::fs::create_dir_all(&damaged).unwrap();
        assert!(os.enable_encryption(&dir, "a passphrase").is_err());
        std::fs::remove_dir_all(&damaged).unwrap();
        assert!(dir.join(STATE_FILE_NAME).exists() && crate::crypto::plain_states_in(&dir).is_empty(), "the state was not encrypted before it failed");
        assert!(crate::crypto::is_encrypted(&dir), "a state without its key");
        assert!(has_both(&dir));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enable_encryption_then_reopening_with_the_right_passphrase_recovers_the_data() {
        let dir = scratch_pool_dir("encrypt_roundtrip");
        let _ = std::fs::remove_dir_all(&dir);

        {
            let mut os = NucleOS::open(&dir, 10).unwrap();
            os.dna_write("secret.txt", b"sensitive contents", 1).unwrap();
            os.enable_encryption(&dir, "correct horse battery staple").unwrap();
            assert!(os.is_encrypted());
        }

        let mut reopened = NucleOS::open_encrypted(&dir, 10, "correct horse battery staple").unwrap();
        assert!(reopened.is_encrypted());
        assert_eq!(reopened.dna_read("secret.txt").unwrap(), b"sensitive contents".to_vec());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn state_json_on_disk_no_longer_contains_the_plaintext_filename_once_encrypted() {
        let dir = scratch_pool_dir("encrypt_at_rest");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.dna_write("a_very_distinctive_filename.txt", b"data", 1).unwrap();
        os.enable_encryption(&dir, "a passphrase").unwrap();

        let raw = std::fs::read(dir.join(STATE_FILE_NAME)).unwrap();
        let raw_str = String::from_utf8_lossy(&raw);
        assert!(!raw_str.contains("a_very_distinctive_filename"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn plain_open_refuses_an_encrypted_pool_instead_of_silently_misreading_it() {
        let dir = scratch_pool_dir("encrypt_refuse_plain_open");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.enable_encryption(&dir, "a passphrase").unwrap();

        match NucleOS::open(&dir, 10) {
            Err(e) => assert!(e.contains("is encrypted"), "got: {}", e),
            Ok(_) => panic!("expected open() to refuse an encrypted pool"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_encrypted_with_the_wrong_passphrase_fails_clearly() {
        let dir = scratch_pool_dir("encrypt_wrong_passphrase");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.enable_encryption(&dir, "correct horse battery staple").unwrap();

        match NucleOS::open_encrypted(&dir, 10, "not the right passphrase") {
            Err(e) => assert!(e.contains("wrong passphrase"), "got: {}", e),
            Ok(_) => panic!("expected open_encrypted() to reject the wrong passphrase"),
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn open_encrypted_is_a_transparent_passthrough_for_an_unencrypted_pool() {
        let dir = scratch_pool_dir("encrypt_passthrough");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open_encrypted(&dir, 10, "any passphrase, unused").unwrap();
        assert!(!os.is_encrypted());
        os.dna_write("a.txt", b"data", 0).unwrap();
        os.persist(&dir).unwrap();

        let reopened = NucleOS::open(&dir, 10).unwrap();
        assert!(!reopened.is_encrypted());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_encryption_lets_a_plain_open_work_again() {
        let dir = scratch_pool_dir("encrypt_disable");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.dna_write("a.txt", b"still here after decrypting", 1).unwrap();
        os.enable_encryption(&dir, "a passphrase").unwrap();

        let mut reopened = NucleOS::open_encrypted(&dir, 10, "a passphrase").unwrap();
        reopened.disable_encryption(&dir).unwrap();
        assert!(!reopened.is_encrypted());

        // A plain open (no passphrase route) now works again, and the
        // data survived the round trip through encrypted-then-back.
        let mut plain = NucleOS::open(&dir, 10).unwrap();
        assert!(!plain.is_encrypted());
        assert_eq!(plain.dna_read("a.txt").unwrap(), b"still here after decrypting".to_vec());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enable_encryption_twice_is_a_clear_error_not_a_silent_rewrap() {
        let dir = scratch_pool_dir("encrypt_double_enable");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.enable_encryption(&dir, "first passphrase").unwrap();
        let result = os.enable_encryption(&dir, "second passphrase");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("already encrypted"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disable_encryption_on_an_unencrypted_pool_is_a_clear_error() {
        let dir = scratch_pool_dir("encrypt_double_disable");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        let result = os.disable_encryption(&dir);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("not encrypted"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Proactive integrity scanning ──

    #[test]
    fn scanning_an_empty_pool_reports_zero_files_healthy() {
        let mut os = NucleOS::new(10);
        let report = os.dna_scan("");
        assert_eq!(report.total_files, 0);
        assert_eq!(report.healthy, 0);
        assert_eq!(report.corrupted, 0);
        assert!(report.results.is_empty());
    }

    #[test]
    fn a_healthy_pool_scans_every_file_as_recoverable() {
        let mut os = NucleOS::new(10);
        os.dna_write("a.txt", b"first file", 1).unwrap();
        os.dna_write("b.txt", b"second file", 1).unwrap();

        let report = os.dna_scan("");
        assert_eq!(report.total_files, 2);
        assert_eq!(report.healthy, 2);
        assert_eq!(report.corrupted, 0);
        for r in &report.results {
            assert!(r.recoverable, "expected {} to be recoverable", r.filename);
            assert_eq!(r.present_strands, r.expected_strands);
        }
    }

    #[test]
    fn a_file_whose_strands_vanished_from_the_pool_scans_as_corrupted() {
        let mut os = NucleOS::new(10);
        os.dna_write("healthy.txt", b"still fine", 1).unwrap();
        let corrupted_write = os.dna_write("corrupted.txt", b"about to vanish", 1).unwrap();

        // Simulate silent bit-rot / a corrupted state.json: the strands
        // disappear from the pool directly, without going through
        // dna_delete, so the catalog entry (and its expected strand
        // count) is left completely untouched -- exactly the "pool and
        // catalog disagree" scenario a real corruption would produce.
        os.pool.remove_file(&corrupted_write.file_id);

        let report = os.dna_scan("");
        assert_eq!(report.total_files, 2);
        assert_eq!(report.healthy, 1);
        assert_eq!(report.corrupted, 1);

        let corrupted = report.results.iter().find(|r| r.filename == "corrupted.txt").unwrap();
        assert!(!corrupted.recoverable);
        assert_eq!(corrupted.present_strands, 0);
        assert!(corrupted.expected_strands > 0);

        let healthy = report.results.iter().find(|r| r.filename == "healthy.txt").unwrap();
        assert!(healthy.recoverable);
    }

    #[test]
    fn scanning_with_a_prefix_only_covers_matching_files() {
        let mut os = NucleOS::new(10);
        os.dna_write("docs/a.txt", b"in scope", 1).unwrap();
        os.dna_write("downloads/b.txt", b"out of scope", 1).unwrap();

        let report = os.dna_scan("docs/");
        assert_eq!(report.total_files, 1);
        assert_eq!(report.results[0].filename, "docs/a.txt");
    }

    #[test]
    fn scanning_persists_recovery_manifests_like_a_real_retrieve_would() {
        let dir = scratch_pool_dir("scan_persists_manifest");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.dna_write("a.txt", b"scan me", 1).unwrap();
        assert!(os.catalog.get_by_name("a.txt").unwrap().manifest.as_ref().unwrap().recovery_manifest.is_none());

        os.dna_scan("");
        assert!(os.catalog.get_by_name("a.txt").unwrap().manifest.as_ref().unwrap().recovery_manifest.is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Hierarchical, path-like names ──

    #[test]
    fn same_leaf_name_under_different_path_prefixes_does_not_collide() {
        let mut os = NucleOS::new(10);
        os.dna_write("docs/readme.txt", b"the docs one", 1).unwrap();
        os.dna_write("downloads/readme.txt", b"the downloads one", 1).unwrap();

        assert_eq!(os.dna_read("docs/readme.txt").unwrap(), b"the docs one".to_vec());
        assert_eq!(os.dna_read("downloads/readme.txt").unwrap(), b"the downloads one".to_vec());
    }

    #[test]
    fn dna_list_filters_by_prefix() {
        let mut os = NucleOS::new(10);
        os.dna_write("docs/readme.txt", b"a", 1).unwrap();
        os.dna_write("docs/notes.txt", b"b", 1).unwrap();
        os.dna_write("downloads/readme.txt", b"c", 1).unwrap();

        let docs = os.dna_list("docs/");
        assert_eq!(docs.len(), 2);
        assert!(docs.iter().all(|f| f.filename.starts_with("docs/")));

        assert_eq!(os.dna_list("").len(), 3);
    }

    // ── Binary data ──

    #[test]
    fn test_binary_data_with_ecc() {
        let mut os = NucleOS::new(10);
        let data: Vec<u8> = (0..=255).collect();

        os.dna_write("binary.bin", &data, 2).unwrap();
        let recovered = os.dna_read("binary.bin").unwrap();
        assert_eq!(recovered, data);
    }

    // ── Multiple files ──

    #[test]
    fn test_multiple_files_isolation() {
        let mut os = NucleOS::new(10);

        os.dna_write("f1.txt", b"First file", 2).unwrap();
        os.dna_write("f2.txt", b"Second file", 0).unwrap();
        os.dna_write("f3.txt", b"Third file", 4).unwrap();

        let status = os.dna_stat();
        assert_eq!(status.file_count, 3);
        assert!(status.parity_strands > 0); // f1 and f3 have parity

        assert_eq!(os.dna_read("f1.txt").unwrap(), b"First file");
        assert_eq!(os.dna_read("f2.txt").unwrap(), b"Second file");
        assert_eq!(os.dna_read("f3.txt").unwrap(), b"Third file");
    }

    // ── CRISPR retrieval ──

    #[test]
    fn test_crispr_retrieval_path() {
        let mut os = NucleOS::new(10);

        os.dna_write("target.txt", b"CRISPR target data", 0).unwrap();
        os.dna_write("other.txt", b"Other file data here", 0).unwrap();

        // Read goes through CRISPR — should only get target strands
        let recovered = os.dna_read("target.txt").unwrap();
        assert_eq!(recovered, b"CRISPR target data");
    }

    // ── ECC + CRISPR combined ──

    #[test]
    fn test_full_stack_ecc_and_crispr() {
        let mut os = NucleOS::new(10);
        let data = b"Full stack integration: Codec -> ECC -> Primers -> CRISPR -> Pool";

        let result = os.dna_write("fullstack.txt", data, 3).unwrap();
        assert!(result.parity_strand_count > 0);

        let recovered = os.dna_read("fullstack.txt").unwrap();
        assert_eq!(recovered, data.to_vec(), "full stack roundtrip failed");
    }

    // ── Error cases ──

    #[test]
    fn rewriting_an_existing_filename_versions_instead_of_erroring() {
        let mut os = NucleOS::new(10);
        let first = os.dna_write("test.txt", b"data", 0).unwrap();
        assert_eq!(first.version, 1);
        let second = os.dna_write("test.txt", b"other", 0).unwrap();
        assert_eq!(second.version, 2);
        // The current version is what a plain read returns.
        assert_eq!(os.dna_read("test.txt").unwrap(), b"other".to_vec());
        // `dna_list`/`dna_stat` show exactly one entry per filename, not
        // one per historical write.
        assert_eq!(os.dna_stat().file_count, 1);
    }

    #[test]
    fn dna_history_lists_every_version_oldest_first_ending_with_current() {
        let mut os = NucleOS::new(10);
        os.dna_write("test.txt", b"v1", 0).unwrap();
        os.dna_write("test.txt", b"v2", 0).unwrap();
        os.dna_write("test.txt", b"v3", 0).unwrap();

        let history = os.dna_history("test.txt");
        assert_eq!(history.iter().map(|v| v.version).collect::<Vec<_>>(), vec![1, 2, 3]);
        assert!(!history[0].is_current);
        assert!(!history[1].is_current);
        assert!(history[2].is_current);
    }

    #[test]
    fn dna_history_is_empty_for_a_nonexistent_filename() {
        let os = NucleOS::new(10);
        assert!(os.dna_history("missing.txt").is_empty());
    }

    #[test]
    fn dna_read_version_reads_a_specific_past_version_not_just_current() {
        let mut os = NucleOS::new(10);
        os.dna_write("test.txt", b"v1", 0).unwrap();
        os.dna_write("test.txt", b"v2", 0).unwrap();
        os.dna_write("test.txt", b"v3", 0).unwrap();

        assert_eq!(os.dna_read_version("test.txt", 1).unwrap(), b"v1".to_vec());
        assert_eq!(os.dna_read_version("test.txt", 2).unwrap(), b"v2".to_vec());
        assert_eq!(os.dna_read_version("test.txt", 3).unwrap(), b"v3".to_vec());
        // Current version is still reachable through dna_read too.
        assert_eq!(os.dna_read("test.txt").unwrap(), b"v3".to_vec());
    }

    #[test]
    fn dna_read_version_rejects_a_version_that_never_existed() {
        let mut os = NucleOS::new(10);
        os.dna_write("test.txt", b"v1", 0).unwrap();
        assert!(os.dna_read_version("test.txt", 2).is_err());
    }

    #[test]
    fn dna_delete_removes_the_entire_version_chain_not_just_current() {
        let mut os = NucleOS::new(10);
        os.dna_write("test.txt", b"v1", 0).unwrap();
        os.dna_write("test.txt", b"v2", 0).unwrap();

        let result = os.dna_delete("test.txt").unwrap();
        assert_eq!(result.versions_removed, 2);
        assert!(os.dna_read("test.txt").is_err());
        assert!(os.dna_history("test.txt").is_empty());
        assert_eq!(os.dna_stat().file_count, 0);
        assert_eq!(os.dna_stat().total_strands, 0, "both versions' strands should be gone from the pool");
    }

    #[test]
    fn rewriting_a_filename_supersedes_its_old_search_entry() {
        let mut os = NucleOS::new(10);
        os.dna_write("test.txt", b"v1 content", 0).unwrap();
        os.dna_write("test.txt", b"v2 content", 0).unwrap();

        // Only one hit for "test.txt", not one per historical version.
        let hits = os.dna_search("test.txt", 10);
        assert_eq!(hits.iter().filter(|r| r.meta.as_ref().is_some_and(|m| m.filename == "test.txt")).count(), 1);
    }

    #[test]
    fn test_read_nonexistent_error() {
        let mut os = NucleOS::new(10);
        assert!(os.dna_read("missing.txt").is_err());
    }

    // ── Delete ──

    #[test]
    fn test_delete_with_ecc() {
        let mut os = NucleOS::new(10);
        os.dna_write("temp.txt", b"temporary data", 2).unwrap();

        let status = os.dna_stat();
        assert_eq!(status.file_count, 1);
        assert!(status.parity_strands > 0);

        let del = os.dna_delete("temp.txt").unwrap();
        assert!(del.strands_removed > 0);

        let status = os.dna_stat();
        assert_eq!(status.file_count, 0);
        assert_eq!(status.total_strands, 0);
    }

    // ── Status & search ──

    #[test]
    fn test_pool_status_shows_ecc() {
        let mut os = NucleOS::new(10);
        os.dna_write("test.txt", b"Status test", 4).unwrap();

        let status = os.dna_stat();
        let display = format!("{}", status);
        assert!(display.contains("NucleOS"));
        assert!(display.contains("test.txt"));
        assert!(status.parity_strands > 0);
        assert!(status.redundancy > 1.0);
    }

    #[test]
    fn test_search() {
        let mut os = NucleOS::new(10);
        os.dna_write("readme.txt", b"read me", 0).unwrap();
        os.dna_write("photo.jpg", b"photo data here", 2).unwrap();

        let results = os.dna_search("readme", 5);
        assert!(!results.is_empty());
    }

    #[test]
    fn test_write_result_display() {
        let result = WriteResult {
            file_id: "f1".into(),
            filename: "test.txt".into(),
            data_size: 100,
            data_strand_count: 5,
            parity_strand_count: 2,
            total_strand_count: 7,
            primer_id: "P0000".into(),
            codec: "ternary-rotating-cipher".into(),
            redundancy: 1.4,
            version: 1,
        };
        let display = format!("{}", result);
        assert!(display.contains("test.txt"));
        assert!(display.contains("100 bytes"));
        assert!(display.contains("5 data"));
        assert!(display.contains("2 parity"));
    }

    // ── Content hash verification ──

    #[test]
    fn test_content_hash_integrity() {
        let mut os = NucleOS::new(10);
        let data = b"Hash integrity test data";

        os.dna_write("hash.txt", data, 2).unwrap();

        // Verify the catalog stores the correct hash
        let file = os.catalog.get_by_name("hash.txt").unwrap();
        let mut hasher = Sha256::new();
        hasher.update(data);
        let expected_hash = hasher.finalize()[..8].to_vec();
        assert_eq!(file.content_hash, expected_hash);

        // Read verifies hash automatically
        let recovered = os.dna_read("hash.txt").unwrap();
        assert_eq!(recovered, data.to_vec());
    }

    // ── Durable persistence (open/persist) ──

    /// A unique-per-test scratch pool directory so parallel test threads
    /// never collide, matching the pattern already used by
    /// `nucle_hardware`'s own file-based tests.
    fn scratch_pool_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("nucle_vfs_test_pool_{}_{}", name, std::process::id()))
    }

    #[test]
    fn open_on_a_fresh_directory_is_equivalent_to_new() {
        let dir = scratch_pool_dir("fresh");
        let _ = std::fs::remove_dir_all(&dir);

        let os = NucleOS::open(&dir, 10).unwrap();
        assert_eq!(os.catalog.len(), 0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_stored_and_persisted_is_readable_after_reopening() {
        // This must succeed across two genuinely separate NucleOS
        // instances, not just one process's own memory.
        let dir = scratch_pool_dir("roundtrip");
        let _ = std::fs::remove_dir_all(&dir);

        {
            let mut os = NucleOS::open(&dir, 10).unwrap();
            os.dna_write("persisted.txt", b"durable data", 2).unwrap();
            os.persist(&dir).unwrap();
        }

        // A brand-new NucleOS instance, as a later CLI invocation would be.
        let mut reopened = NucleOS::open(&dir, 10).unwrap();
        let recovered = reopened.dna_read("persisted.txt").unwrap();
        assert_eq!(recovered, b"durable data".to_vec());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn search_is_rebuilt_from_the_restored_catalog() {
        let dir = scratch_pool_dir("search_rebuild");
        let _ = std::fs::remove_dir_all(&dir);

        {
            let mut os = NucleOS::open(&dir, 10).unwrap();
            os.dna_write("searchable_report.txt", b"quarterly numbers", 2).unwrap();
            os.persist(&dir).unwrap();
        }

        let reopened = NucleOS::open(&dir, 10).unwrap();
        let results = reopened.dna_search("name:searchable_report.txt", 5);
        assert!(!results.is_empty(), "search must find a file stored before this process started");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn primers_used_survives_a_delete_so_a_primer_is_never_reassigned() {
        // primers_used only ever increments (see dna_write); deleting a
        // file must not roll it back, or a later write could reuse an
        // already-in-use primer. Proven across a real reopen, not just
        // within one process.
        let dir = scratch_pool_dir("primer_counter");
        let _ = std::fs::remove_dir_all(&dir);

        let first_primer;
        {
            let mut os = NucleOS::open(&dir, 10).unwrap();
            let r1 = os.dna_write("a.txt", b"first", 1).unwrap();
            first_primer = r1.primer_id.clone();
            os.dna_delete("a.txt").unwrap();
            os.persist(&dir).unwrap();
        }

        let mut reopened = NucleOS::open(&dir, 10).unwrap();
        let r2 = reopened.dna_write("b.txt", b"second", 1).unwrap();
        assert_ne!(r2.primer_id, first_primer, "must not reassign a's primer to b after reopening");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn persist_is_atomic_a_stray_tmp_file_is_never_loaded() {
        // Simulates a process killed between writing the temp file and the
        // rename that finalizes it: open() must still load the last good
        // state.json, never a half-written .tmp.
        let dir = scratch_pool_dir("atomic");
        let _ = std::fs::remove_dir_all(&dir);

        {
            let mut os = NucleOS::open(&dir, 10).unwrap();
            os.dna_write("good.txt", b"last good state", 1).unwrap();
            os.persist(&dir).unwrap();
        }

        // Simulate a crash mid-persist: a leftover, truncated temp file
        // sitting next to the real, already-finalized state.json.
        std::fs::write(dir.join(format!("{}.tmp", STATE_FILE_NAME)), b"{ not even valid json").unwrap();

        let reopened = NucleOS::open(&dir, 10).unwrap();
        assert!(reopened.catalog.get_by_name("good.txt").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Optimistic concurrency ──

    #[test]
    fn a_stale_persist_after_a_concurrent_write_is_rejected_not_silently_lost() {
        // Simulates two processes racing on the same pool: both open the
        // same starting state, A persists first, then B -- still holding
        // its now-stale view -- must be refused, not silently overwrite
        // A's already-persisted write.
        let dir = scratch_pool_dir("concurrency_conflict");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os_a = NucleOS::open(&dir, 10).unwrap();
        let mut os_b = NucleOS::open(&dir, 10).unwrap();

        os_a.dna_write("a.txt", b"from process A", 1).unwrap();
        os_a.persist(&dir).unwrap();

        os_b.dna_write("b.txt", b"from process B", 1).unwrap();
        let result = os_b.persist(&dir);
        assert!(result.is_err(), "a stale persist must be rejected, not silently discard A's write");
        assert!(result.unwrap_err().contains("retry"), "the error should be actionable");

        // A's write must be intact; B's rejected attempt must not appear.
        let reopened = NucleOS::open(&dir, 10).unwrap();
        assert!(reopened.catalog.get_by_name("a.txt").is_some());
        assert!(reopened.catalog.get_by_name("b.txt").is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_concurrent_opens_of_a_brand_new_pool_the_second_persist_still_conflicts() {
        // Edge case: both instances start from "no state.json yet"
        // (loaded_version 0), not just from an already-persisted version.
        let dir = scratch_pool_dir("concurrent_new_pool");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os_a = NucleOS::open(&dir, 10).unwrap();
        let mut os_b = NucleOS::open(&dir, 10).unwrap();

        os_a.dna_write("a.txt", b"a", 1).unwrap();
        os_a.persist(&dir).unwrap();

        os_b.dna_write("b.txt", b"b", 1).unwrap();
        assert!(os_b.persist(&dir).is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sequential_persists_on_the_same_instance_both_succeed() {
        // Guards against the version check conflicting with itself: after a
        // successful persist, this same instance's own loaded_version must
        // advance so a later persist (no external change in between) isn't
        // treated as stale.
        let dir = scratch_pool_dir("sequential_persist");
        let _ = std::fs::remove_dir_all(&dir);

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.dna_write("first.txt", b"one", 1).unwrap();
        os.persist(&dir).unwrap();

        os.dna_write("second.txt", b"two", 1).unwrap();
        os.persist(&dir).unwrap();

        let reopened = NucleOS::open(&dir, 10).unwrap();
        assert!(reopened.catalog.get_by_name("first.txt").is_some());
        assert!(reopened.catalog.get_by_name("second.txt").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_state_json_from_before_versioning_existed_still_loads() {
        // Backward compatibility: a state.json written by an earlier
        // release (before the version field existed) has no "version" key
        // at all -- #[serde(default)] must make it load as version 0, not
        // fail to parse.
        let dir = scratch_pool_dir("pre_versioning");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let pre_versioning_json = r#"{
            "pool": {"strands": {}, "next_id": 0, "file_index": {}},
            "catalog": {"files": {}, "name_index": {}, "primer_index": {}},
            "primers_used": 0
        }"#;
        std::fs::write(dir.join(STATE_FILE_NAME), pre_versioning_json).unwrap();

        let mut os = NucleOS::open(&dir, 10).unwrap();
        os.dna_write("new.txt", b"first write under versioning", 1).unwrap();
        os.persist(&dir).unwrap();

        let reopened = NucleOS::open(&dir, 10).unwrap();
        assert!(reopened.catalog.get_by_name("new.txt").is_some());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn primer_library_grows_and_reopens_with_every_version_readable() {
        let dir = scratch_pool_dir("primer_growth");
        let _ = std::fs::remove_dir_all(&dir);

        {
            // max_files is deliberately smaller than both the minimum initial
            // library and the number of versions written. Crossing version 10
            // exercises the automatic 10 -> 20 expansion.
            let mut os = NucleOS::open(&dir, 1).unwrap();
            for version in 1..=12u32 {
                let content = format!("content-v{version}");
                let result = os.dna_write("growing.txt", content.as_bytes(), 1).unwrap();
                assert_eq!(result.version, version);
            }
            assert!(os.primers.len() >= 12);
            os.persist(&dir).unwrap();
        }

        // Reopening with the same tiny capacity hint must regenerate enough
        // deterministic addresses for the already-persisted version chain.
        let mut reopened = NucleOS::open(&dir, 1).unwrap();
        assert_eq!(reopened.dna_history("growing.txt").len(), 12);
        for version in 1..=12u32 {
            let expected = format!("content-v{version}").into_bytes();
            assert_eq!(reopened.dna_read_version("growing.txt", version).unwrap(), expected);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejected_write_does_not_consume_a_primer_address() {
        let mut os = NucleOS::new(1);
        os.set_max_nucleotides(Some(1));
        assert!(os.dna_write("too-large.txt", b"cannot fit", 0).is_err());
        assert_eq!(os.primers_used, 0);

        os.set_max_nucleotides(None);
        let stored = os.dna_write("fits.txt", b"fits now", 0).unwrap();
        assert_eq!(stored.primer_id, "P0000");
        assert_eq!(os.primers_used, 1);
    }

    #[test]
    fn archive_header_describes_the_current_catalog_and_survives_export() {
        use nucle_codec::bootstrap::{CODEC_FOUNTAIN, CODEC_TERNARY, CODEC_YINYANG};
        let mut os = NucleOS::new(8);
        let photo: Vec<u8> = (0..300u32).map(|i| (i * 7 % 251) as u8).collect();
        os.dna_write_with_codec("b-photo.raw", &photo, 2, CodecKind::Fountain).unwrap();
        os.dna_write("a-notes.txt", b"first draft", 1).unwrap();
        os.dna_write("a-notes.txt", b"second draft, longer", 1).unwrap();
        os.dna_write_with_codec("c-log.txt", b"line one\nline two\n", 1, CodecKind::YinYang).unwrap();
        os.dna_write("d-todo.txt", b"buy primers", 1).unwrap();

        let header = os.archive_header();
        let names: Vec<&str> = header.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["a-notes.txt", "b-photo.raw", "c-log.txt", "d-todo.txt"]);
        let codecs: Vec<u8> = header.files.iter().map(|f| f.codec).collect();
        assert_eq!(codecs, vec![CODEC_TERNARY, CODEC_FOUNTAIN, CODEC_YINYANG, CODEC_TERNARY]);
        assert_eq!(header.codec, CODEC_TERNARY, "two of four files are ternary");
        let notes = &header.files[0];
        assert_eq!((notes.size, notes.version), (20, 2));
        let current = os.catalog.get_by_name("a-notes.txt").unwrap();
        assert_eq!(notes.hash_prefix[..], current.content_hash[..4]);
        assert_eq!(notes.data_strands as usize, current.data_strand_count);
        assert!(header.rs_parity >= 2);
        assert_eq!(format!("P{:04}", notes.primer.unwrap()), current.primer_id);
        assert_eq!(notes.rs_parity, Some(1));
        assert!(header.strand_len > 0);

        // Header strands lead the export; a reader that sees them in any
        // order, mixed with the data strands, recovers the same header.
        let mut exported = os.strands_with_header().unwrap();
        assert_eq!(exported.len(), crate::header::header_strands(&header).unwrap().len() + os.pool.total_strands());
        exported.reverse();
        assert_eq!(crate::header::read_header(&exported).unwrap(), header);
    }
}
