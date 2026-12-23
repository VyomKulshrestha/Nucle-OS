//! # HEDGES strands with Reed-Solomon parity
//!
//! What a pool and a block device both do with data kept as HEDGES strands:
//! compute parity over the strands' bytes, write it as HEDGES strands too,
//! and get the data strands back from whatever reads there are of each, on
//! every core.

use crate::consensus::build_consensus_with_length;
use crate::parallel::parallel_map;
use crate::reed_solomon::{ReedSolomon, RsConfig, MAX_PARITY};
use nucle_codec::base::DnaStrand;
use nucle_codec::hedges::{HedgesCodec, HedgesConfig, RepairStats};
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};

/// Reed-Solomon parity for a HEDGES file, written as HEDGES strands too.
///
/// The other codecs' parity is computed over strand bases and stored as
/// packed bytes, which a single insertion or deletion scrambles. Here the
/// parity is computed over each strand's data bytes and encoded with
/// HEDGES under the indices after the data strands, so parity survives
/// indels exactly as data does: the inner HEDGES / outer Reed-Solomon
/// arrangement of Press et al. 2020.
pub fn hedges_parity_strands(data: &[u8], data_strand_count: usize, redundancy: usize) -> Result<Vec<DnaStrand>, String> {
    let hedges = HedgesCodec::new(HedgesConfig::default());
    let rs = ReedSolomon::new(RsConfig::new(redundancy));
    let too_many = |parity: usize| {
        format!(
            "encoding failed: HEDGES numbers its strands with 16 bits, parity included, so a file takes at most {}; this one \
             needs {data_strand_count} data and {parity} parity strands. Ask for less parity, or use the ternary codec, which \
             takes files up to {} bytes",
            HedgesCodec::MAX_STRANDS,
            TernaryCodec::new(TernaryConfig::no_overlap()).max_bytes()
        )
    };
    let parity = rs.parity_strands_for(data_strand_count);
    if redundancy <= MAX_PARITY && data_strand_count + parity > HedgesCodec::MAX_STRANDS {
        return Err(too_many(parity));
    }
    rs.encode_block(&hedges_rows(data, data_strand_count))
        .map_err(|e| format!("ECC encoding failed: {}", e))?
        .iter()
        .enumerate()
        .map(|(j, row)| {
            let index = u16::try_from(data_strand_count + j).map_err(|_| too_many(parity))?;
            Ok(hedges.strand_for(index, row))
        })
        .collect()
}

/// The payload each of a HEDGES file's `data_strand_count` data strands
/// carries: consecutive slices of `data`, the last padded with zeros.
pub fn hedges_rows(data: &[u8], data_strand_count: usize) -> Vec<Vec<u8>> {
    let p = HedgesConfig::default().payload_bytes;
    (0..data_strand_count)
        .map(|k| {
            let mut row = data[(k * p).min(data.len())..((k + 1) * p).min(data.len())].to_vec();
            row.resize(p, 0);
            row
        })
        .collect()
}

/// Search states per read in the first, read-by-read pass over a HEDGES
/// file. On the measured low-fidelity array channel this decodes 94.8% of
/// single reads in a quarter of the time the full budget takes.
pub const HEDGES_PER_READ_EXPANSIONS: usize = 50_000;

/// Strands [`hedges_rebuild_data_strands`] decodes read by read before
/// judging whether that is working, the search states each trial read
/// gets, and the share of reads that must decode for it to carry on. Even
/// at this small budget most reads of the measured low-fidelity array
/// channel decode and almost no Nanopore-grade ones do, so the trial tells
/// the two apart for a fraction of the time a full search would take.
const HEDGES_TRIAL_STRANDS: usize = 8;
const HEDGES_TRIAL_EXPANSIONS: usize = 20_000;
const HEDGES_PER_READ_MIN_SHARE: f64 = 0.25;

/// The exact data strands of a HEDGES file, from its reads. Every strand,
/// parity included, is rebuilt read by read ([`HedgesCodec::repair`]) or,
/// when no read decodes on its own, from the length-aware consensus of its
/// reads, decoded with each base's edit costs set by how strongly the reads
/// agreed on it ([`HedgesCodec::decode_consensus`]); then Reed-Solomon over
/// the data bytes restores whatever is still missing or wrong. Positions
/// nothing could restore are left out, so the codec reports them.
///
/// Reads noisier than HEDGES can follow one at a time (Nanopore-grade,
/// about 7% error) make every per-read search run to its limit, so the
/// first strands are tried read by read to see whether that pays: if fewer
/// than a quarter of the reads tried decode, the rest go straight to
/// consensus. Strands are independent, so after that trial they are
/// decoded on every available core.
pub fn hedges_rebuild_data_strands(
    data_groups: &[Vec<DnaStrand>],
    parity_groups: &[Vec<DnaStrand>],
    parity_per_stripe: usize,
) -> Vec<DnaStrand> {
    let hedges = HedgesCodec::new(HedgesConfig::default());
    let groups: Vec<&[DnaStrand]> = data_groups.iter().chain(parity_groups).map(Vec::as_slice).collect();
    let mut rows = hedges_decode_rows(&groups);
    let parity_rows = rows.split_off(data_groups.len());
    let data_rows = rows;
    let rows = if parity_rows.is_empty() {
        data_rows
    } else {
        match ReedSolomon::new(RsConfig::new(parity_per_stripe)).decode_block(&data_rows, &parity_rows) {
            Ok(rows) => rows.into_iter().map(Some).collect(),
            Err(_) => data_rows,
        }
    };
    rows.iter()
        .enumerate()
        .filter_map(|(i, row)| Some(hedges.strand_for(u16::try_from(i).ok()?, row.as_ref()?)))
        .collect()
}

/// Each HEDGES strand's payload from its reads, where `groups[i]` holds the
/// reads of strand index `i`; `None` where nothing decodes. See
/// [`hedges_rebuild_data_strands`] for the order this tries.
pub fn hedges_decode_rows(groups: &[&[DnaStrand]]) -> Vec<Option<Vec<u8>>> {
    let hedges = HedgesCodec::new(HedgesConfig::default());
    let per_read = HedgesCodec::new(HedgesConfig { max_expansions: HEDGES_PER_READ_EXPANSIONS, ..HedgesConfig::default() });
    let trial_reader = HedgesCodec::new(HedgesConfig { max_expansions: HEDGES_TRIAL_EXPANSIONS, ..HedgesConfig::default() });
    // Each strand: decoded read by read with `reader` (when given), else
    // from its length-aware consensus.
    let payload = |index: usize, reader: Option<&HedgesCodec>, stats: &mut RepairStats| -> Option<Vec<u8>> {
        let group = groups[index];
        let index = u16::try_from(index).ok()?;
        let decoded = match reader.and_then(|r| r.repair_counting(group, index, stats)) {
            Some(strand) => hedges.decode_read(&strand),
            None => {
                let consensus = build_consensus_with_length(group, hedges.strand_len())?;
                hedges.decode_consensus(&consensus.sequence, &consensus.confidence)
            }
        };
        decoded.filter(|(i, _)| *i == index).map(|(_, p)| p)
    };

    // Trial: the first strands, read by read and in parallel, to see
    // whether single reads decode on this channel.
    let trial: Vec<usize> = (0..groups.len().min(HEDGES_TRIAL_STRANDS)).collect();
    let mut stats = RepairStats::default();
    let mut rows: Vec<Option<Vec<u8>>> = Vec::with_capacity(groups.len());
    for (row, trial_stats) in parallel_map(&trial, |&i| {
        let mut stats = RepairStats::default();
        (payload(i, Some(&trial_reader), &mut stats), stats)
    }) {
        rows.push(row);
        stats.tried += trial_stats.tried;
        stats.decoded += trial_stats.decoded;
    }
    let read_by_read = stats.decoded as f64 >= HEDGES_PER_READ_MIN_SHARE * stats.tried as f64;
    let rest: Vec<usize> = (rows.len()..groups.len()).collect();
    let reader = read_by_read.then_some(&per_read);
    rows.extend(parallel_map(&rest, |&i| payload(i, reader, &mut RepairStats::default())));
    rows
}
