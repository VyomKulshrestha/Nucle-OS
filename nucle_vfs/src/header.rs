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

use nucle_codec::base::DnaStrand;
use nucle_codec::bootstrap::{ArchiveHeader, BootstrapError};
use nucle_codec::hedges::{HedgesCodec, HedgesConfig};
use nucle_ecc::cluster::{cluster_reads, ClusterConfig};
use nucle_ecc::consensus::{build_consensus, build_consensus_with_length};
use nucle_ecc::parallel::parallel_map;
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig};
use nucle_index::locate::{Located, Motif, PrimerSearch};
use nucle_index::primer::PrimerPair;
use std::collections::BTreeMap;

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
/// Reads of headers looked at. Their strands are few, and each needs a
/// handful of reads.
const MAX_HEADER_READS: usize = 20_000;
/// Reads of them sorted by likeness first, which takes the time of comparing
/// many of them with many others. The rest follow only if these gave
/// something.
const SORTED_FIRST: usize = 2_048;
/// Strands of an older header sorted by likeness at most: 8 of each of the
/// 256 that the largest has.
const MAX_OLD_STRANDS: usize = 2_048;
/// Reads, or clusters of them, decoded at a time.
const AT_ONCE: usize = 64;
/// Reads decoded one by one even if a header is complete sooner, in case
/// there is another with fewer reads.
const ENOUGH_READS: usize = 1_024;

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
        pair.tag_strand(&codec.strand_for(number, &payload))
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
/// looked at closely, and no more than [`MAX_HEADER_READS`] and
/// [`MAX_OLD_STRANDS`] of them.
pub fn read_headers(reads: &[DnaStrand]) -> Vec<Result<ArchiveHeader, String>> {
    let (rows, with_primers) = header_rows(reads);
    let mut headers = rows.headers();
    let old = OldStrands::among(reads);
    let older = ArchiveHeader::every_from_strands(&old.whole());
    let none_yet = !headers.iter().any(Result::is_ok) && !older.iter().any(Result::is_ok);
    headers.extend(older.into_iter().map(|header| header.map_err(|e| e.to_string())));
    if none_yet {
        if let Ok(header) = ArchiveHeader::from_strands(&old.consensus()) {
            return vec![Ok(header)];
        }
    }
    if headers.is_empty() {
        let compared = old.likeliest(0).len() + old.likeliest(1).len();
        headers.push(Err(format!(
            "of {} reads, {with_primers} have the primers of an archive header and {} the first bases of a strand of an older one ({compared} compared), and they give none",
            reads.len(),
            old.0.len(),
        )));
    }
    headers
}

/// What reads hold from the first bases of an older header's strands on.
/// Those strands have no primers, but the first 12 bases of each are one of
/// two sequences. One read in some hundreds has either by chance, with up to
/// one error, and 4 in 5 of a header's own do through nanopore reads.
struct OldStrands(Vec<OldStrand>);

struct OldStrand {
    /// Of sector zero, or one.
    sector: usize,
    /// Edits in its first bases.
    errors: usize,
    /// As many bases as the strand was written with, if the read has them.
    bases: DnaStrand,
    /// Whether it has.
    whole: bool,
}

impl OldStrands {
    fn among(reads: &[DnaStrand]) -> Self {
        let starts = ArchiveHeader::strand_starts().map(|(start, len)| (Motif::new(&start, 1), len));
        let in_read = |read: &DnaStrand| -> Vec<OldStrand> {
            let mut found = Vec::new();
            for bases in [read.bases(), read.reverse_complement().bases()] {
                for (sector, (motif, len)) in starts.iter().enumerate() {
                    for (at, errors) in motif.starts(bases) {
                        let end = bases.len().min(at + len);
                        // Short of a few bases, as where the read lost some.
                        if end - at + len / 16 + 2 >= *len {
                            found.push(OldStrand { sector, errors, bases: DnaStrand::new(bases[at..end].to_vec()), whole: end - at == *len });
                        }
                    }
                }
            }
            found
        };
        Self(parallel_map(reads, in_read).into_iter().flatten().collect())
    }

    /// Those that may be right as they are.
    fn whole(&self) -> Vec<DnaStrand> {
        self.0.iter().filter(|strand| strand.whole && strand.errors == 0).map(|strand| strand.bases.clone()).collect()
    }

    /// The strands of a sector that go into the consensus: those with its
    /// exact first bases before those with an error in them, and of either
    /// an even selection if there are too many.
    fn likeliest(&self, sector: usize) -> Vec<DnaStrand> {
        let mut chosen = Vec::new();
        for errors in [0, 1] {
            let these: Vec<&OldStrand> = self.0.iter().filter(|strand| strand.sector == sector && strand.errors == errors).collect();
            let room = these.len().min(MAX_OLD_STRANDS / 2 - chosen.len());
            chosen.extend(evenly(these.len(), room).map(|i| these[i].bases.clone()));
        }
        chosen
    }

    /// The consensus of the strands that are like each other, as voted and
    /// as polished to the length of their sector's: that recovers strands a
    /// plain vote of a few noisy reads gets wrong.
    fn consensus(&self) -> Vec<DnaStrand> {
        let mut strands = Vec::new();
        for (sector, (_, len)) in ArchiveHeader::strand_starts().into_iter().enumerate() {
            let likeliest = self.likeliest(sector);
            let mut clusters = cluster_reads(&likeliest, &ClusterConfig::fitted(&likeliest));
            clusters.retain(|cluster| cluster.len() > 1);
            strands.extend(parallel_map(&clusters, |cluster| {
                let group: Vec<DnaStrand> = cluster.iter().take(64).map(|&i| likeliest[i].clone()).collect();
                [build_consensus(&group), build_consensus_with_length(&group, len)].into_iter().flatten().map(|voted| voted.sequence).collect::<Vec<_>>()
            }));
        }
        strands.concat()
    }
}

/// `count` of the numbers below `of`, evenly spaced.
pub(crate) fn evenly(of: usize, count: usize) -> impl Iterator<Item = usize> {
    let count = count.min(of);
    (0..count).map(move |i| i * of / count)
}

/// How many data rows each header among `strands` has, those that cannot be
/// read included: the numbers that another header in the same tube must not
/// have.
pub fn row_counts(strands: &[DnaStrand]) -> Vec<usize> {
    header_rows(strands).0.sizes()
}

/// What reads say the rows of one header are: how many of them, or of their
/// consensuses, have each.
type Votes = BTreeMap<Row, usize>;

/// Rows of headers, by how many data rows their header has.
#[derive(Default)]
struct Rows(BTreeMap<usize, Votes>);

impl Rows {
    fn add(&mut self, (number, payload): (u16, Vec<u8>)) {
        let data = usize::from(u16::from_le_bytes([payload[0], payload[1]]));
        if (1..=PARITY_FROM).contains(&data) {
            *self.0.entry(data).or_default().entry((number, payload[2..].to_vec())).or_default() += 1;
        }
    }

    /// The sizes there are headers of. One in some hundreds of the reads that
    /// cannot be read decodes as something it is not, with a size that no
    /// other read has.
    fn sizes(&self) -> Vec<usize> {
        let votes: Vec<(usize, usize)> = self.0.iter().map(|(&data, votes)| (data, votes.values().sum())).collect();
        let most = votes.iter().map(|&(_, votes)| votes).max().unwrap_or(0);
        votes.into_iter().filter(|&(_, votes)| votes == most || votes > 1 + most / 500).map(|(data, _)| data).collect()
    }

    /// Every header there are enough rows of, or why it cannot be read.
    fn headers(&self) -> Vec<Result<ArchiveHeader, String>> {
        /// Headers of one size looked for.
        const OF_ONE_SIZE: usize = 16;
        let mut headers = Vec::new();
        for data in self.sizes() {
            let mut votes = self.0[&data].clone();
            let of_size: usize = votes.values().sum();
            let mut header = assemble(data, &votes, None);
            for _ in 0..OF_ONE_SIZE {
                // A header that was read says what all its rows are. What
                // is left are the rows of another of its size, short of
                // those that are the same in both.
                let Some(read) = header.as_ref().ok().and_then(|header| rows_of(header, data).ok()) else { break };
                let read: Votes = read.1.into_iter().map(|row| (row, 1)).collect();
                votes.retain(|row, _| !read.contains_key(row));
                headers.push(header);
                // Or reads decoded as what they are not, but for the size.
                if votes.values().sum::<usize>() <= 1 + of_size / 50 {
                    header = Err(String::new());
                    break;
                }
                header = assemble(data, &votes, Some(&read)).or_else(|_| assemble(data, &votes, None));
            }
            match header {
                Err(why) if why.is_empty() => {}
                header => headers.push(header),
            }
        }
        headers
    }

    /// Whether there is a header, and each there is can be read.
    fn complete(&self) -> bool {
        let headers = self.headers();
        !headers.is_empty() && headers.iter().all(Result::is_ok)
    }
}

/// The header with `data` data rows that has most of `votes`; rows without
/// any are taken to be as in `otherwise`.
fn assemble(data: usize, votes: &Votes, otherwise: Option<&Votes>) -> Result<ArchiveHeader, String> {
    let most = |votes: &Votes, number: u16| {
        let versions = votes.range((number, Vec::new())..).take_while(|((n, _), _)| *n == number);
        versions.max_by_key(|(_, &votes)| votes).map(|((_, row), _)| row.clone())
    };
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
                return format!("the strands of two archive headers are mixed, and nothing tells them apart: both have {data} data rows");
            }
            format!("the archive header is incomplete: {arrived} of {} strands were read of a part that needs {rows} right", rows + parity)
        })?;
        table.extend(corrected.into_iter().flatten());
    }
    ArchiveHeader::from_table(&table).map_err(|e| e.to_string())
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

/// The rows of version 3 headers that `reads` have, and how many strands
/// with the header's primers there are among them.
fn header_rows(reads: &[DnaStrand]) -> (Rows, usize) {
    let codec = codec();
    let search = PrimerSearch::new([&primers()]).of_lengths(vec![vec![codec.strand_len()]]);
    // Those with both primers first.
    let mut found: Vec<Located> = parallel_map(reads, |r| search.locate(r)).into_iter().flatten().collect();
    let with_primers = found.len();
    found.sort_by_key(|strand| !strand.certain);
    let reads: Vec<DnaStrand> = found.into_iter().take(MAX_HEADER_READS).map(|found| found.strand).collect();
    let per_read = HedgesCodec::new(HedgesConfig { payload_bytes: 2 + ROW_BYTES, salt: SALT, max_expansions: READ_EXPANSIONS, ..HedgesConfig::default() });
    let mut rows = Rows::default();
    for (i, group) in reads.chunks(AT_ONCE).enumerate() {
        if i * AT_ONCE >= ENOUGH_READS && rows.complete() {
            break;
        }
        let decoded: Vec<_> = parallel_map(group, |r| per_read.decode_read(r)).into_iter().flatten().collect();
        // Reads too noisy to follow one at a time are left to the consensus.
        let too_noisy = decoded.len() * 4 < group.len();
        decoded.into_iter().for_each(|row| rows.add(row));
        if too_noisy {
            break;
        }
    }
    let mut sizes = vec![reads.len().min(SORTED_FIRST), reads.len()];
    sizes.dedup();
    for size in sizes {
        if rows.complete() {
            break;
        }
        let reads: Vec<DnaStrand> = evenly(reads.len(), size).map(|i| reads[i].clone()).collect();
        let mut clusters = cluster_reads(&reads, &ClusterConfig::fitted(&reads));
        clusters.retain(|cluster| cluster.len() > 1);
        let mut any = false;
        for group in clusters.chunks(AT_ONCE / 4) {
            let decoded: Vec<_> = parallel_map(group, |cluster| {
                let group: Vec<DnaStrand> = cluster.iter().take(64).map(|&i| reads[i].clone()).collect();
                let consensus = build_consensus_with_length(&group, codec.strand_len())?;
                codec.decode_consensus(&consensus.sequence, &consensus.confidence)
            });
            // The largest come first, so if none of these is a header's,
            // none is.
            let found = decoded.iter().flatten().count() > 0;
            any |= found;
            decoded.into_iter().flatten().for_each(|row| rows.add(row));
            if !found || rows.complete() {
                break;
            }
        }
        if !any {
            break;
        }
    }
    (rows, with_primers)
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

    /// A row of one and a row of the other pass for each other's damage.
    #[test]
    fn two_headers_of_one_size_that_cannot_be_told_apart_are_said_to_be_mixed() {
        let of = |name: &str| {
            let mut header = header(3);
            header.files.iter_mut().for_each(|f| f.name = format!("{name}/{}", f.name));
            header
        };
        let [ours, theirs] = [of("ours"), of("others")].map(|header| header_strands_of(&header, 10).unwrap());
        let error = (0..20)
            .find_map(|from| read_header(&ours.iter().chain(&theirs).cycle().skip(from).step_by(3).take(ours.len() + theirs.len()).cloned().collect::<Vec<_>>()).err())
            .unwrap();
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
        assert!((24..100).contains(&found.0.len()), "{} of {} reads", found.0.len(), reads.len());
        assert_eq!(read_header(&reads).unwrap(), old);
        // Of any number that can, only so many are compared.
        let start = ArchiveHeader::strand_starts()[1].0.clone();
        let alike: Vec<DnaStrand> = others(2 * MAX_OLD_STRANDS).iter().map(|read| DnaStrand::new([start.bases(), read.bases()].concat())).collect();
        assert_eq!(OldStrands::among(&alike).likeliest(1).len(), MAX_OLD_STRANDS / 2);

        let error = read_header(&others(500)).unwrap_err();
        assert!(error.starts_with("of 500 reads, 0 have the primers of an archive header") && error.contains("compared"), "{error}");
        assert_eq!(evenly(10, 4).collect::<Vec<_>>(), [0, 2, 5, 7]);
        assert_eq!(evenly(3, 9).collect::<Vec<_>>(), [0, 1, 2]);
        assert_eq!(evenly(0, 9).count(), 0);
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
