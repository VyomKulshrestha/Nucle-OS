//! # nucle_blockdev
//!
//! A block-device abstraction over simulated DNA/molecular storage
//! backends -- fixed-size, address-addressed read/write, the layer a
//! filesystem driver actually sits on top of. `nucle_vfs`'s existing
//! `dna_write(filename, bytes)` API is a whole-file syscall with a
//! catalog, primer-tagged retrieval, and no notion of a fixed block size
//! or address space at all; this crate is deliberately narrower and
//! sits parallel to it, not underneath it.
//!
//! Two backends model two real, structurally different DNA storage
//! approaches -- named because their physical constraints genuinely
//! shape what a block device built on top of them can and can't do,
//! not as a generic "slow disk" simulator with two coats of paint:
//!
//! - [`synthesis_array`] models the **Atlas/imec** approach: a dense
//!   electrochemical DNA-synthesis array on a CMOS ASIC,
//!   "orchestrating and controlling millions of individual synthesis
//!   sites" per imec's public description of the partnership --
//!   **write-once** (a strand, once synthesized, can't be
//!   un-synthesized) with real array parallelism across blocks.
//! - [`rewritable_nanopore`] models the **Mizzou** (University of
//!   Missouri) approach: "synthesis-free and enzyme-free rewritable DNA
//!   memory through frameshift encoding and nanopore duplex
//!   interruption decoding" (their paper's own title, *PNAS Nexus*) --
//!   genuinely **rewritable** in place, but every read and write goes
//!   through one serial nanopore sensor, so there's no array-style
//!   parallelism to hide per-operation latency behind.
//!
//! Both implement the shared [`BlockDevice`] trait and compose the same
//! real encode/decode (`nucle_codec`'s HEDGES codec) and
//! error-correction (`nucle_ecc`'s Reed-Solomon over the strands' bytes)
//! layers `nucle_vfs` already uses at the file level -- this crate doesn't reinvent
//! either, it exposes them through block addressing instead of
//! filenames. [`blob`] demonstrates a minimal filesystem-like consumer
//! built generically against the trait, proving a real driver could
//! sit on top without knowing which physical backend it's talking to --
//! the point of "the OS layer is ready when real DNA drives ship."
//!
//! **On the exact latency and error-rate figures**: neither the
//! Atlas/imec partnership announcement nor the Mizzou paper's public
//! reporting states a per-write/per-read latency, array parallelism
//! count, or per-base error rate this crate could cite as confirmed.
//! Every such number here (`write_latency`, `op_latency`,
//! `array_parallelism`, and the choice of which existing
//! `nucle_synth::HardwareProfile` approximates each backend's error
//! behavior) is caller-configurable with an illustrative, clearly
//! documented default -- not a verified figure from either source. This
//! is the same honesty stance this workspace already takes with
//! `nucle_hardware`'s vendor adapters where a real number wasn't public.

pub mod blob;
pub mod device;
mod persistence;
pub mod rewritable_nanopore;
pub mod synthesis_array;
mod support;

pub use device::{BlockDevice, BlockDeviceError};
pub use rewritable_nanopore::{RewritableNanoporeBlockDevice, RewritableNanoporeConfig};
pub use synthesis_array::{SynthesisArrayBlockDevice, SynthesisArrayConfig};

use std::path::Path;

/// The simulated channel every read of a block goes through. It is the older
/// one, which hardly ever loses a strand, so blocks come back more often than
/// they would from a real pool.
pub const CHANNEL: nucle_synth::noise::Channel = nucle_synth::noise::Channel::IndependentCopies;

/// The most blocks an image can have, and copies of a strand. All of an image is
/// in memory, and written for every block that is.
pub const MOST_BLOCKS: u64 = 1 << 22;
pub const MOST_COPIES: u32 = 10_000;

/// Whether a device can have these dimensions. To ask before one is made, since
/// making it takes the memory for its blocks.
pub fn check_dimensions(capacity_blocks: u64, coverage_depth: u32) -> Result<(), String> {
    if capacity_blocks > MOST_BLOCKS {
        return Err(format!("an image can have at most {MOST_BLOCKS} blocks, and not {capacity_blocks}: all of it is in memory"));
    }
    if coverage_depth > MOST_COPIES {
        return Err(format!("a block can have at most {MOST_COPIES} copies of its strands, and not {coverage_depth}: all of them are in memory"));
    }
    Ok(())
}

/// A block device kept in an image file.
pub trait ImageDevice: BlockDevice {
    /// What was wrong with the image, if this device was read from the copy
    /// of the write before it. Show it to whoever owns the image: the last
    /// block written may be gone.
    fn recovery_notice(&self) -> Option<&str>;

    /// Whether this block can hold something else than what was last written to
    /// it, because the image is damaged and an older copy of it was opened, or
    /// was once and the block has not been written since.
    fn may_be_old(&self, lba: u64) -> bool;

    /// Whether what [`BlockDevice::read_block`] returns for this block has
    /// been compared with a checksum. Blocks written by releases up to
    /// v0.1.98 have none, and damage past what their parity can correct can
    /// read back as other bytes. Writing the block again gives it one.
    fn is_verified(&self, lba: u64) -> bool;

    /// Starts a new image at `path`. With `replace`, an image already there
    /// is replaced and its copies are removed; without, it is an error, even
    /// when another process made it a moment ago.
    fn create(&self, path: &Path, replace: bool) -> Result<(), String>;
}

/// Whether `path` is an image, or one of the files that are kept beside it: its
/// copy, a damaged one, its lock, and what an unfinished save left. Told from
/// the image or its copy, whichever is readable.
pub fn is_image_file(path: &Path) -> bool {
    persistence::is_image_file(path)
}

/// The backend of a saved image, `synthesis-array` or `rewritable-nanopore`.
pub fn image_backend(path: &Path) -> Result<&'static str, String> {
    persistence::backend(path)
}

/// Opens a saved image of either backend to read from.
pub fn open_image(path: &Path) -> Result<Box<dyn ImageDevice>, String> {
    Ok(match image_backend(path)? {
        "synthesis-array" => Box::new(SynthesisArrayBlockDevice::load(path)?),
        _ => Box::new(RewritableNanoporeBlockDevice::load(path)?),
    })
}

/// Reads from a saved image of either backend. Reading a rewritable nanopore
/// changes it: each pass through the pore draws its own noise, and the image
/// counts them. So such an image is locked and saved again, whatever `read`
/// comes to, and one that cannot be, or is damaged, is still read; the second
/// value then says why its count was not saved. A synthesis array is not changed or locked.
pub fn read_image<T>(path: &Path, read: impl FnOnce(&dyn ImageDevice) -> T) -> Result<(T, Option<String>), String> {
    match image_backend(path)? {
        "synthesis-array" => Ok((read(&SynthesisArrayBlockDevice::load(path)?), None)),
        _ => persistence::read_and_save(path, |device: &RewritableNanoporeBlockDevice| read(device)),
    }
}

/// Changes a saved image of either backend. The image is locked from being
/// read until it has been saved, so processes that write to one image take
/// turns and none undoes another's block. If `change` fails, the image stays
/// as it was.
pub fn update_image<T>(path: &Path, change: impl FnOnce(&mut dyn ImageDevice) -> Result<T, String>) -> Result<T, String> {
    match image_backend(path)? {
        "synthesis-array" => persistence::update(path, |device: &mut SynthesisArrayBlockDevice| change(device)),
        _ => persistence::update(path, |device: &mut RewritableNanoporeBlockDevice| change(device)),
    }
}
