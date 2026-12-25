//! The archive header as strands, and found again in reads.
//!
//! The header lists the files a pool holds, so nothing can be restored
//! without it, and it used to be the least protected part of the pool: its
//! strands had no parity, no code that corrects an error, and no primers to
//! tell them from the rest. In format version 3 they have all three:
//!
//! 1. The header is a table of bytes
//!    ([`ArchiveHeader::to_table`](nucle_codec::bootstrap::ArchiveHeader::to_table)),
//!    padded with zeros to whole rows of [`ROW_BYTES`].
//! 2. Rows go into stripes of up to [`STRIPE_ROWS`], and each stripe gets
//!    Reed-Solomon parity rows, a quarter as many as it has rows and at
//!    least [`LEAST_PARITY`] ([`nucle_ecc::reed_solomon`]: the data rows are
//!    the values at 0, 1, ... of a polynomial over GF(256) with the modulus
//!    0x11D, and the parity rows its next values, byte by byte). A small
//!    header loses half its strands before it is lost.
//! 3. Each row becomes one HEDGES strand ([`nucle_codec::hedges`]): the
//!    row's number, the count of data rows, low byte first, and the row.
//!    Data rows are numbered from 0, and parity row `j` of stripe `s`
//!    `0x8000 + 64 * s + j`. The code is the files', with a salt of its own,
//!    [`SALT`], so a header strand never decodes as a file's or the other
//!    way round.
//! 4. Every strand lies between one fixed pair of primers, [`primers`],
//!    which no file is given.
//!
//! A tube filled in several rounds holds a header for each. Every strand of
//! a header says how many data rows it has, so headers that differ in that
//! number are told apart, and a header can be given more rows than it needs,
//! of zeros, to have a number of its own ([`header_strands_of`]).
//!
//! Headers in versions 1 and 2 (`nucle_codec::bootstrap`) are read as before.

use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::bootstrap::{ArchiveHeader, BootstrapError, MissingStrand, PartialHeader};
use nucle_codec::hedges::{HedgesCodec, HedgesConfig};
use nucle_ecc::cluster::{bounded_edit_distance, cluster_reads, ClusterConfig};
use nucle_ecc::consensus::{build_consensus, build_consensus_with_length};
use nucle_ecc::parallel::{one_of_few, parallel_map};
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig};
use nucle_index::locate::{Located, Motif, PrimerSearch, MAX_READ_BASES};
use nucle_index::primer::PrimerPair;
use crate::parity_choice::consistent;
use crate::restore::Starts;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Table bytes in each row.
pub const ROW_BYTES: usize = 14;
/// Data rows in a stripe.
pub const STRIPE_ROWS: usize = 100;
/// Parity rows of the smallest stripe.
pub const LEAST_PARITY: usize = 3;
/// The salt of the header's HEDGES code: `NUCLEHDR`.
pub const SALT: u64 = 0x4E55_434C_4548_4452;

const PARITY_FROM: usize = 0x8000;
const PARITY_PER_STRIPE: usize = 64;
/// Search states for one read. Past this a read is left to the consensus of
/// its cluster.
const READ_EXPANSIONS: usize = 50_000;
/// Reads of headers looked at, unless a header says it has so many strands
/// that this is under [`READS_PER_STRAND`] of each.
const MAX_HEADER_READS: usize = 20_000;
const READS_PER_STRAND: usize = 16;
/// Reads of them sorted by likeness first, which takes the time of comparing
/// many of them with many others. If these gave something and not enough,
/// [`MORE`] times as many are sorted, and so on.
const SORTED_FIRST: usize = 2_048;
const MORE: usize = 4;
/// Strands of each sector of an older header sorted by likeness first: 4 of
/// each of the 256 that the largest has, of which some give it right.
const OLD_STRANDS_FIRST: usize = 1_024;
/// And at most, if one did: 64 of each. An older header has no parity, so
/// every one of its strands must come out right.
const MAX_OLD_STRANDS: usize = 64 * 256;
/// Consensuses of each sector that came out wrong whose other reads are
/// looked for, and the run of bases a read must share with one.
const MOST_BAITS: usize = 4_096;
const BAIT_SEED: usize = 12;
/// Strands of the headers known that a read is compared with.
const MOST_ALIKE: usize = 16;
/// Bases at the start of a strand that have its number.
const START: usize = 16;
/// The same of a strand of an older header, with all that is known of it if
/// its number is.
const NUMBERED: usize = 30;
/// Reads, or clusters of them, decoded at a time.
const AT_ONCE: usize = 64;
/// Reads decoded one by one even if a header is complete sooner, in case
/// there is another with fewer reads.
const ENOUGH_READS: usize = 1_024;
/// Times the reads unlike the headers found are looked at for one more.
const MORE_HEADERS: usize = 8;
/// Of those reads, how many are given the longest search.
const CLOSELY: usize = 64;

/// The primer pair every header strand carries. Both primers are at least 6
/// edits from every primer in the first 4,096 pairs of the library files draw
/// from, on either strand; a primer is found in a read at up to 4.
pub fn primers() -> PrimerPair {
    let strand = |bases: &str| DnaStrand::from_str(bases).expect("the header's primers are written in A, C, G and T");
    PrimerPair::new("header", strand("AACTTATCCTGGATGCCTCG"), strand("TTCTACAACAACGCGCACAG"))
}

fn codec() -> HedgesCodec {
    HedgesCodec::new(HedgesConfig { payload_bytes: 2 + ROW_BYTES, salt: SALT, ..HedgesConfig::default() })
}

fn parity_rows(data_rows: usize) -> usize {
    data_rows.div_ceil(4).max(LEAST_PARITY)
}

/// The header's strands, primers included, data rows first.
pub fn header_strands(header: &ArchiveHeader) -> Result<Vec<DnaStrand>, String> {
    header_strands_of(header, 1)
}

/// The header's strands with at least `data_rows` data rows: for a tube with
/// headers of other sizes in it (see [`row_counts`]).
pub fn header_strands_of(header: &ArchiveHeader, data_rows: usize) -> Result<Vec<DnaStrand>, String> {
    let (data, rows) = rows_of(header, data_rows)?;
    let (codec, pair) = (codec(), primers());
    let strand = |(number, row): Row| {
        let mut payload = (data as u16).to_le_bytes().to_vec();
        payload.extend_from_slice(&row);
        pair.tag_strand(&codec.strand_for(u32::from(number), &payload))
    };
    Ok(rows.into_iter().map(strand).collect())
}

/// A row's number and what is in it.
type Row = (u16, Vec<u8>);

/// How many data rows a header needs.
pub fn data_rows(header: &ArchiveHeader) -> Result<usize, String> {
    Ok(rows_of(header, 1)?.0)
}

/// Whether a strand lies between the header's primers.
pub fn is_header_strand(strand: &DnaStrand) -> bool {
    !PrimerSearch::new([&primers()]).locate(strand).is_empty()
}

/// How many data rows the header has, if it is to have at least `least`,
/// and every row of it, data and parity, with its number.
fn rows_of(header: &ArchiveHeader, least: usize) -> Result<(usize, Vec<Row>), String> {
    let mut table = header.to_table().map_err(|e| e.to_string())?;
    table.resize(table.len().next_multiple_of(ROW_BYTES).max(least * ROW_BYTES), 0);
    let data: Vec<Vec<u8>> = table.chunks(ROW_BYTES).map(<[u8]>::to_vec).collect();
    if data.len() > PARITY_FROM {
        return Err(BootstrapError::TooLarge(format!("{} rows (at most {PARITY_FROM})", data.len())).to_string());
    }
    let mut rows: Vec<Row> = (0..).zip(data.iter().cloned()).collect();
    for (s, stripe) in data.chunks(STRIPE_ROWS).enumerate() {
        let parity = ReedSolomon::new(RsConfig::new(parity_rows(stripe.len()))).encode_block(stripe).map_err(|e| e.to_string())?;
        rows.extend(parity.into_iter().enumerate().map(|(j, row)| ((PARITY_FROM + PARITY_PER_STRIPE * s + j) as u16, row)));
    }
    Ok((data.len(), rows))
}

/// The header from sequencing reads: in either direction, behind adapters,
/// with errors, among any others. Where there are several, the files of all
/// that can be read, and an error only if none can.
pub fn read_header(reads: &[DnaStrand]) -> Result<ArchiveHeader, String> {
    let (whole, problems) = merged(read_headers(reads));
    whole.ok_or_else(|| problems.into_iter().next().unwrap_or_default())
}

/// The files of every header that could be read, as one header, and why the
/// others could not.
pub fn merged(headers: Vec<Result<ArchiveHeader, String>>) -> (Option<ArchiveHeader>, Vec<String>) {
    let mut whole: Option<ArchiveHeader> = None;
    let mut problems = Vec::new();
    for header in headers {
        match (header, &mut whole) {
            (Err(why), _) => problems.push(why),
            (Ok(header), None) => whole = Some(header),
            (Ok(header), Some(whole)) => {
                whole.rs_parity = whole.rs_parity.max(header.rs_parity);
                for file in header.files {
                    if !whole.files.contains(&file) {
                        whole.files.push(file);
                    }
                }
            }
        }
    }
    (whole, problems)
}

/// Every header there are strands of among sequencing reads, or why it
/// cannot be read. Never empty. Of any number of reads, only those with the
/// header's primers, or the first bases of a strand of an older one, are
/// looked at closely. How many has a limit, which is low until some of them
/// turn out to be a header's.
pub fn read_headers(reads: &[DnaStrand]) -> Vec<Result<ArchiveHeader, String>> {
    headers_and_others(reads).headers
}

/// What reads say of archive headers.
#[derive(Debug, Clone, Default)]
pub struct HeadersRead {
    /// As [`read_headers`] gives them.
    pub headers: Vec<Result<ArchiveHeader, String>>,
    /// How many reads seem to be of the header of yet another archive, too few
    /// or too noisy to say more of it.
    pub of_no_header: usize,
    /// If there is no header but part of an older one, the files that part
    /// lists for sure, and what is missing. The last of `headers` is then why
    /// it cannot be read.
    pub partly: Option<(ArchiveHeader, String)>,
}

/// [`read_headers`], and what else the reads say.
pub fn headers_and_others(reads: &[DnaStrand]) -> HeadersRead {
    let Looked { rows, with_primers, of_no_header } = header_rows(reads);
    let mut headers = rows.headers();
    let mut old = OldStrands::among(reads);
    let mut older = ArchiveHeader::every_from_strands(&old.right);
    let mut partly = None;
    if !headers.iter().any(Result::is_ok) && !older.iter().any(Result::is_ok) {
        old.vote(reads);
        match ArchiveHeader::from_strands(&old.right) {
            Ok(header) => return HeadersRead { headers: vec![Ok(header)], ..HeadersRead::default() },
            // Part of one, so what is missing is worth saying.
            Err(why) if !old.right.is_empty() => {
                let part = ArchiveHeader::partly_from_strands(&old.right);
                // What is missing can be the empty strands at the end.
                if let Some(part) = part.as_ref().filter(|part| part.files == Some(part.header.files.len())) {
                    return HeadersRead { headers: vec![Ok(part.header.clone())], ..HeadersRead::default() };
                }
                partly = part.filter(|part| !part.header.files.is_empty()).map(|part| (what_is_missing(&part), part)).map(|(what, part)| (part.header, what));
                older = vec![Err(why)];
            }
            Err(_) => older.clear(),
        }
    }
    headers.extend(older.into_iter().map(|header| header.map_err(|e| e.to_string())));
    if headers.is_empty() {
        headers.push(Err(format!(
            "of {} reads, {with_primers} have the primers of an archive header and {} the first bases of a strand of an older one ({} compared), and they give none",
            reads.len(),
            old.found.len(),
            old.compared,
        )));
    }
    HeadersRead { headers, of_no_header, partly }
}

/// What to say of a header with strands missing.
fn what_is_missing(part: &PartialHeader) -> String {
    let bytes: Vec<String> = part.missing.iter().map(|(first, last)| format!("{first} to {last}")).collect();
    let listed = part.header.files.len();
    let files = match part.files {
        Some(files) => format!("{} of its {files} files {} not listed", files - listed, if files - listed == 1 { "is" } else { "are" }),
        None => "how many files it lists is not known, and some may be missing".to_string(),
    };
    format!("the archive header has a gap: {}. Bytes {} of its file table are not known: {files}", part.why, bytes.join(" and "))
}

/// What reads hold from the first bases of an older header's strands on.
/// Those strands have no primers, but the first 12 bases of each are one of
/// two sequences. One random read of 150 bases in 1,000 has either by chance,
/// with up to one error and enough bases after it, and 5 in 6 nanopore reads
/// of a header do.
struct OldStrands {
    found: Vec<OldStrand>,
    /// Strands with the checksum they were written with.
    right: Vec<DnaStrand>,
    /// How many of those found were compared with each other.
    compared: usize,
}

struct OldStrand {
    /// Of sector zero, or one.
    sector: usize,
    /// Edits in its first bases.
    errors: usize,
    bases: DnaStrand,
}

/// A strand of `len` bases that starts at `at` in a read, if as good as all
/// of it is there. Errors make a read of it a few bases shorter or longer, so
/// a read that ends about where the strand does ends with it.
fn cut_out(read: &[Nucleotide], at: usize, len: usize) -> Option<DnaStrand> {
    let slack = len / 16 + 2;
    let rest = &read[at.min(read.len())..];
    (rest.len() + slack >= len).then(|| DnaStrand::new(if rest.len() <= len + slack { rest.to_vec() } else { rest[..len].to_vec() }))
}

impl OldStrands {
    fn among(reads: &[DnaStrand]) -> Self {
        let starts = ArchiveHeader::strand_starts().map(|(start, len)| (Motif::new(&start, 1), len));
        let in_read = |read: &DnaStrand| -> Vec<OldStrand> {
            let mut found = Vec::new();
            for bases in [read.bases(), read.reverse_complement().bases()] {
                for (sector, (motif, len)) in starts.iter().enumerate() {
                    let here = motif.starts(bases).filter_map(|(at, errors)| Some(OldStrand { sector, errors, bases: cut_out(bases, at, *len)? }));
                    found.extend(here);
                }
            }
            found
        };
        let found: Vec<OldStrand> = parallel_map(reads, in_read).into_iter().flatten().collect();
        let right = found.iter().filter(|strand| strand.errors == 0 && is_right(&strand.bases)).map(|strand| strand.bases.clone()).collect();
        Self { found, right, compared: 0 }
    }

    /// The strands of a sector that go into the consensus: those with its
    /// exact first bases before those with an error in them, and of either
    /// an even selection if there are more than `most`.
    fn likeliest(&self, sector: usize, most: usize) -> Vec<DnaStrand> {
        let mut chosen = Vec::new();
        for errors in [0, 1] {
            let these: Vec<&OldStrand> = self.found.iter().filter(|strand| strand.sector == sector && strand.errors == errors).collect();
            let room = these.len().min(most - chosen.len());
            chosen.extend(evenly(these.len(), room).map(|i| these[i].bases.clone()));
        }
        chosen
    }

    /// Adds the strands that come out right by consensus of those like each
    /// other, until there is a header: of a few first, and of more if these
    /// seem to be of one.
    fn vote(&mut self, reads: &[DnaStrand]) {
        let mut wrong: [Vec<DnaStrand>; 2] = Default::default();
        for most in std::iter::successors(Some(OLD_STRANDS_FIRST), |&most| (most < MAX_OLD_STRANDS).then_some(most * MORE)) {
            let sectors = [0, 1].map(|sector| self.likeliest(sector, most));
            let compared = sectors.iter().map(Vec::len).sum();
            if compared == self.compared {
                break;
            }
            self.compared = compared;
            let mut alike = false;
            for ((likeliest, (_, len)), wrong) in sectors.iter().zip(ArchiveHeader::strand_starts()).zip(&mut wrong) {
                let clusters = cluster_reads(likeliest, &ClusterConfig::fitted(likeliest));
                alike |= clusters.iter().any(|cluster| cluster.len() > 2);
                let groups: Vec<Vec<DnaStrand>> = clusters.iter().map(|cluster| cluster.iter().take(64).map(|&i| likeliest[i].clone()).collect()).collect();
                *wrong = self.add_right(&groups, len);
            }
            if ArchiveHeader::from_strands(&self.right).is_ok() || !alike && self.right.is_empty() {
                return;
            }
            // Which takes less time than to compare more reads.
            self.look_by_number(reads);
            if ArchiveHeader::from_strands(&self.right).is_ok() {
                return;
            }
        }
        // One read in 6 is not among those found, for the errors in its first
        // bases, but is like the consensus of those that are.
        for (baits, (_, len)) in wrong.iter().zip(ArchiveHeader::strand_starts()) {
            let groups = Baits::unlike_each_other(baits, len).reads(reads);
            self.add_right(&groups, len);
        }
        self.look_by_number(reads);
    }

    /// Adds strands that are missing of a header, by their number, which is
    /// known, and with it the first 24 bases or 30. Strands of files with
    /// names that are alike differ in as few as 15 bases of 162, so that the
    /// reads of several are sorted together and voted as one.
    fn look_by_number(&mut self, reads: &[DnaStrand]) {
        /// Times the reads are given to the strands and voted.
        const ROUNDS: usize = 4;
        /// Reads that are looked at of each strand, and voted at once.
        const READS: usize = 64;
        let len = ArchiveHeader::strand_starts()[1].1;
        // What the strands that are missing were voted to be, by number.
        let mut voted: BTreeMap<(usize, usize), DnaStrand> = BTreeMap::new();
        for round in 0..ROUNDS {
            let missing = ArchiveHeader::missing_strands(&self.right);
            if missing.is_empty() {
                break;
            }
            // One can have been voted right among the reads of another.
            voted.retain(|number, _| missing.iter().any(|strand| (strand.index, strand.of) == *number));
            let right = ArchiveHeader::sector_one_strands(&self.right);
            let mut groups: BTreeMap<(usize, usize), Vec<(usize, DnaStrand)>> = BTreeMap::new();
            if round == 0 {
                let starts: Vec<&[Nucleotide]> = missing.iter().map(|strand| strand.start.bases()).chain(right.iter().map(|(_, strand)| &strand.bases()[..NUMBERED])).collect();
                let motifs: Vec<Motif> = starts.iter().map(|start| Motif::new(&DnaStrand::new(start.to_vec()), start.len() / 4)).collect();
                let ones = self.likeliest(1, READS * missing[0].of);
                let fits = |read: &DnaStrand| {
                    let start = &read.bases()[..read.len().min(NUMBERED + 8)];
                    let mut errors: Vec<(usize, usize)> = motifs.iter().enumerate().filter_map(|(i, motif)| Some((motif.starts(start).map(|(at, errors)| at + errors).min()?, i))).collect();
                    errors.sort_unstable();
                    // Not if two fit as well.
                    let best = *errors.first()?;
                    errors.get(1).is_none_or(|second| second.0 > best.0).then_some(best)
                };
                for (read, fits) in ones.iter().zip(parallel_map(&ones, fits)) {
                    if let Some((errors, strand)) = fits.and_then(|(errors, i)| Some((errors, missing.get(i)?))) {
                        groups.entry((strand.index, strand.of)).or_default().push((errors, read.clone()));
                    }
                }
            } else {
                // Reads whose first bases have too many errors for the number
                // are like the strand all the same.
                let known: Vec<((usize, usize), DnaStrand)> = right.into_iter().chain(voted.clone()).collect();
                let strands: Vec<DnaStrand> = known.iter().map(|(_, strand)| strand.clone()).collect();
                let of_known = Known::new(&strands, len);
                let nearest = |read: &DnaStrand| {
                    let turned = read.reverse_complement();
                    [read.bases(), turned.bases()].into_iter().filter_map(|bases| of_known.nearest(bases)).min_by_key(|(errors, ..)| *errors)
                };
                for (errors, i, read) in parallel_map(reads, nearest).into_iter().flatten() {
                    if voted.contains_key(&known[i].0) {
                        groups.entry(known[i].0).or_default().push((errors, read));
                    }
                }
            }
            for group in groups.values_mut() {
                group.sort_by_key(|&(errors, _)| errors);
                group.truncate(READS);
            }
            let groups: Vec<((usize, usize), Vec<DnaStrand>)> = groups.into_iter().map(|(number, group)| (number, group.into_iter().map(|(_, read)| read).collect())).collect();
            voted.clear();
            let missing: BTreeMap<(usize, usize), &MissingStrand> = missing.iter().map(|strand| ((strand.index, strand.of), strand)).collect();
            let votes = parallel_map(&groups, |(number, group)| match vote_right(group, len) {
                // Once the group is of those that are nearest to it.
                (None, wrong) if round > 0 => (missing[number].from_reads(group), wrong),
                voted => voted,
            });
            for ((number, _), (right, wrong)) in groups.iter().zip(votes) {
                match (right, wrong) {
                    (Some(right), _) => self.right.push(right),
                    (None, Some(wrong)) => {
                        // Its first bases are known.
                        let start = missing[number].start.bases();
                        let rest = wrong.bases().get(start.len()..).unwrap_or_default();
                        voted.insert(*number, DnaStrand::new([start, rest].concat()));
                    }
                    (None, None) => {}
                }
            }
        }
    }

    /// Adds the consensus of each group that is right, as voted or as
    /// polished to the length of the sector's strands: that recovers strands
    /// a plain vote of a few noisy reads gets wrong. Returns the others.
    fn add_right(&mut self, groups: &[Vec<DnaStrand>], len: usize) -> Vec<DnaStrand> {
        let voted = parallel_map(groups, |group| vote_right(group, len));
        let (right, wrong): (Vec<_>, Vec<_>) = voted.into_iter().unzip();
        self.right.extend(right.into_iter().flatten());
        wrong.into_iter().flatten().collect()
    }
}

/// The consensus of a group if it is right, or else what it is.
fn vote_right(group: &[DnaStrand], len: usize) -> (Option<DnaStrand>, Option<DnaStrand>) {
    let polished = build_consensus_with_length(group, len).map(|voted| voted.sequence);
    let plain = build_consensus(group).map(|voted| voted.sequence);
    let right = [&polished, &plain].into_iter().flatten().find(|strand| is_right(strand)).cloned();
    let wrong = if right.is_none() { polished.or(plain) } else { None };
    (right, wrong)
}

fn is_right(strand: &DnaStrand) -> bool {
    ArchiveHeader::any_strand(std::slice::from_ref(strand))
}

/// Strands of `len` bases to find those like them.
struct Baits<'a> {
    baits: Vec<&'a DnaStrand>,
    /// The baits with each run of [`BAIT_SEED`] bases, and where.
    seeds: HashMap<&'a [Nucleotide], Vec<(usize, usize)>>,
    len: usize,
}

impl<'a> Baits<'a> {
    /// One base in so many may differ from the bait. Nanopore reads of a
    /// strand of 162 bases differ from it by up to 20. The strands of a
    /// header have much in common, and some differ by less than that.
    const ALIKE: usize = 6;

    /// Of strands that are alike, the first alone: two consensuses of one
    /// strand's reads would share those between them.
    fn unlike_each_other(strands: &'a [DnaStrand], len: usize) -> Self {
        let mut all = Self { baits: Vec::new(), seeds: HashMap::new(), len };
        for strand in strands {
            if all.baits.len() == MOST_BAITS {
                break;
            }
            if all.like([strand.bases()]).is_none() {
                // The first bases are the same in all.
                all.add(strand, 1, 4);
            }
        }
        all
    }

    /// Adds a strand, to be found by its runs of bases that start `apart`
    /// from each other and are not in `most` others.
    fn add(&mut self, strand: &'a DnaStrand, apart: usize, most: usize) {
        for (at, seed) in strand.bases().windows(BAIT_SEED).enumerate().step_by(apart) {
            let places = self.seeds.entry(seed).or_default();
            if places.len() < most {
                places.push((self.baits.len(), at));
            }
        }
        self.baits.push(strand);
    }

    /// The baits that have runs of bases in common with a read, those with
    /// most first, and where each would start in it.
    fn in_common(&self, bases: &[Nucleotide]) -> Vec<(usize, usize)> {
        let mut shared: Vec<(usize, usize, usize)> = Vec::new();
        for (i, seed) in bases.windows(BAIT_SEED).enumerate().take(MAX_READ_BASES) {
            for &(bait, at) in self.seeds.get(seed).into_iter().flatten() {
                match shared.iter_mut().find(|(other, ..)| *other == bait) {
                    Some((_, count, _)) => *count += 1,
                    None => shared.push((bait, 1, i.saturating_sub(at))),
                }
            }
        }
        shared.sort_by_key(|&(bait, count, _)| (std::cmp::Reverse(count), bait));
        // About at the read's start is at its start.
        shared.into_iter().map(|(bait, _, at)| (bait, if at <= self.len / 16 + 2 { 0 } else { at })).collect()
    }

    /// The strand in a read, given in the directions to look in, that is most
    /// like a bait, and which. The two baits it has most runs of bases in
    /// common with are compared with it.
    fn like<'b>(&self, directions: impl IntoIterator<Item = &'b [Nucleotide]>) -> Option<(usize, DnaStrand)> {
        let mut best: Option<(usize, usize, DnaStrand)> = None;
        for bases in directions {
            for (bait, at) in self.in_common(bases).into_iter().take(2) {
                let Some(strand) = cut_out(bases, at, self.len) else { continue };
                let within = best.as_ref().map_or(self.len / Self::ALIKE, |(errors, ..)| errors.saturating_sub(1));
                if let Some(errors) = bounded_edit_distance(strand.bases(), self.baits[bait].bases(), within) {
                    best = Some((errors, bait, strand));
                }
            }
        }
        best.map(|(_, bait, strand)| (bait, strand))
    }

    /// The strands in `reads` that are like each, up to 64 of them.
    fn reads(&self, reads: &[DnaStrand]) -> Vec<Vec<DnaStrand>> {
        let mut groups: Vec<Vec<DnaStrand>> = vec![Vec::new(); self.baits.len()];
        if self.baits.is_empty() {
            return groups;
        }
        for (bait, strand) in parallel_map(reads, |read| self.like([read.bases(), read.reverse_complement().bases()])).into_iter().flatten() {
            groups[bait].push(strand);
        }
        groups.into_iter().map(|group| evenly(group.len(), 64).map(|i| group[i].clone()).collect()).collect()
    }
}

/// The strands of the headers that were read, to tell which reads are theirs.
/// Many can be alike: archives can list nearly the same, and one archive can
/// have many files with names that are. A read of one strand is further from
/// one that is like it than reads are from their own, so all are kept.
struct Known<'a> {
    baits: Baits<'a>,
    /// How the strands start, and which start like that.
    starts: Starts,
    of_start: HashMap<u32, Vec<usize>>,
}

impl<'a> Known<'a> {
    fn new(strands: &'a [DnaStrand], len: usize) -> Self {
        let mut baits = Baits { baits: Vec::new(), seeds: HashMap::new(), len };
        // Fewer runs of bases of each if they are many, for the memory.
        let apart = strands.len().div_ceil(MOST_BAITS);
        let mut of_start: HashMap<u32, Vec<usize>> = HashMap::new();
        for (i, strand) in strands.iter().enumerate() {
            baits.add(strand, apart, MOST_ALIKE);
            of_start.entry(Starts::packed(&strand.bases()[..START])).or_default().push(i);
        }
        Self { baits, starts: Starts::new(strands.iter().map(DnaStrand::bases), START), of_start }
    }

    /// The strand that a read can be of with the fewest errors: these, which
    /// strand it is and what the read has of it. Compared are those that have
    /// the most runs of bases in common with it and, if it is none of them,
    /// those that have its number, by which strands differ that are otherwise
    /// the same.
    fn nearest(&self, read: &[Nucleotide]) -> Option<(usize, usize, DnaStrand)> {
        let len = self.baits.len;
        let best = RefCell::new(None);
        let compare = |strand: usize, at: usize| {
            let within = best.borrow().as_ref().map_or(Some(len / Baits::ALIKE), |(errors, ..): &(usize, usize, DnaStrand)| errors.checked_sub(1));
            let Some((within, part)) = within.zip(cut_out(read, at, len)) else { return };
            if let Some(errors) = bounded_edit_distance(part.bases(), self.baits.baits[strand].bases(), within) {
                best.replace(Some((errors, strand, part)));
            }
        };
        self.baits.in_common(read).into_iter().take(MOST_ALIKE).for_each(|(strand, at)| compare(strand, at));
        if best.borrow().is_none() {
            self.starts.any(&DnaStrand::new(read.to_vec()), |start| {
                self.of_start[&start].iter().for_each(|&strand| compare(strand, 0));
                false
            });
        }
        best.into_inner()
    }

    fn errors(&self, read: &DnaStrand) -> Option<usize> {
        self.nearest(read.bases()).map(|(errors, ..)| errors)
    }

    /// Whether a read that is of no whole strand is of these all the same: it
    /// begins as one does and goes on, from some base, as one ends. Molecules
    /// lack a stretch of their strand now and then, and all their reads do.
    /// Counted as errors, the bases that are not there would be too many. A
    /// read can also begin as one strand and go on as another.
    fn has_parts(&self, read: &DnaStrand) -> bool {
        let read = read.bases();
        let mut strands: BTreeSet<usize> = self.baits.in_common(read).into_iter().take(MOST_ALIKE).map(|(strand, _)| strand).collect();
        let numbered = RefCell::new(Vec::new());
        self.starts.any(&DnaStrand::new(read.to_vec()), |start| {
            numbered.borrow_mut().extend(self.of_start[&start].iter().copied().take(MOST_ALIKE));
            false
        });
        strands.extend(numbered.into_inner());
        // The errors in the first bases of the read, however many, as the
        // first of a strand, and in the last as its last.
        let mut first = vec![usize::MAX; read.len() + 1];
        let mut last = first.clone();
        let turned = |bases: &[Nucleotide]| bases.iter().rev().copied().collect::<Vec<_>>();
        let backwards = turned(read);
        for strand in strands {
            let strand = self.baits.baits[strand].bases();
            fewest_errors(read, strand, &mut first);
            fewest_errors(&backwards, &turned(strand), &mut last);
        }
        let most = read.len() / Baits::ALIKE;
        first.iter().zip(last.iter().rev()).any(|(first, last)| first.saturating_add(*last) <= most)
    }
}

/// The errors in the first bases of a read, for each number of them, as the
/// first of a strand, however many, where that is less than in `fewest`.
fn fewest_errors(read: &[Nucleotide], strand: &[Nucleotide], fewest: &mut [usize]) {
    let mut errors: Vec<usize> = (0..=strand.len()).collect();
    fewest[0] = 0;
    for (i, base) in read.iter().enumerate() {
        let mut before = std::mem::replace(&mut errors[0], i + 1);
        for (at, of_strand) in strand.iter().enumerate() {
            let same = before + usize::from(of_strand != base);
            before = errors[at + 1];
            errors[at + 1] = same.min(before + 1).min(errors[at] + 1);
        }
        let least = errors.iter().min().copied().unwrap_or(usize::MAX);
        fewest[i + 1] = fewest[i + 1].min(least);
    }
}

/// `count` of the numbers below `of`, evenly spaced.
pub(crate) fn evenly(of: usize, count: usize) -> impl Iterator<Item = usize> {
    let count = count.min(of);
    (0..count).map(move |i| i * of / count)
}

/// The numbers below `of` in such an order that the first [`ENOUGH_READS`]
/// are evenly spaced, and so are the next ones between them. As they are if
/// there are no more than that.
fn spread(of: usize) -> impl Iterator<Item = usize> {
    let step = of.div_ceil(ENOUGH_READS).max(1);
    (0..step).flat_map(move |from| (from..of).step_by(step))
}

/// How many data rows each header among `strands` has, those that cannot be
/// read included: the numbers that another header in the same tube must not
/// have.
pub fn row_counts(strands: &[DnaStrand]) -> Vec<usize> {
    header_rows(strands).rows.sizes()
}

/// What reads say the rows of one header are: how many of them, or of their
/// consensuses, have each.
type Votes = BTreeMap<Row, usize>;

/// Rows of headers, by how many data rows their header has.
#[derive(Default)]
struct Rows {
    of_size: BTreeMap<usize, Votes>,
    /// Those that a read is the strand of, base for base. No mistake is.
    sure: BTreeSet<(usize, Row)>,
    /// Those whose strand is as near to a read as noisy reads are to theirs.
    near: BTreeSet<(usize, Row)>,
    /// The headers read so far. What is said by reads that are of none of
    /// them does not change them.
    read: Vec<(usize, ArchiveHeader)>,
}

impl Rows {
    /// A row as [`codec`] decodes it, whose numbers have two bytes.
    /// So many `reads` say so, with so many `errors` in the row's strand if
    /// it is near to them.
    fn add(&mut self, (number, payload): (u32, Vec<u8>), reads: usize, errors: Option<usize>) {
        let number = number as u16;
        let data = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
        if (1..=PARITY_FROM).contains(&data) {
            let row = (number, payload[2..].to_vec());
            *self.of_size.entry(data).or_default().entry(row.clone()).or_default() += reads;
            match errors {
                Some(0) => self.sure.insert((data, row)),
                Some(_) => self.near.insert((data, row)),
                None => false,
            };
        }
    }

    /// The sizes there are headers of. One in some hundreds of the reads that
    /// cannot be read decodes as something it is not, with a size that no
    /// other read has.
    fn sizes(&self) -> Vec<usize> {
        let votes: Vec<(usize, usize)> = self.of_size.iter().map(|(&data, votes)| (data, votes.values().sum())).collect();
        let most = votes.iter().map(|&(_, votes)| votes).max().unwrap_or(0);
        let for_sure: BTreeSet<usize> = self.sure.iter().chain(&self.near).map(|(data, _)| *data).chain(self.read.iter().map(|(data, _)| *data)).collect();
        votes.into_iter().filter(|(data, votes)| *votes == most || *votes > 1 + most / 500 || for_sure.contains(data)).map(|(data, _)| data).collect()
    }

    /// Every header there are enough rows of, or why it cannot be read.
    fn headers(&self) -> Vec<Result<ArchiveHeader, String>> {
        self.by_size().into_iter().map(|(_, header)| header).collect()
    }

    /// The strands, without primers, of the headers that can be read.
    fn strands_known(&self) -> Vec<DnaStrand> {
        let pair = primers();
        let strands = |(data, header): (usize, Result<ArchiveHeader, String>)| header_strands_of(&header.ok()?, data).ok();
        self.by_size().into_iter().filter_map(strands).flatten().filter_map(|strand| pair.untag_strand(&strand)).collect()
    }

    /// Adds what the reads say that are of none of these headers. One that
    /// they give is there for sure, however few they are, and so are these:
    /// they can have been read from fewer reads than the others.
    fn join(&mut self, more: Rows) {
        for (data, header) in self.by_size().into_iter().chain(more.by_size()) {
            let Ok(header) = header else { continue };
            if !self.read.contains(&(data, header.clone())) {
                self.read.push((data, header));
            }
        }
        self.sure.extend(more.sure);
        self.near.extend(more.near);
        for (data, votes) in more.of_size {
            let of_size = self.of_size.entry(data).or_default();
            votes.into_iter().for_each(|(row, votes)| *of_size.entry(row).or_default() += votes);
        }
    }

    /// The headers with how many data rows they have, and then why others
    /// cannot be read.
    fn by_size(&self) -> Vec<(usize, Result<ArchiveHeader, String>)> {
        /// Headers of one size looked for.
        const OF_ONE_SIZE: usize = 16;
        let mut headers: Vec<(usize, Result<ArchiveHeader, String>)> = Vec::new();
        // The rows of each, and those that are of none.
        let mut found: Vec<(usize, Votes)> = Vec::new();
        let mut unread: Vec<(usize, Votes, String)> = Vec::new();
        for data in self.sizes() {
            let mut votes = self.of_size[&data].clone();
            let of_size: usize = votes.values().sum();
            let mut read = self.read.iter().filter(|(size, _)| *size == data).map(|(_, header)| header.clone()).peekable();
            let first = found.len();
            while found.len() < first + OF_ONE_SIZE {
                let header = read.next().map(Ok).unwrap_or_else(|| {
                    // What is left are the rows of another header of this
                    // size, short of those that are the same in both. Taking
                    // these from one read before can give that one again.
                    let before = &found[first..];
                    let is_new = |header: &ArchiveHeader| !headers.iter().any(|(_, read)| read.as_ref() == Ok(header));
                    let with_those_of = |(_, rows): &(usize, Votes)| assemble(data, &votes, Some(rows)).ok().filter(is_new);
                    let header = before.iter().rev().find_map(with_those_of).map_or_else(|| assemble(data, &votes, None), Ok);
                    header.or_else(|why| told_apart(data, &votes, before).into_iter().find(is_new).ok_or(why))
                });
                match header {
                    Err(why) => {
                        unread.push((data, votes, why));
                        break;
                    }
                    // Its rows would have been taken out, had it been written
                    // the way this version does.
                    Ok(header) if headers.contains(&(data, Ok(header.clone()))) => break,
                    Ok(header) => {
                        // A header that was read says what all its rows are.
                        let rows: Votes = rows_of(&header, data).into_iter().flat_map(|(_, rows)| rows).map(|row| (row, 1)).collect();
                        votes.retain(|row, _| !rows.contains_key(row));
                        headers.push((data, Ok(header)));
                        found.push((data, rows));
                    }
                }
                // Or reads decoded as what they are not, but for the size,
                // unless some are strands of it for sure.
                if read.peek().is_none() && votes.values().sum::<usize>() <= 1 + of_size / 50 {
                    votes.retain(|row, _| [&self.sure, &self.near].iter().any(|rows| rows.contains(&(data, row.clone()))));
                    if votes.is_empty() {
                        break;
                    }
                }
            }
        }
        unread.retain(|(data, votes, _)| found.is_empty() || !votes.keys().all(|row| self.is_misread(*data, row, &found)));
        headers.extend(unread.into_iter().map(|(data, _, why)| (data, Err(why))));
        headers
    }

    /// Whether a row can be what the search makes of a noisy read of a strand
    /// of the headers `found`: that row, but for a few bytes. It can follow
    /// errors there, most of all at the end, where no base after them says
    /// that it is wrong.
    fn is_misread(&self, data: usize, row: &Row, found: &[(usize, Votes)]) -> bool {
        const WRONG: usize = 3;
        let wrong = |size: usize, known: &[u8]| {
            let sizes = [size, data].map(|size| (size as u16).to_le_bytes());
            let pairs = sizes[0].iter().zip(&sizes[1]).chain(known.iter().zip(&row.1));
            pairs.filter(|(known, read)| known != read).count()
        };
        !self.sure.contains(&(data, row.clone())) && found.iter().any(|(size, rows)| rows_numbered(rows, row.0).any(|(known, _)| wrong(*size, known) <= WRONG))
    }

    /// How many strands the header has that most of the rows are of, but no
    /// more than a few times as many as there are rows: a read of something
    /// else can decode as a row of a header of any size.
    fn strands(&self) -> usize {
        let votes = |votes: &Votes| votes.values().sum::<usize>();
        let Some((&largest, most)) = self.of_size.iter().max_by_key(|(_, of_size)| votes(of_size)) else { return 0 };
        let strands = largest + (0..largest).step_by(STRIPE_ROWS).map(|first| parity_rows(STRIPE_ROWS.min(largest - first))).sum::<usize>();
        strands.min(16 * votes(most))
    }

    /// Whether there is a header, and each there is can be read.
    fn complete(&self) -> bool {
        let headers = self.headers();
        !headers.is_empty() && headers.iter().all(Result::is_ok)
    }
}

/// The contents that a row has in `votes`, and how many votes each.
fn rows_numbered(votes: &Votes, number: u16) -> impl Iterator<Item = (&Vec<u8>, &usize)> {
    votes.range((number, Vec::new())..).take_while(move |((n, _), _)| *n == number).map(|((_, row), votes)| (row, votes))
}

/// The header with `data` data rows that has most of `votes`; rows without
/// any are taken to be as in `otherwise`.
fn assemble(data: usize, votes: &Votes, otherwise: Option<&Votes>) -> Result<ArchiveHeader, String> {
    let most = |votes: &Votes, number: u16| rows_numbered(votes, number).max_by_key(|(_, &votes)| votes).map(|(row, _)| row.clone());
    let row = |number: usize| most(votes, number as u16).or_else(|| most(otherwise?, number as u16));
    let mut table = Vec::with_capacity(data * ROW_BYTES);
    for (s, first) in (0..data).step_by(STRIPE_ROWS).enumerate() {
        let rows = STRIPE_ROWS.min(data - first);
        let parity = parity_rows(rows);
        let received: Vec<Option<Vec<u8>>> = (first..first + rows).map(row).collect();
        let stored: Vec<Option<Vec<u8>>> = (0..parity).map(|j| row(PARITY_FROM + PARITY_PER_STRIPE * s + j)).collect();
        let arrived = received.iter().chain(&stored).flatten().count();
        let corrected = ReedSolomon::new(RsConfig::new(parity)).decode_block(&received, &stored).map_err(|_| {
            if mixed(votes) {
                return format!("the strands of two archive headers are mixed, and too few were read to tell them apart: both have {data} data rows");
            }
            format!("the archive header is incomplete: {arrived} of {} strands were read of a part that needs {rows} right", rows + parity)
        })?;
        table.extend(corrected.into_iter().flatten());
    }
    ArchiveHeader::from_table(&table).map_err(|e| e.to_string())
}

/// The headers with `data` data rows that `votes` are of, where no more were
/// for the rows of one than for those of another. The parity rows of a header
/// agree with its data rows alone. Rows that are the same in a header `before`
/// are missing in `votes`.
fn told_apart(data: usize, votes: &Votes, before: &[(usize, Votes)]) -> Vec<ArchiveHeader> {
    /// Contents of a row that are tried.
    const MOST: usize = 8;
    let contents = |number: usize| -> Vec<(&[u8], usize)> {
        let of_number = |votes| -> Vec<(&[u8], usize)> { rows_numbered(votes, number as u16).map(|(row, &votes)| (row.as_slice(), votes)).collect() };
        let mut contents = of_number(votes);
        for (row, _) in before.iter().flat_map(|(_, rows)| of_number(rows)) {
            if !contents.iter().any(|(known, _)| *known == row) {
                contents.push((row, 0));
            }
        }
        contents.sort_by_key(|&(_, votes)| std::cmp::Reverse(votes));
        contents.truncate(MOST);
        contents
    };
    let mut stripes = Vec::new();
    for (s, first) in (0..data).step_by(STRIPE_ROWS).enumerate() {
        let rows = STRIPE_ROWS.min(data - first);
        let numbers = (first..first + rows).chain((0..parity_rows(rows)).map(|j| PARITY_FROM + PARITY_PER_STRIPE * s + j));
        let contents: Vec<_> = numbers.map(contents).collect();
        let stripe = consistent(&contents, rows, ROW_BYTES);
        if stripe.is_empty() {
            return Vec::new();
        }
        stripes.push(stripe);
    }
    // Which stripes are of one header, their reads say.
    let headers = (0..stripes.iter().map(Vec::len).max().unwrap_or(0)).filter_map(|nth| {
        let table: Vec<u8> = stripes.iter().flat_map(|stripe| stripe[nth.min(stripe.len() - 1)].1.concat()).collect();
        ArchiveHeader::from_table(&table).ok()
    });
    headers.collect()
}

/// Whether half the rows or more have two contents, the second with at least
/// half the votes of the first. Reads that decode as what they are not make
/// a row or two like that.
fn mixed(votes: &Votes) -> bool {
    let mut rows: BTreeMap<u16, Vec<usize>> = BTreeMap::new();
    for ((number, _), &votes) in votes {
        rows.entry(*number).or_default().push(votes);
    }
    let two = |votes: &mut Vec<usize>| {
        votes.sort_unstable_by_key(|&votes| std::cmp::Reverse(votes));
        votes.len() > 1 && 2 * votes[1] >= votes[0]
    };
    let count = rows.len();
    2 * rows.values_mut().filter_map(|votes| two(votes).then_some(())).count() >= count
}

/// How the strand of every row a header can have starts, data and parity: the
/// 16 bits of its number come first, a base for each.
fn row_starts() -> Starts {
    let codec = codec();
    let data = 0..PARITY_FROM;
    let parity = (0..PARITY_FROM.div_ceil(STRIPE_ROWS)).flat_map(|s| (0..parity_rows(STRIPE_ROWS)).map(move |j| PARITY_FROM + PARITY_PER_STRIPE * s + j));
    let starts: Vec<Vec<Nucleotide>> = data.chain(parity).map(|number| codec.encode_bits(&std::array::from_fn::<u8, 16, _>(|i| (number >> (15 - i) & 1) as u8))).collect();
    Starts::new(starts.iter().map(Vec::as_slice), START)
}

/// The rows of version 3 headers that `reads` have, and how many strands
/// with the header's primers there are among them.
fn header_rows(reads: &[DnaStrand]) -> Looked {
    let codec = codec();
    let search = PrimerSearch::new([&primers()]).of_lengths(vec![vec![codec.strand_len()]]);
    let found: Vec<Located> = parallel_map(reads, |r| search.locate(r)).into_iter().flatten().collect();
    let with_primers = found.len();
    // Those that start with the number of a row first, since the primers can
    // lie around anything, then those with both primers, and of each a
    // selection of all of them first: a file can have the reads of one strand
    // after those of another.
    let numbered: Vec<bool> = if found.len() > ENOUGH_READS {
        let starts = row_starts();
        parallel_map(&found, |strand| starts.fit(&strand.strand))
    } else {
        vec![true; found.len()]
    };
    let both_primers: Vec<DnaStrand> = found.iter().filter(|strand| strand.certain).map(|strand| strand.strand.clone()).collect();
    let mut reads: Vec<DnaStrand> = Vec::with_capacity(found.len());
    for order in [(true, true), (true, false), (false, true), (false, false)] {
        let these: Vec<&Located> = found.iter().zip(&numbered).filter(|(strand, &numbered)| (numbered, strand.certain) == order).map(|(strand, _)| strand).collect();
        reads.extend(spread(these.len()).map(|i| these[i].strand.clone()));
    }
    drop(found);
    let mut rows = Rows::default();
    look_at(&reads, &codec, false, &mut rows);
    // Another archive's header can be there with far fewer copies, and what
    // was looked at was enough for the first. The reads that are like no
    // strand of the headers found so far are few, or of something else. Most
    // reads of a header start with a number, so where few do, the others are
    // of something else for sure.
    let with_number = numbered.iter().filter(|&&numbered| numbered).count();
    if 2 * with_number < reads.len() {
        reads.truncate(with_number);
    }
    for _ in 0..MORE_HEADERS {
        let known = rows.strands_known();
        if known.is_empty() {
            break;
        }
        let known_strands = Known::new(&known, codec.strand_len());
        let other = parallel_map(&reads, |read| known_strands.errors(read).is_none());
        reads = reads.into_iter().zip(other).filter_map(|(read, other)| other.then_some(read)).collect();
        let mut more = Rows::default();
        look_at(&reads, &codec, true, &mut more);
        look_closely(&reads[..reads.len().min(CLOSELY)], &codec, &mut more);
        rows.join(more);
        if rows.strands_known().len() == known.len() {
            break;
        }
    }
    let of_no_header = of_no_header(&both_primers, &rows.strands_known(), &codec);
    Looked { rows, with_primers, of_no_header }
}

/// What was found of headers in reads.
struct Looked {
    rows: Rows,
    /// Strands with the header's primers.
    with_primers: usize,
    /// Those of them that seem to be of a header not among those read.
    of_no_header: usize,
}

/// Reads with both primers of a header, and the number of a row where it has
/// that, that are like no strand of the headers `known`, nor like parts of
/// these ([`Known::has_parts`]). None if there are no
/// more than chance has among so many reads of something else, and than there
/// can be of these headers, for the errors in them.
fn of_no_header(reads: &[DnaStrand], known: &[DnaStrand], codec: &HedgesCodec) -> usize {
    /// One read in 600 of anything starts like a number.
    const BY_CHANCE: usize = 600;
    const LEAST: usize = 3;
    /// The more errors, the fewer reads have them. So no more reads of these
    /// headers have too many to be held for theirs than have as many as they
    /// can, or one less.
    const NEARLY: usize = 2;
    if known.is_empty() {
        return 0;
    }
    let strands = Known::new(known, codec.strand_len());
    let errors = parallel_map(reads, |read| strands.errors(read));
    let nearly_unlike = errors.iter().flatten().filter(|&&errors| errors + NEARLY > codec.strand_len() / Baits::ALIKE).count();
    let unlike: Vec<&DnaStrand> = reads.iter().zip(errors).filter_map(|(read, errors)| errors.is_none().then_some(read)).collect();
    if unlike.len() < LEAST {
        return 0;
    }
    let starts = row_starts();
    let numbered: Vec<&DnaStrand> = unlike.iter().copied().filter(|read| starts.fit(read)).collect();
    let numbered = parallel_map(&numbered, |read| !strands.has_parts(read)).into_iter().filter(|&other| other).count();
    if numbered < LEAST.max(4 * unlike.len() / BY_CHANCE) + nearly_unlike { 0 } else { numbered }
}

/// How many errors a read or a consensus has as the strand of a row, if it is
/// as few as noisy reads have.
fn errors_in(codec: &HedgesCodec, (number, payload): &(u32, Vec<u8>), read: &DnaStrand) -> Option<usize> {
    /// One base in so many may differ: nanopore reads differ in 9 of 152, and
    /// what the search makes of other bases in twice as many or more.
    const NEAR: usize = 8;
    bounded_edit_distance(codec.strand_for(*number, payload).bases(), read.bases(), codec.strand_len() / NEAR)
}

/// Adds the rows of reads that the search for one read among many gives up
/// on, if their strand is as near to the read as noisy reads are to theirs.
fn look_closely(reads: &[DnaStrand], codec: &HedgesCodec, rows: &mut Rows) {
    let decode = |read: &DnaStrand| {
        let row = one_of_few(|| codec.decode_read(read))?;
        let errors = errors_in(codec, &row, read)?;
        Some((row, errors))
    };
    parallel_map(reads, decode).into_iter().flatten().for_each(|(row, errors)| rows.add(row, 1, Some(errors)));
}

/// Adds the rows that reads of header strands have, given in the order to
/// look at them, until there is a header or enough was looked at. If they are
/// the `others`, unlike all strands of the headers known, what their consensus
/// is near to is a strand of one more.
fn look_at(reads: &[DnaStrand], codec: &HedgesCodec, others: bool, rows: &mut Rows) {
    let most = |rows: &Rows| reads.len().min(MAX_HEADER_READS.max(READS_PER_STRAND * rows.strands()));
    // Putting a large header together takes a while, so that is tried each
    // time there is an eighth more to do it with.
    let mut tried_at = 0;
    let mut complete = |rows: &Rows, looked_at: usize| {
        if looked_at < tried_at + tried_at / 8 {
            return false;
        }
        tried_at = looked_at;
        rows.complete()
    };
    let per_read = HedgesCodec::new(HedgesConfig { payload_bytes: 2 + ROW_BYTES, salt: SALT, max_expansions: READ_EXPANSIONS, ..HedgesConfig::default() });
    for (i, group) in reads.chunks(AT_ONCE).enumerate() {
        let looked_at = i * AT_ONCE;
        if looked_at >= ENOUGH_READS && (complete(rows, looked_at) || looked_at >= most(rows)) {
            break;
        }
        let decode = |read: &DnaStrand| {
            let row = per_read.decode_read(read)?;
            let errors = (codec.strand_for(row.0, &row.1) == *read).then_some(0);
            Some((row, errors))
        };
        let decoded: Vec<_> = parallel_map(group, decode).into_iter().flatten().collect();
        // Reads too noisy to follow one at a time are left to the consensus.
        let too_noisy = decoded.len() * 4 < group.len();
        decoded.into_iter().for_each(|(row, errors)| rows.add(row, 1, errors));
        if too_noisy {
            break;
        }
    }
    let mut compared = 0;
    loop {
        let size = most(rows).min(SORTED_FIRST.max(MORE * compared));
        if size == compared || rows.complete() {
            break;
        }
        compared = size;
        let reads = &reads[..size];
        let mut clusters = cluster_reads(reads, &ClusterConfig::fitted(reads));
        clusters.retain(|cluster| cluster.len() > 1);
        let (mut any, mut tried_at) = (false, 0);
        for (i, group) in clusters.chunks(AT_ONCE / 4).enumerate() {
            let decoded: Vec<_> = parallel_map(group, |cluster| {
                let group: Vec<DnaStrand> = cluster.iter().take(64).map(|&i| reads[i].clone()).collect();
                let consensus = build_consensus_with_length(&group, codec.strand_len())?;
                let row = one_of_few(|| codec.decode_consensus(&consensus.sequence, &consensus.confidence))?;
                let errors = if others { errors_in(codec, &row, &consensus.sequence) } else { None };
                Some((row, cluster.len(), errors))
            });
            // The largest come first, so if none of these is a header's,
            // none is.
            let found = decoded.iter().flatten().count() > 0;
            any |= found;
            decoded.into_iter().flatten().for_each(|(row, reads, errors)| rows.add(row, reads, errors));
            if !found {
                break;
            }
            if 8 * i >= 9 * tried_at {
                tried_at = i;
                if rows.complete() {
                    break;
                }
            }
        }
        if !any {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::bootstrap::FileEntry;
    use nucle_codec::stable_rng::StableRng;
    use nucle_index::primer::PrimerLibrary;

    fn header(files: usize) -> ArchiveHeader {
        let file = |i: usize| FileEntry {
            name: format!("vault/file-{i}.bin"),
            codec: 4,
            size: 250 + i as u32,
            version: 1,
            data_strands: 16,
            parity_strands: 4,
            hash_prefix: [i as u8, 1, 2, 3],
            primer: Some(3 * i as u32),
            rs_parity: Some(4),
        };
        ArchiveHeader { codec: 4, strand_len: 192, rs_parity: 4, files: (0..files).map(file).collect() }
    }

    #[test]
    fn strands_round_trip_and_a_small_header_stays_small() {
        for (files, strands) in [(0, 1 + 3), (1, 3 + 3), (2, 5 + 3), (5, 11 + 3), (300, 676 + 169)] {
            let header = header(files);
            let written = header_strands(&header).unwrap();
            assert_eq!(written.len(), strands, "{files} files");
            assert!(written.iter().all(|s| s.len() == 192));
            assert_eq!(read_header(&written).unwrap(), header);
        }
    }

    /// Three of a small header's six strands can go, whichever they are.
    #[test]
    fn any_strands_the_parity_covers_can_be_lost() {
        let header = header(1);
        let strands = header_strands(&header).unwrap();
        for lost in 0..1u32 << strands.len() {
            let left: Vec<DnaStrand> = strands.iter().enumerate().filter(|(i, _)| lost >> i & 1 == 0).map(|(_, s)| s.clone()).collect();
            if left.is_empty() {
                continue;
            }
            assert_eq!(read_header(&left).is_ok(), lost.count_ones() <= 3, "{lost:b}");
        }
        let error = read_header(&strands[4..]).unwrap_err();
        assert!(error.contains("2 of 6 strands") && error.contains("needs 3"), "{error}");
    }

    #[test]
    fn found_in_reads_of_either_direction_with_adapters_and_errors() {
        let header = header(2);
        let mut rng = StableRng::seed_from_u64(5);
        let library = PrimerLibrary::generate(4, 20, 42);
        let bases = |rng: &mut StableRng, len: usize| (0..len).map(|_| nucle_codec::base::Nucleotide::ALL[rng.gen_range(0..4)]).collect::<Vec<_>>();
        let mut reads = Vec::new();
        for (i, strand) in header_strands(&header).unwrap().iter().enumerate() {
            for copy in 0..3 {
                let mut read = bases(&mut rng, 11 * copy + i);
                read.extend(strand.bases());
                read.extend(bases(&mut rng, 40));
                read.remove(60 + 30 * copy);
                let read = DnaStrand::new(read);
                reads.push(if (i + copy) % 2 == 0 { read } else { read.reverse_complement() });
                reads.push(library.primers[copy].tag_strand(&DnaStrand::new(bases(&mut rng, 152))));
            }
        }
        assert_eq!(read_header(&reads).unwrap(), header);
    }

    #[test]
    fn headers_of_one_tube_are_told_apart_by_their_size() {
        let of = |name: &str, files: usize| {
            let mut header = header(files);
            header.files.iter_mut().for_each(|f| f.name = format!("{name}/{}", f.name));
            header
        };
        let (monday, tuesday, wednesday) = (of("mon", 1), of("tue", 1), of("wed", 40));
        let mut tube = header_strands(&monday).unwrap();
        let taken = row_counts(&tube);
        assert_eq!(taken, [3]);
        // Of one size, one is read, and what is left is the other.
        let mixed = [&tube[..], &header_strands(&tuesday).unwrap()].concat();
        let read = read_headers(&mixed);
        assert_eq!(read.len(), 2);
        assert!(read.contains(&Ok(monday.clone())) && read.contains(&Ok(tuesday.clone())), "{read:?}");

        let longer = header_strands_of(&tuesday, 4).unwrap();
        assert_eq!(read_header(&longer).unwrap(), tuesday);
        tube.extend(longer);
        tube.extend(header_strands(&wednesday).unwrap());
        // One in a version before 3 as well.
        let mut old = of("old", 2);
        old.files.iter_mut().for_each(|f| (f.primer, f.rs_parity) = (None, None));
        tube.extend(old.to_strands().unwrap());
        let read = read_headers(&tube);
        assert_eq!(read, [&monday, &tuesday, &wednesday, &old].map(|h| Ok(h.clone())));
        assert_eq!(read_header(&tube).unwrap().files.len(), 44);

        // One that lost too much does not hide the others.
        let read = read_headers(&tube[4..]);
        assert_eq!(read.iter().filter(|h| h.is_ok()).count(), 3);
        let (whole, problems) = merged(read);
        assert_eq!(whole.unwrap().files.len(), 43);
        assert!(problems[0].contains("2 of 6 strands"), "{problems:?}");
    }

    /// Headers of one size, each strand read as often: by the most reads, a
    /// row of one passes for damage of the other. The parity rows of each
    /// agree with its own data rows alone.
    #[test]
    fn headers_of_one_size_read_as_often_are_told_apart_by_their_parity() {
        let of = |name: &str| {
            let mut header = header(3);
            header.files.iter_mut().for_each(|f| f.name = format!("{name}/{}", f.name));
            header
        };
        let headers = ["ours", "others", "a third"].map(of);
        let strands = headers.each_ref().map(|header| header_strands_of(header, 10).unwrap());
        for of_them in [2, 3] {
            for lost in 0..strands[0].len() {
                // Of each, another strand was not read.
                let read: Vec<DnaStrand> = (0..of_them).flat_map(|i| strands[i].iter().enumerate().filter(move |(at, _)| *at != (lost + 5 * i) % 13)).map(|(_, strand)| strand.clone()).collect();
                let step = if read.len().is_multiple_of(5) { 7 } else { 5 };
                let shuffled: Vec<DnaStrand> = (0..read.len()).map(|i| read[i * step % read.len()].clone()).collect();
                let found = read_headers(&shuffled);
                assert!(found.len() == of_them && headers[..of_them].iter().all(|header| found.contains(&Ok(header.clone()))), "{of_them}, {lost}: {found:?}");
            }
        }
    }

    /// With too few strands of either, the error says that there are two.
    #[test]
    fn two_headers_of_one_size_that_cannot_be_told_apart_are_said_to_be_mixed() {
        let of = |name: &str| {
            let mut header = header(3);
            header.files.iter_mut().for_each(|f| f.name = format!("{name}/{}", f.name));
            header
        };
        let [ours, theirs] = [of("ours"), of("others")].map(|header| header_strands_of(&header, 10).unwrap());
        let error = read_header(&[&ours[4..], &theirs[4..]].concat()).unwrap_err();
        assert!(error.contains("two archive headers are mixed") && error.contains("both have 10 data rows"), "{error}");
        // One of them, short of strands, is not.
        let error = read_header(&ours[4..]).unwrap_err();
        assert!(error.contains("9 of 13 strands"), "{error}");
    }

    /// A header of an earlier release among reads of something else. Every
    /// read used to be compared with the others, which took minutes from
    /// some 20,000 on.
    #[test]
    fn an_older_header_is_looked_for_in_the_reads_that_can_have_one() {
        let mut rng = StableRng::seed_from_u64(33);
        let mut others = |count: usize| -> Vec<DnaStrand> {
            (0..count).map(|_| DnaStrand::new((0..165).map(|_| nucle_codec::base::Nucleotide::ALL[rng.gen_range(0..4)]).collect())).collect()
        };
        let mut old = header(3);
        old.files.iter_mut().for_each(|f| (f.primer, f.rs_parity) = (None, None));
        let mut reads = others(3_000);
        // None without an error, so that it takes the consensus.
        for (i, strand) in old.to_strands().unwrap().iter().enumerate() {
            for copy in 0..6 {
                let mut bases = strand.bases().to_vec();
                bases.remove(20 + 6 * copy);
                reads.insert(97 * (6 * i + copy) % reads.len(), DnaStrand::new(bases));
            }
        }
        let found = OldStrands::among(&reads);
        assert!((24..100).contains(&found.found.len()), "{} of {} reads", found.found.len(), reads.len());
        assert_eq!(read_header(&reads).unwrap(), old);
        // Of any number that can, only so many are compared.
        let start = ArchiveHeader::strand_starts()[1].0.clone();
        let alike: Vec<DnaStrand> = others(2_000).iter().map(|read| DnaStrand::new([start.bases(), read.bases()].concat())).collect();
        assert_eq!(OldStrands::among(&alike).likeliest(1, 1_000).len(), 1_000);

        let error = read_header(&others(500)).unwrap_err();
        assert!(error.starts_with("of 500 reads, 0 have the primers of an archive header") && error.contains("compared"), "{error}");
        assert_eq!(evenly(10, 4).collect::<Vec<_>>(), [0, 2, 5, 7]);
        assert_eq!(evenly(3, 9).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(evenly(0, 9).count(), 0);
    }

    /// An older header has no parity, so one strand short is one too few. A
    /// sample that has some of them is followed by a larger one.
    #[test]
    fn an_older_header_is_read_though_the_first_sample_lacks_a_strand() {
        let mut old = header(3);
        old.files.iter_mut().for_each(|f| (f.primer, f.rs_parity) = (None, None));
        let strands = old.to_strands().unwrap();
        let read = |strand: &DnaStrand, i: usize| {
            let mut bases = strand.bases().to_vec();
            bases.remove(20 + i % 30);
            DnaStrand::new(bases)
        };
        let (last, others) = strands[1..].split_last().unwrap();
        let of_last = |read: &DnaStrand| read.bases().ends_with(&last.bases()[61..]);
        // Of the reads in the first sample, every other one, none is of the
        // last strand.
        let ones = (0..2 * OLD_STRANDS_FIRST).map(|i| read(if i % 16 == 1 { last } else { &others[i / 2 % others.len()] }, i));
        let reads: Vec<DnaStrand> = (0..8).map(|i| read(&strands[0], i)).chain(ones).collect();
        let first = OldStrands::among(&reads).likeliest(1, OLD_STRANDS_FIRST);
        assert!(first.len() == OLD_STRANDS_FIRST && !first.iter().any(of_last));
        assert_eq!(read_header(&reads).unwrap(), old);

        // Without it, the error is about the header there is.
        let short: Vec<DnaStrand> = reads.into_iter().filter(|read| !of_last(read)).collect();
        let error = read_header(&short).unwrap_err();
        assert!(error.contains("found 4 of 5 strands"), "{error}");
    }

    /// The strands of files that are named alike and are as large differ in a
    /// few bases. Their reads were sorted together, and the vote gave one of
    /// them: of the 41 strands for 25 files, 8 were missing.
    /// Every strand is read here: a header without parity cannot replace one.
    #[test]
    fn an_older_header_is_read_though_its_strands_are_alike() {
        use nucle_codec::base::StrandCollection;
        use nucle_synth::noise::{NoiseEngine, SimulationConfig};
        use nucle_synth::profiles::HardwareProfile;
        for (files, copies, seed) in [(25, 12, 1), (90, 12, 2), (90, 8, 3)] {
            let mut old = header(files);
            old.files.iter_mut().for_each(|f| (f.primer, f.rs_parity) = (None, None));
            let strands = StrandCollection::from_strands(old.to_strands().unwrap(), 0);
            let reads = NoiseEngine::new(SimulationConfig::independent_copies(HardwareProfile::OxfordNanopore, copies, seed)).simulate(&strands).pool.strands;
            let reads: Vec<DnaStrand> = reads.into_iter().map(|read| read.sequence).collect();
            assert!(read_headers(&reads) == [Ok(old)], "{files} files at {copies}: {:?}", read_header(&reads).err());
        }
    }

    /// One read in 6 of a noisy channel cannot be told to be a header's by its
    /// first bases. Without them too few are left of a strand here and there.
    #[test]
    fn an_older_header_is_read_from_reads_with_errors_in_their_first_bases() {
        let mut old = header(3);
        old.files.iter_mut().for_each(|f| (f.primer, f.rs_parity) = (None, None));
        let mut reads = Vec::new();
        for (n, strand) in old.to_strands().unwrap().iter().enumerate() {
            // Four that lost base 40 have the first bases, and seven others
            // of the last strand do not.
            for i in 0..if n == 5 { 11 } else { 5 } {
                let mut bases = strand.bases().to_vec();
                if n == 5 && i > 3 {
                    bases.remove(50 + 9 * i);
                    bases.remove(i);
                    bases.remove(i - 4);
                } else {
                    bases.remove(if n == 5 { 40 } else { 45 + 3 * i });
                }
                reads.push(DnaStrand::new(bases));
            }
        }
        assert_eq!(OldStrands::among(&reads).likeliest(1, 99).len(), 5 * 4 + 4);
        assert_eq!(read_header(&reads).unwrap(), old);
    }

    /// A read keeps its last bases, however many it lost or gained before.
    #[test]
    fn a_strand_is_cut_out_of_a_read_up_to_where_the_read_ends_if_that_is_near() {
        let read: Vec<Nucleotide> = (0..200).map(|i| Nucleotide::ALL[i * i % 4]).collect();
        let len = |read: &[Nucleotide], at: usize| cut_out(read, at, 162).map(|strand| strand.len());
        assert_eq!(len(&read[..170], 0), Some(170));
        assert_eq!(len(&read[..150], 0), Some(150));
        assert_eq!(len(&read[..149], 0), None);
        assert_eq!(len(&read, 0), Some(162));
        assert_eq!(len(&read, 30), Some(170));
        assert_eq!(len(&read, 300), None);
    }

    /// Two archives can be in one tube, one of them with far fewer copies. Its
    /// header was left out without a word: reading stopped when the first was
    /// complete, and one vote in 500 was taken for a mistake.
    #[test]
    fn a_header_read_once_is_found_beside_one_read_hundreds_of_times() {
        let named = |files: usize, name: &str| {
            let mut header = header(files);
            header.files.iter_mut().for_each(|f| f.name = format!("{name}/{}", f.name));
            header
        };
        // Of another size, and of the same.
        for (many, once) in [(named(3, "many"), named(1, "once")), (named(1, "many"), named(3, "once")), (named(2, "many"), named(2, "once"))] {
            let (copied, single) = (header_strands(&many).unwrap(), header_strands(&once).unwrap());
            let copies = || (0..400).flat_map(|_| copied.clone());
            let of = |single: &[DnaStrand]| read_headers(&copies().chain(single.iter().cloned()).collect::<Vec<_>>());
            let found = of(&single);
            assert!(found.len() == 2 && found.contains(&Ok(many.clone())) && found.contains(&Ok(once.clone())), "{found:?}");
            // Too few of its strands to read it are still said to be there.
            let (whole, problems) = merged(of(&single[..1]));
            assert_eq!(whole.unwrap(), many);
            assert!(problems.len() == 1 && problems[0].contains("incomplete: 1 of "), "{problems:?}");
        }
    }

    /// Noisy headers of one size are told apart by how often each was read.
    #[test]
    fn a_noisy_header_is_read_beside_a_rarer_one_of_its_size() {
        use nucle_codec::base::StrandCollection;
        use nucle_synth::noise::{NoiseEngine, SimulationConfig};
        use nucle_synth::profiles::HardwareProfile;
        let reads = |header: &ArchiveHeader, copies: u32, seed: u64| -> Vec<DnaStrand> {
            let strands = StrandCollection::from_strands(header_strands(header).unwrap(), 0);
            let noisy = NoiseEngine::new(SimulationConfig::realistic(HardwareProfile::OxfordNanopore, copies, seed)).simulate(&strands).pool.strands;
            noisy.into_iter().filter(|read| read.is_intact).map(|read| read.sequence).collect()
        };
        for (files, seed) in [(1, 1), (1, 2), (2, 3), (2, 4), (3, 5), (3, 6)] {
            let often = header(files);
            let mut rare = often.clone();
            rare.files.iter_mut().for_each(|f| f.name = f.name.replace("vault", "other"));
            let headers = read_headers(&[reads(&often, 60, seed), reads(&rare, 4, seed + 50)].concat());
            assert!(headers.contains(&Ok(often)) && headers.len() == 2, "{files} files, {seed}: {headers:?}");
        }
    }

    /// Strands of headers can be alike: those of a row where two archives list
    /// nearly the same. The reads of the second of them were held against the
    /// first, and so were taken for those of a header that was not read. A
    /// large header has more strands than were looked at.
    #[test]
    fn reads_of_every_strand_of_the_headers_known_are_theirs() {
        use nucle_codec::base::StrandCollection;
        use nucle_synth::noise::{NoiseEngine, SimulationConfig};
        use nucle_synth::profiles::HardwareProfile;
        let (codec, pair) = (codec(), primers());
        let strands = |header: &ArchiveHeader| -> Vec<DnaStrand> { header_strands(header).unwrap().iter().map(|strand| pair.untag_strand(strand).unwrap()).collect() };
        let archives: Vec<ArchiveHeader> = (0..8u8)
            .map(|archive| {
                let mut header = header(1 + usize::from(archive % 2));
                header.files.iter_mut().for_each(|f| f.hash_prefix[3] += archive);
                header
            })
            .collect();
        let known: Vec<DnaStrand> = archives.iter().flat_map(strands).collect();
        let ordered = StrandCollection::from_strands(known.iter().map(|strand| pair.tag_strand(strand)).collect(), 0);
        let simulated = NoiseEngine::new(SimulationConfig::realistic(HardwareProfile::OxfordNanopore, 20, 3)).simulate(&ordered);
        let search = PrimerSearch::new([&pair]).of_lengths(vec![vec![codec.strand_len()]]);
        let found = simulated.pool.strands.iter().flat_map(|read| search.locate(&read.sequence));
        let reads: Vec<DnaStrand> = found.filter(|strand| strand.certain).map(|strand| strand.strand).collect();
        assert!(reads.len() > 10 * known.len(), "{}", reads.len());
        assert_eq!(of_no_header(&reads, &known, &codec), 0);
        let large = strands(&header(3_000));
        assert!(large.len() > MOST_BAITS, "{}", large.len());
        assert_eq!(of_no_header(&large[MOST_BAITS..], &large, &codec), 0);
    }

    /// One molecule in 200 lacks a stretch of its strand, of up to half of it,
    /// and has its primers. An archive that is read often has some, which were
    /// taken for reads of another. A read can also begin as one strand and go
    /// on as another.
    #[test]
    fn reads_that_lack_a_stretch_of_a_strand_are_not_taken_for_another_header() {
        let (codec, pair) = (codec(), primers());
        let strands = |header: &ArchiveHeader| -> Vec<DnaStrand> { header_strands(header).unwrap().iter().map(|strand| pair.untag_strand(strand).unwrap()).collect() };
        let known = strands(&header(3));
        let mut other = header(3);
        other.files.iter_mut().for_each(|f| f.name = f.name.replace("vault", "other archive"));
        let mut rng = StableRng::seed_from_u64(61);
        let mut lacking = |strand: &DnaStrand, errors: usize| {
            let (lost, bases) = (rng.gen_range(10..77), strand.bases());
            let from = rng.gen_range(18..bases.len() - lost);
            let mut read = [&bases[..from], &bases[from + lost..]].concat();
            (0..errors).for_each(|_| read[18 + rng.gen_range(0..40)] = Nucleotide::ALL[rng.gen_range(0..4)]);
            DnaStrand::new(read)
        };
        let short: Vec<DnaStrand> = known.iter().cycle().take(60).map(|strand| lacking(strand, 3)).collect();
        assert_eq!(of_no_header(&short, &known, &codec), 0);
        let spliced: Vec<DnaStrand> = (0..known.len() - 1).map(|i| DnaStrand::new([&known[i].bases()[..70], &known[i + 1].bases()[70..]].concat())).collect();
        assert_eq!(of_no_header(&spliced, &known, &codec), 0);

        // Those of another archive are, whole or not.
        let others = strands(&other);
        assert!(of_no_header(&others, &known, &codec) >= others.len() / 2);
        let short: Vec<DnaStrand> = others.iter().cycle().take(60).map(|strand| lacking(strand, 0)).collect();
        let noticed = of_no_header(&short, &known, &codec);
        assert!(noticed >= 20, "{noticed}");
    }

    /// At one error in 10 bases, some reads are further from their strand than
    /// a read can be that is held to be of it, and the more of them the more
    /// often a header was read. They were taken for reads of another.
    #[test]
    fn reads_far_from_their_strand_are_not_taken_for_another_header() {
        let (codec, pair) = (codec(), primers());
        let known: Vec<DnaStrand> = [header(1), header(3)].iter().flat_map(|header| header_strands(header).unwrap()).map(|strand| pair.untag_strand(&strand).unwrap()).collect();
        let mut rng = StableRng::seed_from_u64(9);
        let mut noisy = |strand: &DnaStrand| {
            let mut read = Vec::new();
            for &base in strand.bases() {
                match rng.gen_range(0..30) {
                    0 => {}
                    1 => read.push(Nucleotide::ALL[(base.to_bits() as usize + rng.gen_range(1..4)) % 4]),
                    2 => read.extend([base, Nucleotide::ALL[rng.gen_range(0..4)]]),
                    _ => read.push(base),
                }
            }
            DnaStrand::new(read)
        };
        let reads: Vec<DnaStrand> = known.iter().flat_map(|strand| std::iter::repeat_n(strand, 300)).map(&mut noisy).collect();
        assert_eq!(of_no_header(&reads, &known, &codec), 0);
    }

    /// What reads decode as: the number of a row, and the payload.
    fn decoded(header: &ArchiveHeader) -> Vec<(u32, Vec<u8>)> {
        let (data, rows) = rows_of(header, 0).unwrap();
        rows.into_iter().map(|(number, row)| (u32::from(number), [&(data as u16).to_le_bytes()[..], &row].concat())).collect()
    }

    /// Two headers of one size: reading stopped as soon as there was the
    /// first, by one read of each row it takes, and then the rows of the
    /// second had more votes. Neither came back.
    #[test]
    fn a_header_that_was_read_is_not_outvoted_by_the_next() {
        let (first, mut second) = (header(1), header(1));
        second.files[0].name = "vault/other-0.bin".into();
        let (of_first, of_second) = (decoded(&first), decoded(&second));
        assert_eq!(of_first[0].1[..2], of_second[0].1[..2]);
        let data = rows_of(&first, 0).unwrap().0;
        let (mut rows, mut more) = (Rows::default(), Rows::default());
        of_first[..data].iter().for_each(|row| rows.add(row.clone(), 1, None));
        assert_eq!(rows.headers(), [Ok(first.clone())]);
        of_second[LEAST_PARITY..].iter().for_each(|row| more.add(row.clone(), 4, None));
        rows.join(more);
        assert_eq!(rows.headers(), [Ok(first), Ok(second)]);
    }

    /// A noisy read can decode as its strand but for the last bytes, and be
    /// as near to that as noisy reads are to theirs. A third archive was said
    /// to be there, of which one strand was read.
    #[test]
    fn a_row_read_wrong_in_its_last_bytes_is_not_of_another_header() {
        let header = header(2);
        let mut rows = Rows::default();
        decoded(&header).into_iter().for_each(|row| rows.add(row, 5, None));
        let (number, mut payload) = decoded(&header).remove(1);
        let end = payload.len() - 2;
        payload[end..].iter_mut().for_each(|byte| *byte ^= 0x5A);
        let mut more = Rows::default();
        more.add((number, payload.clone()), 1, Some(12));
        rows.join(more);
        assert_eq!(rows.headers(), [Ok(header.clone())]);

        // A read that is the strand of it is.
        let mut more = Rows::default();
        more.add((number, payload), 1, Some(0));
        rows.join(more);
        let headers = rows.headers();
        assert!(headers.len() == 2 && headers[0] == Ok(header), "{headers:?}");
        assert!(headers[1].as_ref().unwrap_err().contains("incomplete: 1 of "), "{headers:?}");
    }

    /// What noise makes of one header is not taken for another.
    #[test]
    fn many_noisy_reads_of_one_header_give_one() {
        use nucle_codec::base::StrandCollection;
        use nucle_synth::noise::{NoiseEngine, SimulationConfig};
        use nucle_synth::profiles::HardwareProfile;
        let header = header(1);
        let strands = StrandCollection::from_strands(header_strands(&header).unwrap(), 0);
        for (profile, copies) in [(HardwareProfile::Illumina, 400), (HardwareProfile::ArrayLowFidelity, 400), (HardwareProfile::OxfordNanopore, 60)] {
            let reads = NoiseEngine::new(SimulationConfig::realistic(profile, copies, 5)).simulate(&strands).pool.strands;
            let reads: Vec<DnaStrand> = reads.into_iter().filter(|read| read.is_intact).map(|read| read.sequence).collect();
            assert_eq!(read_headers(&reads), [Ok(header.clone())], "{profile:?}");
        }
    }

    /// Primers can lie around anything. The strands of a header are looked at
    /// first, even if each was read once.
    #[test]
    fn a_header_is_found_among_other_reads_with_its_primers() {
        let mut rng = StableRng::seed_from_u64(45);
        let header = header(1);
        let strands = header_strands(&header).unwrap();
        let mut reads: Vec<DnaStrand> = (0..3_000)
            .map(|_| primers().tag_strand(&DnaStrand::new((0..codec().strand_len()).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect())))
            .collect();
        for (i, strand) in strands.iter().enumerate() {
            reads.insert(1 + 400 * i, strand.clone());
        }
        assert_eq!(read_header(&reads).unwrap(), header);
        // The number of each row, and no other, is one they start with.
        let starts = row_starts();
        assert!(strands.iter().all(|strand| starts.fit(&primers().untag_strand(strand).unwrap())));
        assert!(reads.iter().filter(|read| starts.fit(&primers().untag_strand(read).unwrap())).count() < strands.len() + 30);
    }

    /// Of many reads only some are looked at, and how many depends on how
    /// many strands the header has.
    #[test]
    fn the_first_reads_looked_at_are_of_every_strand() {
        assert_eq!(spread(5).collect::<Vec<_>>(), [0, 1, 2, 3, 4]);
        assert_eq!(spread(0).count(), 0);
        // 30 reads of each of 1,300 strands, one strand after the other.
        let mut order: Vec<usize> = spread(39_000).collect();
        let first: std::collections::BTreeSet<usize> = order[..MAX_HEADER_READS].iter().map(|read| read / 30).collect();
        assert_eq!(first.len(), 1_300);
        order.sort_unstable();
        assert_eq!(order, (0..39_000).collect::<Vec<_>>());

        // A read of something else says there are 30,000 rows.
        let mut rows = Rows::default();
        let row = |data: u16, number: u16| (u32::from(number), [data.to_le_bytes().to_vec(), vec![0; ROW_BYTES]].concat());
        rows.add(row(30_000, 7), 1, None);
        assert_eq!(rows.strands(), 16);
        (0..250).for_each(|number| rows.add(row(250, number), 1, None));
        assert_eq!(rows.strands(), 250 + 2 * parity_rows(100) + parity_rows(50));
    }

    #[test]
    fn older_formats_still_read_in_either_direction() {
        let mut old = header(3);
        for f in &mut old.files {
            (f.primer, f.rs_parity) = (None, None);
        }
        for version in [1, 70_000] {
            old.files[1].version = version;
            let strands = old.to_strands().unwrap();
            assert_eq!(read_header(&strands).unwrap(), old);
            let turned: Vec<DnaStrand> = strands.iter().map(DnaStrand::reverse_complement).collect();
            assert_eq!(read_header(&turned).unwrap(), old);
        }
        assert!(read_header(&[]).is_err());
    }

    #[test]
    fn no_file_can_be_given_the_headers_primers() {
        let search = PrimerSearch::new([&primers()]);
        let library = PrimerLibrary::generate(2_048, 20, 42);
        let strand = DnaStrand::from_str(&"ACGTTGCA".repeat(19)).unwrap();
        assert!(library.primers.iter().all(|pair| search.locate(&pair.tag_strand(&strand)).is_empty()));
    }
}
