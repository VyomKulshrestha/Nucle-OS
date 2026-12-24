//! A pool's strands for use away from its directory: what `nucle bootstrap
//! export` writes.
//!
//! An export can be sent to synthesis or read back like sequencing reads, so
//! its archive header must describe exactly the strands beside it, and one
//! pool must always give the same one. Strands come file by file, by name
//! and version, in the order of their numbers.

use crate::file::DnaFile;
use crate::pool_name::check_length;
use crate::syscall::NucleOS;
use nucle_codec::base::DnaStrand;
use nucle_codec::bootstrap::{codec_id, ArchiveHeader, FileEntry};

/// One version of a file in an export.
#[derive(Debug, Clone)]
pub struct ExportedFile {
    pub name: String,
    pub version: u32,
    /// Whether it is the version the pool gives when asked for the name.
    pub current: bool,
    pub primer_id: String,
    /// Data strands, then parity strands.
    pub data: Vec<DnaStrand>,
    pub parity: Vec<DnaStrand>,
}

impl ExportedFile {
    pub fn strands(&self) -> impl Iterator<Item = &DnaStrand> {
        self.data.iter().chain(&self.parity)
    }
}

#[derive(Debug, Clone)]
pub struct PoolExport {
    pub header: ArchiveHeader,
    pub header_strands: Vec<DnaStrand>,
    pub files: Vec<ExportedFile>,
    /// Name and version of each older version the pool holds and the export
    /// does not.
    pub left_out: Vec<(String, u32)>,
    /// Files whose names are longer than the header can list, which releases up
    /// to v0.1.98 took. No version of them is in the export.
    pub names_too_long: Vec<String>,
}

impl PoolExport {
    /// Every strand, the header's first.
    pub fn strands(&self) -> impl Iterator<Item = &DnaStrand> {
        self.header_strands.iter().chain(self.files.iter().flat_map(ExportedFile::strands))
    }
}

/// The current version of every file `os` holds, or with `all_versions` the
/// older ones too, and a header that lists them.
pub fn export(os: &NucleOS, all_versions: bool) -> Result<PoolExport, String> {
    let mut files = Vec::new();
    let mut header = os.archive_header();
    let mut left_out = Vec::new();
    let (fitting, too_long): (Vec<&DnaFile>, Vec<&DnaFile>) = os.catalog.list().into_iter().partition(|file| check_length(&file.filename).is_ok());
    for file in fitting {
        for older in os.catalog.history(&file.filename) {
            if all_versions {
                files.push(exported(os, older, false));
                header.files.push(entry(older));
                header.rs_parity = header.rs_parity.max(older.rs_parity_per_stripe.min(u8::MAX as usize) as u8);
            } else {
                left_out.push((older.filename.clone(), older.version));
            }
        }
        files.push(exported(os, file, true));
    }
    header.files.sort_by(|a, b| (&a.name, a.version).cmp(&(&b.name, b.version)));
    // The average length of the strands it holds, as `archive_header` gives
    // it for the pool's.
    let (strands, bases) = files.iter().flat_map(ExportedFile::strands).fold((0usize, 0usize), |(n, bases), s| (n + 1, bases + s.len()));
    let average = (bases + strands / 2).checked_div(strands).unwrap_or(0);
    header.strand_len = u16::try_from(average).unwrap_or(u16::MAX);
    let header_strands = crate::header::header_strands(&header)?;
    let names_too_long = too_long.into_iter().map(|file| file.filename.clone()).collect();
    Ok(PoolExport { header, header_strands, files, left_out, names_too_long })
}

fn exported(os: &NucleOS, file: &DnaFile, current: bool) -> ExportedFile {
    let mut entries = os.pool.get_file_strands(&file.file_id);
    entries.sort_by_key(|entry| entry.strand_index);
    let strands = |parity: bool| entries.iter().filter(|entry| entry.is_parity == parity).map(|entry| entry.strand.clone()).collect();
    ExportedFile { name: file.filename.clone(), version: file.version, current, primer_id: file.primer_id.clone(), data: strands(false), parity: strands(true) }
}

/// `file` as the header lists it: see [`NucleOS::archive_header`], which
/// gives the current versions.
fn entry(file: &DnaFile) -> FileEntry {
    let mut hash_prefix = [0u8; 4];
    for (slot, b) in hash_prefix.iter_mut().zip(&file.content_hash) {
        *slot = *b;
    }
    let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
    FileEntry {
        name: file.filename.clone(),
        codec: codec_id(&file.codec),
        size: count(file.size),
        version: file.version,
        data_strands: count(file.data_strand_count),
        parity_strands: count(file.parity_strand_count),
        hash_prefix,
        primer: file.primer_number(),
        rs_parity: Some(file.rs_parity_per_stripe.min(u8::MAX as usize) as u8),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::syscall::CodecKind;

    fn pool() -> NucleOS {
        let mut os = NucleOS::new(10);
        for (name, content, codec) in [("b.txt", "one", CodecKind::Hedges), ("a.txt", "two", CodecKind::Ternary), ("b.txt", "three, a longer one", CodecKind::YinYang)] {
            os.dna_write_with_codec(name, content.as_bytes(), 2, codec).unwrap();
        }
        os
    }

    /// Whichever versions are asked for, the header lists them and no other.
    #[test]
    fn the_header_lists_the_versions_exported() {
        let os = pool();
        for (all, expected) in [(false, vec![("a.txt", 1), ("b.txt", 2)]), (true, vec![("a.txt", 1), ("b.txt", 1), ("b.txt", 2)])] {
            let export = export(&os, all).unwrap();
            let read = crate::header::read_header(&export.strands().cloned().collect::<Vec<_>>()).unwrap();
            assert_eq!(read, export.header);
            assert_eq!(read.files.iter().map(|f| (f.name.as_str(), f.version)).collect::<Vec<_>>(), expected);
            for (file, listed) in export.files.iter().zip(&read.files) {
                assert_eq!((&file.name, file.version), (&listed.name, listed.version));
                assert_eq!((file.data.len() as u32, file.parity.len() as u32), (listed.data_strands, listed.parity_strands));
                assert_eq!(listed.impossible(), None);
            }
            assert_eq!(export.left_out, if all { vec![] } else { vec![("b.txt".to_string(), 1)] });
        }
        // An entry made here for an old version is what the pool's own header
        // makes of a current one.
        let current = os.archive_header();
        assert_eq!(current.files, os.catalog.list().into_iter().map(entry).collect::<Vec<_>>());
    }

    #[test]
    fn an_empty_pool_exports_an_empty_header() {
        let export = export(&NucleOS::new(1), true).unwrap();
        assert!(export.files.is_empty() && export.header.files.is_empty() && !export.header_strands.is_empty());
    }
}
