//! # DNA File Migration
//!
//! Provides tools to re-encode stored DNA files with different parameters
//! (such as redundancy) while maintaining both readable content versions
//! and manifest history for audit.

use crate::syscall::{CodecKind, NucleOS};
use crate::file::StorageManifest;

/// Codecs `dna_write`/`dna_read` implement end-to-end today.
/// `migrate_object`'s `new_codec` parameter is checked against these so a
/// migration request never silently no-ops on an unsupported target.
pub const SUPPORTED_CODECS: &[&str] = &["ternary-rotating-cipher", "dna-fountain", "yin-yang", "hedges", "yin-yang-screened", "ternary-screened"];

/// Kept for compatibility with callers checking against a single name;
/// prefer [`SUPPORTED_CODECS`] for the full list.
pub const SUPPORTED_CODEC: &str = "ternary-rotating-cipher";

/// Re-encodes a stored file under new parameters.
///
/// Decodes the file and writes it again under the same name. `dna_write`
/// treats that write as the next content version, so the old catalog entry
/// and strands remain available through `dna_history`/`dna_read_version`.
/// The old storage manifest is also appended to the new current version's
/// manifest history for callers that use that older metadata-only audit API.
///
/// `new_codec`, if given, must name a codec NucleOS's storage pipeline can
/// actually produce ([`SUPPORTED_CODECS`]) — migrating to anything else is
/// rejected with a clear error rather than silently ignored. When omitted,
/// the file keeps the codec it was already stored with.
pub fn migrate_object(
    os: &mut NucleOS,
    filename: &str,
    new_redundancy: Option<usize>,
    new_codec: Option<&str>,
) -> Result<StorageManifest, String> {
    migrate_object_of_droplets(os, filename, new_redundancy, new_codec, None)
}

/// [`migrate_object`], with so many droplets if the file is Fountain's then
/// ([`NucleOS::plan_droplets`]), or as many as it takes if that is more. Without a
/// number, a file that stays with Fountain keeps those it has: they were planned,
/// or added ([`NucleOS::dna_extend_fountain`]), to bring it back.
pub fn migrate_object_of_droplets(os: &mut NucleOS, filename: &str, new_redundancy: Option<usize>, new_codec: Option<&str>, droplets: Option<usize>) -> Result<StorageManifest, String> {
    // 1. Read old file data and metadata
    let old_file = os.catalog.get_by_name(filename)
        .ok_or_else(|| format!("file '{}' not found", filename))?.clone();

    os.is_the_last_stored(filename)?;

    let codec_kind = match new_codec {
        Some(name) => CodecKind::from_codec_name(name).ok_or_else(|| {
            format!(
                "codec migration to '{}' is not supported: NucleOS's storage \
                 pipeline only implements {:?} end-to-end",
                name, SUPPORTED_CODECS
            )
        })?,
        None => CodecKind::from_codec_name(&old_file.codec)
            .ok_or_else(|| format!("file's stored codec '{}' is not recognized", old_file.codec))?,
    };

    let data = os.dna_read(filename)?;

    // 2. Extract old manifest and history
    let mut history = old_file.manifest_history.clone();
    if let Some(ref m) = old_file.manifest {
        history.push(m.clone());
    }

    // 3. Determine new redundancy (per-stripe RS parity count, not the
    // possibly-larger total parity strand count on multi-stripe files)
    let redundancy_val = new_redundancy.unwrap_or(old_file.rs_parity_per_stripe);

    let stays_with_fountain = codec_kind == CodecKind::Fountain && CodecKind::from_codec_name(&old_file.codec) == Some(CodecKind::Fountain);
    let droplets = droplets.unwrap_or(if stays_with_fountain { old_file.data_strand_count } else { 0 });

    // 4. Write the migrated representation as the next version. Do not
    // delete first: deletion removes the entire content-version chain,
    // which would make migration silently destroy readable history.
    let _write_result = os.dna_write_of_droplets(filename, &data, redundancy_val, codec_kind, droplets)?;
    os.dna_tag(filename, old_file.tags.clone())?;

    // 5. Update the new current entry with the legacy manifest-history
    // trail as well. Content history is already retained by Catalog::register.
    let new_manifest = if let Some(new_file) = os.catalog.get_by_name_mut(filename) {
        new_file.manifest_history = history;
        new_file.manifest.clone()
    } else {
        None
    };

    new_manifest.ok_or_else(|| "Failed to retrieve new storage manifest after migration".to_string())
}
