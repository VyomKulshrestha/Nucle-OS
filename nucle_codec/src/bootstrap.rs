//! # Self-Describing Archive Header
//!
//! A DNA archive read back in fifty years arrives as a tube of molecules,
//! with no software configuration beside it. This module writes a small
//! header into the pool itself so that a reader holding only the strands
//! can learn how the rest were written.
//!
//! The layout follows the two-level idea the DNA Data Storage Alliance
//! published in its first specifications (2024): a tiny "sector zero" in an
//! encoding simple enough to decode from a written description, which says
//! how to read a larger "sector one" that holds the file table. It is
//! modelled on that idea, not an implementation of the Alliance's byte
//! layout.
//!
//! Both sectors use one fixed code, chosen to be re-implementable from this
//! paragraph alone:
//!
//! 1. Bytes are XORed with a whitening stream: `x = 0x6E75636C`, then for
//!    each byte `x = x * 1664525 + 1013904223 (mod 2^32)` and the byte is
//!    XORed with `x >> 24`. This keeps GC content near 50%.
//! 2. Each byte becomes six base-3 digits, most significant first.
//! 3. Each digit `t` picks the `t`-th base, in the order A, C, G, T, among
//!    the three bases that differ from the previous base (the first strand
//!    base follows an imagined `A`). No base can repeat, so the header never
//!    contains a homopolymer.
//!
//! Every header strand starts with a two-byte tag (`NU` for sector zero,
//! `N1` for sector one) and ends with a CRC-16/CCITT of everything before
//! it, so a reader can find header strands among data strands and reject
//! damaged copies. A strand may carry other bases before the header (a
//! primer, for instance); the decoder scans every offset.
//!
//! A tube filled in several rounds holds a header for each. Every strand
//! of a header says how many sector-one strands it has, so headers that
//! differ in that number can be told apart, and a header can be written
//! with empty sector-one strands at its end to give it a number of its own
//! ([`ArchiveHeader::to_strands_of`]).

use crate::base::{DnaStrand, Nucleotide};
use crate::fountain::FountainCodec;
use crate::hedges::{HedgesCodec, HedgesConfig};
use crate::screened::ScreenedYinYang;
use crate::ternary::{TernaryCodec, TernaryConfig};
use crate::yinyang::{YinYangCodec, YinYangConfig};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use thiserror::Error;

const ORDER: [Nucleotide; 4] = [Nucleotide::A, Nucleotide::C, Nucleotide::G, Nucleotide::T];
const SECTOR_ZERO_TAG: [u8; 2] = *b"NU";
const SECTOR_ONE_TAG: [u8; 2] = *b"N1";
/// Layout of the file table: [`NARROW`] keeps version and strand counts in
/// 16 bits; [`WIDE`] in 32, for a table with a number that does not fit.
const NARROW: u8 = 1;
const WIDE: u8 = 2;

/// Codec ids used in the header.
pub const CODEC_TERNARY: u8 = 1;
pub const CODEC_FOUNTAIN: u8 = 2;
pub const CODEC_YINYANG: u8 = 3;
pub const CODEC_HEDGES: u8 = 4;
pub const CODEC_YINYANG_SCREENED: u8 = 5;
pub const CODEC_TERNARY_SCREENED: u8 = 6;

/// The header id for a codec's persisted name, 0 if unknown.
pub fn codec_id(name: &str) -> u8 {
    match name {
        "ternary" | "ternary-rotating-cipher" => CODEC_TERNARY,
        "fountain" | "dna-fountain" => CODEC_FOUNTAIN,
        "yin-yang" | "yinyang" => CODEC_YINYANG,
        "hedges" => CODEC_HEDGES,
        "yin-yang-screened" => CODEC_YINYANG_SCREENED,
        "ternary-screened" => CODEC_TERNARY_SCREENED,
        _ => 0,
    }
}

/// The persisted codec name for a header codec id.
pub fn codec_name(id: u8) -> &'static str {
    match id {
        CODEC_TERNARY => "ternary-rotating-cipher",
        CODEC_FOUNTAIN => "dna-fountain",
        CODEC_YINYANG => "yin-yang",
        CODEC_HEDGES => "hedges",
        CODEC_YINYANG_SCREENED => "yin-yang-screened",
        CODEC_TERNARY_SCREENED => "ternary-screened",
        _ => "unknown",
    }
}
/// Payload bytes carried by each sector-one strand.
const SECTOR_ONE_PAYLOAD: usize = 20;
/// Sector zero: tag(2) version(1) codec(1) strand_len(2) rs_parity(1)
/// sector_one_strands(1) crc(2).
const SECTOR_ZERO_BYTES: usize = 10;
/// Sector one: tag(2) index(1) total(1) len(1) payload(20) crc(2). The
/// payload bytes of all sector-one strands, in index order, form the file
/// table: a u16 file count, then per file a length-prefixed UTF-8 name,
/// codec (u8), size (u32), version (u16), data and parity strand counts
/// (u16 each) and four hash bytes, all little-endian. In format version 2,
/// written only when one of them needs it, version and strand counts are u32.
const SECTOR_ONE_BYTES: usize = 5 + SECTOR_ONE_PAYLOAD + 2;

/// One stored file, as listed in the header's file table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub name: String,
    /// Codec of this file's strands (see [`ArchiveHeader::codec`]).
    pub codec: u8,
    pub size: u32,
    pub version: u32,
    pub data_strands: u32,
    pub parity_strands: u32,
    /// First four bytes of the file's content hash.
    pub hash_prefix: [u8; 4],
    /// Which primer pair of the library the file's strands carry, from 0.
    /// Headers before format version 3 do not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primer: Option<u32>,
    /// Reed-Solomon parity strands per stripe of this file, likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rs_parity: Option<u8>,
}

impl FileEntry {
    /// Data strands a file of this entry's codec and size takes: exactly,
    /// or for Fountain at least. `None` for a codec this version does not
    /// know.
    pub fn data_strands_needed(&self) -> Option<usize> {
        let size = usize::try_from(self.size).unwrap_or(usize::MAX);
        match self.codec {
            CODEC_TERNARY | CODEC_TERNARY_SCREENED => Some(TernaryCodec::new(TernaryConfig::no_overlap()).strands_for(size)),
            CODEC_FOUNTAIN => Some(FountainCodec::default_codec().segment_count(size)),
            CODEC_YINYANG => Some(YinYangCodec::new(YinYangConfig::default()).strands_for(size)),
            CODEC_HEDGES => Some(HedgesCodec::new(HedgesConfig::default()).strands_for(size)),
            CODEC_YINYANG_SCREENED => Some(ScreenedYinYang::default().strands_for(size)),
            _ => None,
        }
    }

    /// Why no file could have this entry's size and strand counts, if none
    /// could. A header is whatever the reads say it is, so nothing should be
    /// allocated or counted up to on its word before this has passed.
    pub fn impossible(&self) -> Option<String> {
        let needed = self.data_strands_needed()?;
        let (data, parity) = (self.data_strands as usize, self.parity_strands as usize);
        let codec = codec_name(self.codec);
        // Headers in the narrow format kept 65,535 for anything above it.
        let clamped = data == usize::from(u16::MAX) && needed > data;
        let right = if self.codec == CODEC_FOUNTAIN { data >= needed } else { data == needed };
        if !right && !clamped {
            return Some(format!("a {codec} file of {} bytes takes {needed} data strands, not {data}", self.size));
        }
        let limit = match self.codec {
            CODEC_TERNARY | CODEC_TERNARY_SCREENED => TernaryCodec::MAX_STRANDS,
            CODEC_HEDGES => HedgesCodec::MAX_STRANDS.saturating_sub(parity),
            CODEC_YINYANG_SCREENED => ScreenedYinYang::MAX_STRANDS.saturating_sub(parity),
            _ => usize::MAX,
        };
        if needed > limit {
            return Some(format!("{codec} cannot number {needed} data strands{}", if matches!(self.codec, CODEC_HEDGES | CODEC_YINYANG_SCREENED) { " and the parity after them" } else { "" }));
        }
        // Every stripe has as many parity strands as the next, and past 255
        // of them every data strand had a stripe of its own.
        if parity > data.saturating_mul(MAX_PARITY_PER_STRAND) && parity % data != 0 {
            return Some(format!("{data} data strands cannot have {parity} of parity"));
        }
        None
    }

    /// What this entry has that this version would not write, though
    /// releases up to v0.1.97 did.
    pub fn unusual(&self) -> Option<String> {
        let (data, parity) = (self.data_strands as usize, self.parity_strands as usize);
        if self.impossible().is_some() {
            return None;
        }
        if parity > data.saturating_mul(MAX_PARITY_PER_STRAND) {
            return Some(format!(
                "it has {} parity strands per stripe, and this version writes at most 255; more cannot be decoded with, so it is read from its data strands alone",
                parity / data.max(1)
            ));
        }
        let needed = self.data_strands_needed().unwrap_or(0);
        if self.codec == CODEC_YINYANG && needed > YinYangCodec::MAX_STRANDS {
            return Some(format!(
                "it takes {needed} yin-yang strands, and this version writes at most {}; past that their numbers start again from 0, and only the pool directory knows the order",
                YinYangCodec::MAX_STRANDS
            ));
        }
        None
    }
}

/// The longest name of a file that the header can list, in bytes of UTF-8: its
/// length is one byte.
pub const MAX_NAME_BYTES: usize = u8::MAX as usize;

/// Parity strands a data strand can have: a Reed-Solomon stripe is 256
/// strands with at least one of data.
const MAX_PARITY_PER_STRAND: usize = 255;

/// Everything a reader needs before decoding any data strand.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveHeader {
    /// Default codec of the data strands: 1 ternary, 2 fountain,
    /// 3 yin-yang, 4 HEDGES, 5 yin-yang-screened, 6 ternary-screened. Each
    /// file entry also records its own.
    pub codec: u8,
    /// Nucleotides per data strand.
    pub strand_len: u16,
    /// Reed-Solomon parity strands per stripe.
    pub rs_parity: u8,
    pub files: Vec<FileEntry>,
}

#[derive(Debug, Error, PartialEq)]
pub enum BootstrapError {
    #[error("no intact sector-zero strand found")]
    NoSectorZero,
    #[error("sector one is incomplete: found {found} of {expected} strands")]
    IncompleteSectorOne { found: usize, expected: usize },
    #[error("file table is malformed: {0}")]
    BadFileTable(String),
    #[error("header does not fit: {0}")]
    TooLarge(String),
    #[error("the header is in format version {0}, which this version of NucleOS does not know")]
    UnknownFormat(u8),
    #[error("the strands of two archive headers are mixed, and nothing tells them apart: both have {0} sector-one strands")]
    Mixed(usize),
}

/// The strands found for one number of sector-one strands: each distinct
/// one, with how many copies of it there were.
#[derive(Default)]
struct HeaderStrands {
    zero: HashMap<Vec<u8>, usize>,
    ones: BTreeMap<usize, HashMap<Vec<u8>, usize>>,
}

impl HeaderStrands {
    /// The strand the copies agree on. Damage fits the checksum once in
    /// 65,536 times, so a stray copy stands alone among several good ones;
    /// anything seen more often is a strand of another header.
    fn agreed(copies: &HashMap<Vec<u8>, usize>) -> Option<&[u8]> {
        let (best, most) = copies.iter().max_by_key(|(_, &n)| n)?;
        let others = copies.iter().filter(|(bytes, _)| *bytes != best);
        others.map(|(_, &n)| n).all(|n| n == 1 && *most > 2).then_some(best)
    }

    fn read(&self, expected: usize) -> Result<ArchiveHeader, BootstrapError> {
        if self.zero.is_empty() {
            return Err(BootstrapError::NoSectorZero);
        }
        let zero = Self::agreed(&self.zero).ok_or(BootstrapError::Mixed(expected))?;
        let format = zero[2];
        if format != NARROW && format != WIDE {
            return Err(BootstrapError::UnknownFormat(format));
        }
        let found = self.ones.range(..expected).count();
        if found < expected {
            return Err(BootstrapError::IncompleteSectorOne { found, expected });
        }
        let mut table = Vec::new();
        for copies in self.ones.range(..expected).map(|(_, copies)| copies) {
            let strand = Self::agreed(copies).ok_or(BootstrapError::Mixed(expected))?;
            let len = (strand[4] as usize).min(SECTOR_ONE_PAYLOAD);
            table.extend_from_slice(&strand[5..5 + len]);
        }
        Ok(ArchiveHeader {
            codec: zero[3],
            strand_len: u16::from_le_bytes([zero[4], zero[5]]),
            rs_parity: zero[6],
            files: parse_file_table(&table, format)?,
        })
    }
}

impl ArchiveHeader {
    /// The header as DNA in format version 1 or 2: one sector-zero strand
    /// followed by the sector-one strands. Pools are written with version 3
    /// now (`nucle_vfs::header`), which these cannot say everything of.
    pub fn to_strands(&self) -> Result<Vec<DnaStrand>, BootstrapError> {
        self.to_strands_of(1)
    }

    /// The header as DNA with at least `sector_one` sector-one strands: the
    /// ones the file table does not need come last and are empty. For a tube
    /// that holds other headers, which [`Self::from_strands`] tells apart by
    /// how many sector-one strands each has.
    pub fn to_strands_of(&self, sector_one: usize) -> Result<Vec<DnaStrand>, BootstrapError> {
        let fits = |n: u32| n <= u32::from(u16::MAX);
        let format = if self.files.iter().all(|f| fits(f.version) && fits(f.data_strands) && fits(f.parity_strands)) { NARROW } else { WIDE };
        let table = self.file_table(format)?;
        let mut chunks: Vec<&[u8]> = table.chunks(SECTOR_ONE_PAYLOAD).collect();
        chunks.resize(chunks.len().max(sector_one).max(1), &[]);
        if chunks.len() > u8::MAX as usize {
            return Err(BootstrapError::TooLarge(format!("{} sector-one strands (max 255)", chunks.len())));
        }
        let mut zero = Vec::with_capacity(SECTOR_ZERO_BYTES);
        zero.extend_from_slice(&SECTOR_ZERO_TAG);
        zero.push(format);
        zero.push(self.codec);
        zero.extend_from_slice(&self.strand_len.to_le_bytes());
        zero.push(self.rs_parity);
        zero.push(chunks.len() as u8);
        push_crc(&mut zero);
        let mut strands = vec![encode_bytes(&zero)];

        for (i, chunk) in chunks.iter().enumerate() {
            let mut s = Vec::with_capacity(SECTOR_ONE_BYTES);
            s.extend_from_slice(&SECTOR_ONE_TAG);
            s.push(i as u8);
            s.push(chunks.len() as u8);
            s.push(chunk.len() as u8);
            s.extend_from_slice(chunk);
            s.resize(5 + SECTOR_ONE_PAYLOAD, 0);
            push_crc(&mut s);
            strands.push(encode_bytes(&s));
        }
        Ok(strands)
    }

    /// Recover the header from any collection of strands or reads: data
    /// strands, duplicates, damaged copies and leading primer bases are all
    /// tolerated, as long as one intact copy of each header strand exists.
    ///
    /// Of several headers (see [`Self::every_from_strands`]) this gives the
    /// files of all that can be read, and an error only if none can.
    pub fn from_strands(strands: &[DnaStrand]) -> Result<Self, BootstrapError> {
        let mut whole: Option<Self> = None;
        let mut problem = BootstrapError::NoSectorZero;
        for header in Self::every_from_strands(strands) {
            match (header, &mut whole) {
                (Ok(header), None) => whole = Some(header),
                (Ok(header), Some(whole)) => {
                    whole.rs_parity = whole.rs_parity.max(header.rs_parity);
                    for file in header.files {
                        if !whole.files.contains(&file) {
                            whole.files.push(file);
                        }
                    }
                }
                (Err(why), _) => problem = why,
            }
        }
        whole.ok_or(problem)
    }

    /// Every archive header whose sector zero is among `strands`, or why it
    /// cannot be read, by how many sector-one strands each has.
    pub fn every_from_strands(strands: &[DnaStrand]) -> Vec<Result<Self, BootstrapError>> {
        let found = Self::find_strands(strands);
        found.iter().filter(|(_, header)| !header.zero.is_empty()).map(|(&total, header)| header.read(total)).collect()
    }

    /// How many sector-one strands each header among `strands` has, those
    /// with strands missing included: the numbers another header in the same
    /// tube must avoid.
    pub fn sector_one_counts(strands: &[DnaStrand]) -> Vec<usize> {
        Self::find_strands(strands).into_keys().collect()
    }

    /// The bases each kind of header strand starts with, sector zero's and
    /// then sector one's, and how long it is.
    pub fn strand_starts() -> [(DnaStrand, usize); 2] {
        // Six bases to a byte (see `encode_bytes`).
        [(SECTOR_ZERO_TAG, SECTOR_ZERO_BYTES), (SECTOR_ONE_TAG, SECTOR_ONE_BYTES)].map(|(tag, bytes)| (encode_bytes(&tag), 6 * bytes))
    }

    /// Whether any of `strands` is an intact strand of a header, in either
    /// sector.
    pub fn any_strand(strands: &[DnaStrand]) -> bool {
        !Self::find_strands(strands).is_empty()
    }

    /// The intact header strands among `strands`, by how many sector-one
    /// strands their header has.
    fn find_strands(strands: &[DnaStrand]) -> BTreeMap<usize, HeaderStrands> {
        let mut found: BTreeMap<usize, HeaderStrands> = BTreeMap::new();
        // A tag is always the first thing encoded, so it is always the same
        // bases.
        let sectors = [(SECTOR_ZERO_TAG, SECTOR_ZERO_BYTES), (SECTOR_ONE_TAG, SECTOR_ONE_BYTES)].map(|(tag, bytes)| (encode_bytes(&tag), tag, bytes));
        for strand in strands {
            let bases = strand.bases();
            let header_at = |offset: usize| {
                sectors.iter().find_map(|(start, tag, n_bytes)| {
                    let here = bases[offset..].starts_with(start.bases());
                    here.then(|| decode_at(bases, offset, *n_bytes, tag)).flatten()
                })
            };
            let Some(bytes) = (0..bases.len()).find_map(header_at) else { continue };
            if bytes.len() == SECTOR_ZERO_BYTES {
                *found.entry(bytes[7] as usize).or_default().zero.entry(bytes).or_default() += 1;
            } else {
                let (index, total) = (bytes[2] as usize, bytes[3] as usize);
                *found.entry(total).or_default().ones.entry(index).or_default().entry(bytes).or_default() += 1;
            }
        }
        found
    }

    fn file_table(&self, format: u8) -> Result<Vec<u8>, BootstrapError> {
        if self.files.len() > u16::MAX as usize {
            return Err(BootstrapError::TooLarge("more than 65,535 files".into()));
        }
        let mut out = (self.files.len() as u16).to_le_bytes().to_vec();
        for f in &self.files {
            let name = f.name.as_bytes();
            if name.len() > MAX_NAME_BYTES {
                return Err(BootstrapError::TooLarge(format!("file name '{}' exceeds 255 bytes", f.name)));
            }
            out.push(name.len() as u8);
            out.extend_from_slice(name);
            out.push(f.codec);
            out.extend_from_slice(&f.size.to_le_bytes());
            for number in [f.version, f.data_strands, f.parity_strands] {
                // `to_strands` picks the narrow layout only when they fit.
                let width = if format == WIDE { 4 } else { 2 };
                out.extend_from_slice(&number.to_le_bytes()[..width]);
            }
            out.extend_from_slice(&f.hash_prefix);
        }
        Ok(out)
    }
}

fn parse_file_table(table: &[u8], format: u8) -> Result<Vec<FileEntry>, BootstrapError> {
    let bad = |what: &str| BootstrapError::BadFileTable(what.to_string());
    let mut r = Reader { bytes: table, pos: 0 };
    let count = u16::from_le_bytes(r.take::<2>().ok_or_else(|| bad("missing file count"))?) as usize;
    let mut files = Vec::with_capacity(count);
    for _ in 0..count {
        let len = r.take::<1>().ok_or_else(|| bad("truncated name length"))?[0] as usize;
        let name = r.slice(len).ok_or_else(|| bad("truncated name"))?;
        let name = String::from_utf8(name.to_vec()).map_err(|_| bad("name is not UTF-8"))?;
        files.push(FileEntry {
            name,
            codec: r.take::<1>().ok_or_else(|| bad("truncated codec"))?[0],
            size: u32::from_le_bytes(r.take::<4>().ok_or_else(|| bad("truncated size"))?),
            version: r.number(format).ok_or_else(|| bad("truncated version"))?,
            data_strands: r.number(format).ok_or_else(|| bad("truncated data count"))?,
            parity_strands: r.number(format).ok_or_else(|| bad("truncated parity count"))?,
            hash_prefix: r.take::<4>().ok_or_else(|| bad("truncated hash"))?,
            primer: None,
            rs_parity: None,
        });
    }
    Ok(files)
}

/// The format version [`ArchiveHeader::to_table`] writes.
pub const TABLE_VERSION: u8 = 3;

impl ArchiveHeader {
    /// The whole header as bytes, in format version 3:
    ///
    /// - version (3), default codec, strand length (2 bytes, low first) and
    ///   largest parity per stripe;
    /// - the number of files, then for each a length byte and its name in
    ///   UTF-8, its codec, size, version, data strands, parity strands,
    ///   parity strands per stripe, primer pair and four hash bytes;
    /// - a CRC-16/CCITT of all of that, low byte first.
    ///
    /// Codec, parity per stripe and hash bytes are one byte each. The other
    /// numbers take 7 bits to a byte, the lowest first, with the top bit set
    /// on all but the last. A file whose primer pair or parity per stripe is
    /// not known cannot be written.
    pub fn to_table(&self) -> Result<Vec<u8>, BootstrapError> {
        let mut out = vec![TABLE_VERSION, self.codec];
        out.extend_from_slice(&self.strand_len.to_le_bytes());
        out.push(self.rs_parity);
        push_number(&mut out, self.files.len() as u64);
        for f in &self.files {
            let name = f.name.as_bytes();
            let len = u8::try_from(name.len()).map_err(|_| BootstrapError::TooLarge(format!("file name '{}' exceeds 255 bytes", f.name)))?;
            let (Some(primer), Some(per_stripe)) = (f.primer, f.rs_parity) else {
                return Err(BootstrapError::BadFileTable(format!("the primer pair or the parity per stripe of '{}' is not known", f.name)));
            };
            out.push(len);
            out.extend_from_slice(name);
            out.push(f.codec);
            for number in [f.size, f.version, f.data_strands, f.parity_strands] {
                push_number(&mut out, u64::from(number));
            }
            out.push(per_stripe);
            push_number(&mut out, u64::from(primer));
            out.extend_from_slice(&f.hash_prefix);
        }
        push_crc(&mut out);
        Ok(out)
    }

    /// [`Self::to_table`] undone; bytes after the table are ignored.
    pub fn from_table(table: &[u8]) -> Result<Self, BootstrapError> {
        let bad = |what: &str| BootstrapError::BadFileTable(what.to_string());
        let mut r = Reader { bytes: table, pos: 0 };
        let [version, codec, low, high, rs_parity] = r.take::<5>().ok_or_else(|| bad("it is cut short"))?;
        if version != TABLE_VERSION {
            return Err(BootstrapError::UnknownFormat(version));
        }
        let count = r.short_number().ok_or_else(|| bad("missing file count"))?;
        let mut files = Vec::new();
        for _ in 0..count {
            let mut file = || {
                let len = usize::from(r.take::<1>()?[0]);
                let name = String::from_utf8(r.slice(len)?.to_vec()).ok()?;
                let codec = r.take::<1>()?[0];
                let [size, version, data_strands, parity_strands] = [r.short_number()?, r.short_number()?, r.short_number()?, r.short_number()?];
                let rs_parity = Some(r.take::<1>()?[0]);
                let primer = Some(r.short_number()?);
                Some(FileEntry { name, codec, size, version, data_strands, parity_strands, hash_prefix: r.take::<4>()?, primer, rs_parity })
            };
            files.push(file().ok_or_else(|| bad("a file's entry is cut short or not UTF-8"))?);
        }
        let end = r.pos;
        if r.take::<2>() != Some(crc16(&table[..end]).to_le_bytes()) {
            return Err(bad("its checksum does not match"));
        }
        Ok(Self { codec, strand_len: u16::from_le_bytes([low, high]), rs_parity, files })
    }
}

fn push_number(out: &mut Vec<u8>, mut number: u64) {
    while number >= 0x80 {
        out.push(number as u8 | 0x80);
        number >>= 7;
    }
    out.push(number as u8);
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn slice(&mut self, n: usize) -> Option<&[u8]> {
        let s = self.bytes.get(self.pos..self.pos + n)?;
        self.pos += n;
        Some(s)
    }
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.slice(N).and_then(|s| s.try_into().ok())
    }
    /// A number as [`push_number`] writes it, if 32 bits hold it.
    fn short_number(&mut self) -> Option<u32> {
        let mut number = 0u64;
        for shift in [0, 7, 14, 21, 28] {
            let byte = self.take::<1>()?[0];
            number |= u64::from(byte & 0x7F) << shift;
            if byte & 0x80 == 0 {
                return u32::try_from(number).ok();
            }
        }
        None
    }
    /// A version or strand count, in the width `format` gives them.
    fn number(&mut self, format: u8) -> Option<u32> {
        if format == WIDE {
            self.take::<4>().map(u32::from_le_bytes)
        } else {
            self.take::<2>().map(|b| u32::from(u16::from_le_bytes(b)))
        }
    }
}

fn whiten(bytes: &mut [u8]) {
    let mut x: u32 = 0x6E75_636C;
    for b in bytes {
        x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *b ^= (x >> 24) as u8;
    }
}

fn crc16(bytes: &[u8]) -> u16 {
    let mut crc: u16 = 0xFFFF;
    for &b in bytes {
        crc ^= (b as u16) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 != 0 { (crc << 1) ^ 0x1021 } else { crc << 1 };
        }
    }
    crc
}

fn push_crc(bytes: &mut Vec<u8>) {
    let crc = crc16(bytes);
    bytes.extend_from_slice(&crc.to_le_bytes());
}

fn next_base(prev: Nucleotide, trit: u8) -> Nucleotide {
    let mut k = 0;
    for &b in &ORDER {
        if b != prev {
            if k == trit {
                return b;
            }
            k += 1;
        }
    }
    unreachable!("trit is 0, 1 or 2")
}

fn trit_of(prev: Nucleotide, base: Nucleotide) -> Option<u8> {
    let mut k = 0;
    for &b in &ORDER {
        if b != prev {
            if b == base {
                return Some(k);
            }
            k += 1;
        }
    }
    None
}

fn encode_bytes(bytes: &[u8]) -> DnaStrand {
    let mut whitened = bytes.to_vec();
    whiten(&mut whitened);
    let mut prev = Nucleotide::A;
    let mut bases = Vec::with_capacity(bytes.len() * 6);
    for &byte in &whitened {
        let mut digits = [0u8; 6];
        let mut v = byte as u32;
        for d in digits.iter_mut().rev() {
            *d = (v % 3) as u8;
            v /= 3;
        }
        for &t in &digits {
            prev = next_base(prev, t);
            bases.push(prev);
        }
    }
    DnaStrand::new(bases)
}

/// Decode `n_bytes` starting at `offset` and return them if the tag and
/// CRC check out. Every header was written starting from an imagined `A`,
/// so decoding starts from one too, whatever precedes the header in the
/// strand.
fn decode_at(bases: &[Nucleotide], offset: usize, n_bytes: usize, tag: &[u8; 2]) -> Option<Vec<u8>> {
    let needed = n_bytes * 6;
    if offset + needed > bases.len() {
        return None;
    }
    let mut prev = Nucleotide::A;
    let mut out = Vec::with_capacity(n_bytes);
    for chunk in bases[offset..offset + needed].chunks(6) {
        let mut v: u32 = 0;
        for &base in chunk {
            v = v * 3 + trit_of(prev, base)? as u32;
            prev = base;
        }
        out.push(u8::try_from(v).ok()?);
        // Reject early once the (whitened) tag cannot match.
        if out.len() == 2 {
            let mut t = out.clone();
            whiten(&mut t);
            if &t[..] != tag {
                return None;
            }
        }
    }
    whiten(&mut out);
    let body = out.len() - 2;
    if crc16(&out[..body]).to_le_bytes() != out[body..] {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> ArchiveHeader {
        ArchiveHeader {
            codec: 1,
            strand_len: 150,
            rs_parity: 4,
            files: vec![
                FileEntry { name: "vault/patient_records_2026.csv".into(), codec: 1, size: 109, version: 1, data_strands: 4, parity_strands: 4, hash_prefix: [0xde, 0xad, 0xbe, 0xef], primer: None, rs_parity: None },
                FileEntry { name: "vault/genome.fasta".into(), codec: 2, size: 1_048_576, version: 3, data_strands: 36_000, parity_strands: 4_000, hash_prefix: [1, 2, 3, 4], primer: None, rs_parity: None },
            ],
        }
    }

    #[test]
    fn round_trips_through_dna() {
        let h = header();
        let strands = h.to_strands().unwrap();
        assert_eq!(ArchiveHeader::from_strands(&strands).unwrap(), h);
    }

    #[test]
    fn header_strands_have_no_homopolymers_and_balanced_gc() {
        for s in header().to_strands().unwrap() {
            assert!(s.bases().windows(2).all(|w| w[0] != w[1]), "homopolymer in {s}");
            let gc = s.bases().iter().filter(|b| matches!(b, Nucleotide::G | Nucleotide::C)).count() as f64 / s.len() as f64;
            assert!((0.3..=0.7).contains(&gc), "gc {gc} in {s}");
        }
    }

    #[test]
    fn found_among_shuffled_data_strands_with_primers_and_damaged_copies() {
        let h = header();
        let mut pool: Vec<DnaStrand> = (0..50).map(|i| DnaStrand::from_str(&"ACGTTGCA".repeat(10 + i % 5)).unwrap()).collect();
        // The primer ends in G, not the imagined A the header starts from.
        let primer = DnaStrand::from_str("GATTACAGATTACG").unwrap();
        for (i, s) in h.to_strands().unwrap().into_iter().enumerate() {
            // A damaged copy first (one substitution), then an intact one
            // behind a primer.
            let mut damaged = s.bases().to_vec();
            damaged[7] = if damaged[7] == Nucleotide::A { Nucleotide::C } else { Nucleotide::A };
            pool.insert(i * 7 % pool.len(), DnaStrand::new(damaged));
            let mut tagged = primer.bases().to_vec();
            tagged.extend_from_slice(s.bases());
            pool.push(DnaStrand::new(tagged));
        }
        assert_eq!(ArchiveHeader::from_strands(&pool).unwrap(), h);
    }

    /// Headers of three orders in one tube, two of them with file tables of
    /// the same length.
    #[test]
    fn headers_of_different_sizes_are_told_apart() {
        let one = |name: &str| {
            let mut h = header();
            h.files.truncate(1);
            h.files[0].name = name.into();
            h
        };
        let (monday, tuesday, wednesday) = (one("tube/run1.csv"), one("tube/run2.csv"), header());
        let mut tube = monday.to_strands().unwrap();
        let taken = ArchiveHeader::sector_one_counts(&tube);
        assert_eq!(taken, [tube.len() - 1]);

        let mut mixed = tube.clone();
        mixed.extend(tuesday.to_strands().unwrap());
        assert_eq!(ArchiveHeader::from_strands(&mixed), Err(BootstrapError::Mixed(taken[0])));

        let longer = tuesday.to_strands_of(taken[0] + 1).unwrap();
        assert_eq!(ArchiveHeader::from_strands(&longer).unwrap(), tuesday, "a longer header alone reads the same");
        tube.extend(longer);
        tube.extend(wednesday.to_strands_of(taken[0] + 2).unwrap());
        tube.reverse();
        let names: Vec<String> = ArchiveHeader::from_strands(&tube).unwrap().files.into_iter().map(|f| f.name).collect();
        assert_eq!(names, ["tube/run1.csv", "tube/run2.csv", "vault/patient_records_2026.csv", "vault/genome.fasta"]);

        // One of them short of a strand does not hide the others.
        tube.remove(0);
        let read = ArchiveHeader::every_from_strands(&tube);
        assert_eq!((read.len(), read.iter().filter(|h| h.is_ok()).count()), (3, 2));
        assert_eq!(ArchiveHeader::from_strands(&tube).unwrap().files.len(), 2);
    }

    /// A strand damaged so that its checksum fits by chance is outvoted.
    #[test]
    fn a_stray_strand_does_not_displace_good_copies() {
        let h = header();
        let strands = h.to_strands().unwrap();
        let mut stray = decode_at(strands[1].bases(), 0, SECTOR_ONE_BYTES, &SECTOR_ONE_TAG).unwrap();
        stray.truncate(SECTOR_ONE_BYTES - 2);
        stray[9] ^= 0xFF;
        push_crc(&mut stray);
        let mut reads = vec![encode_bytes(&stray)];
        for _ in 0..3 {
            reads.extend(strands.iter().cloned());
        }
        assert_eq!(ArchiveHeader::from_strands(&reads).unwrap(), h);
    }

    #[test]
    fn reports_what_is_missing() {
        let strands = header().to_strands().unwrap();
        assert_eq!(ArchiveHeader::from_strands(&strands[1..]), Err(BootstrapError::NoSectorZero));
        let missing_one: Vec<DnaStrand> = strands.iter().enumerate().filter(|(i, _)| *i != 2).map(|(_, s)| s.clone()).collect();
        assert!(matches!(
            ArchiveHeader::from_strands(&missing_one),
            Err(BootstrapError::IncompleteSectorOne { found, expected }) if found + 1 == expected
        ));
    }

    /// A 2.4 MB ternary file has 96,001 strands, which the header used to
    /// list as 65,535.
    #[test]
    fn counts_past_16_bits_are_kept_and_others_are_written_as_before() {
        let mut h = header();
        let format = |h: &ArchiveHeader| decode_at(h.to_strands().unwrap()[0].bases(), 0, SECTOR_ZERO_BYTES, &SECTOR_ZERO_TAG).unwrap()[2];
        assert_eq!(format(&h), NARROW);
        h.files[1].data_strands = 65_535;
        assert_eq!(format(&h), NARROW);
        assert_eq!(ArchiveHeader::from_strands(&h.to_strands().unwrap()).unwrap(), h);
        h.files[1].data_strands = 96_001;
        h.files[0].version = 70_000;
        assert_eq!(format(&h), WIDE);
        assert_eq!(ArchiveHeader::from_strands(&h.to_strands().unwrap()).unwrap(), h);
    }

    #[test]
    fn counts_that_no_file_could_have_are_told_from_those_one_does() {
        let entry = |codec: u8, size: u32, data_strands: u32, parity_strands: u32| FileEntry {
            name: "f".into(),
            codec,
            size,
            version: 1,
            data_strands,
            parity_strands,
            hash_prefix: [0; 4],
            primer: None,
            rs_parity: None,
        };
        let possible = [
            (CODEC_TERNARY, 1_073, 44, 2),
            (CODEC_TERNARY, 13_286_021, 531_441, 4_186),
            // As a header that kept 16 bits has it.
            (CODEC_TERNARY, 2_400_000, 65_535, 760),
            (CODEC_FOUNTAIN, 1_073, 103, 2),
            (CODEC_FOUNTAIN, 1_073, 5_000, 40),
            (CODEC_YINYANG, 1_073, 31, 2),
            (CODEC_YINYANG, 2_326_524, 65_536, 518),
            (CODEC_HEDGES, 0, 1, 2),
            (CODEC_HEDGES, 300, 19, 4),
            (CODEC_HEDGES, 1, 1, 255),
            (CODEC_HEDGES, 1_048_576, 65_536, 0),
            (CODEC_HEDGES, 1_040_384, 65_024, 512),
            (CODEC_HEDGES, 1_048_576, 65_536, 2),
            // As releases up to v0.1.97 could write them.
            (CODEC_HEDGES, 300, 19, 19 * 256),
            (CODEC_TERNARY, 1_073, 44, 44 * 300),
            (CODEC_YINYANG, 2_400_000, 67_606, 0),
            (CODEC_YINYANG, 2_400_000, 65_535, 534),
            (9, 300, u32::MAX, u32::MAX),
        ];
        for (codec, size, data, parity) in possible {
            assert_eq!(entry(codec, size, data, parity).impossible(), None);
        }
        let impossible = [
            (CODEC_TERNARY, 1_073, 45, 2),
            (CODEC_TERNARY, 13_286_022, 531_442, 0),
            (CODEC_TERNARY, 1_073, 44, 44 * 255 + 1),
            (CODEC_FOUNTAIN, 1_073, 67, 0),
            (CODEC_YINYANG, 2_326_525, 65_536, 0),
            (CODEC_YINYANG, 1_073, u32::MAX, u32::MAX),
            (CODEC_HEDGES, 300, u32::MAX, u32::MAX),
            (CODEC_HEDGES, 300, 19, u32::MAX),
            (CODEC_HEDGES, 268_435_456, 1 << 24, 2),
            (CODEC_HEDGES, u32::MAX, 268_435_456, 0),
        ];
        for (codec, size, data, parity) in impossible {
            assert!(entry(codec, size, data, parity).impossible().is_some(), "{codec} {size} {data} {parity}");
            assert!(entry(codec, size, data, parity).unusual().is_none());
        }
        assert!(entry(CODEC_HEDGES, 300, 19, 19 * 256).unusual().unwrap().contains("256 parity strands per stripe"));
        assert!(entry(CODEC_YINYANG, 2_400_000, 67_606, 0).unusual().unwrap().contains("at most 65536"));
        assert!(entry(CODEC_YINYANG, 2_326_524, 65_536, 518).unusual().is_none());
        assert!(entry(CODEC_HEDGES, 1, 1, 255).unusual().is_none());
    }

    #[test]
    fn a_header_in_a_later_format_is_refused_not_misread() {
        let mut strands = header().to_strands().unwrap();
        let mut zero = decode_at(strands[0].bases(), 0, SECTOR_ZERO_BYTES, &SECTOR_ZERO_TAG).unwrap();
        zero.truncate(SECTOR_ZERO_BYTES - 2);
        zero[2] = 3;
        push_crc(&mut zero);
        strands[0] = encode_bytes(&zero);
        assert_eq!(ArchiveHeader::from_strands(&strands), Err(BootstrapError::UnknownFormat(3)));
    }

    #[test]
    fn tables_round_trip_and_damage_is_noticed() {
        let mut h = header();
        assert!(h.to_table().is_err());
        for (i, f) in h.files.iter_mut().enumerate() {
            (f.primer, f.rs_parity) = (Some(200 * i as u32), Some(4));
        }
        h.files[1].version = 70_000;
        h.files[1].size = u32::MAX;
        let mut table = h.to_table().unwrap();
        // One file takes 12 bytes and its name, if its numbers are small.
        let one = ArchiveHeader { files: vec![FileEntry { name: "vault/data.bin".into(), ..h.files[0].clone() }], ..h.clone() };
        assert_eq!(one.to_table().unwrap().len(), 6 + (12 + 14) + 2);
        table.extend_from_slice(&[0; 9]);
        assert_eq!(ArchiveHeader::from_table(&table).unwrap(), h);
        for at in 0..table.len() - 9 {
            let mut damaged = table.clone();
            damaged[at] ^= 0x10;
            assert!(ArchiveHeader::from_table(&damaged).is_err(), "byte {at}");
        }
        assert!(ArchiveHeader::from_table(&table[..20]).is_err());
        table[0] = 4;
        assert_eq!(ArchiveHeader::from_table(&table), Err(BootstrapError::UnknownFormat(4)));
        let empty = ArchiveHeader { files: vec![], ..h };
        assert_eq!(ArchiveHeader::from_table(&empty.to_table().unwrap()).unwrap(), empty);
    }

    #[test]
    fn empty_archive_still_has_a_header() {
        let h = ArchiveHeader { codec: 3, strand_len: 120, rs_parity: 2, files: vec![] };
        assert_eq!(ArchiveHeader::from_strands(&h.to_strands().unwrap()).unwrap(), h);
    }

    #[test]
    fn whitening_and_crc_are_the_documented_ones() {
        // CRC-16/CCITT-FALSE check value.
        assert_eq!(crc16(b"123456789"), 0x29B1);
        let mut zeros = [0u8; 3];
        whiten(&mut zeros);
        let mut x: u32 = 0x6E75_636C;
        let expect: Vec<u8> = (0..3)
            .map(|_| {
                x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (x >> 24) as u8
            })
            .collect();
        assert_eq!(zeros.to_vec(), expect);
    }
}
