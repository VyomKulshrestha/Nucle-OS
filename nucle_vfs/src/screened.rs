//! Files whose strands are screened (see [`nucle_codec::screened`]): their
//! parity, and how they are read and corrected.
//!
//! What the parity is over is not what stands in the strands, so reads are
//! voted first, the votes are turned into what they hold, and Reed-Solomon
//! corrects that. A strand whose choice or number was read wrong holds nothing
//! of use. One of `yin-yang-screened` says so, since the number does not fit
//! its place, and counts as lost, which takes half the parity of a wrong one.

use crate::syscall::CodecKind;
use nucle_codec::base::{DnaCodec, DnaStrand, StrandCollection};
use nucle_codec::screened::{ScreenedTernary, ScreenedYinYang};
use nucle_ecc::parallel::parallel_map;
use nucle_ecc::pipeline::{pack_bases, retry_decode_written, Place, Recovered, Retried, RetryLimit, Slot, StrandLayout};
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig, MAX_PARITY};
use nucle_index::primer::PrimerPair;
use std::borrow::Cow;

/// Bases to each Reed-Solomon symbol of these files.
const BASES_PER_SYMBOL: usize = 4;

/// The largest file whose `yin-yang-screened` strands can be numbered along with
/// their parity.
fn most_bytes(rs: &ReedSolomon) -> usize {
    let fits = |data: usize| data + rs.parity_strands_for(data) <= ScreenedYinYang::MAX_STRANDS;
    let (mut fit, mut too_many) = (0, ScreenedYinYang::MAX_STRANDS + 1);
    while too_many - fit > 1 {
        let middle = (fit + too_many) / 2;
        if fits(middle) { fit = middle } else { too_many = middle }
    }
    (fit * ScreenedYinYang::ROW).saturating_sub(4)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Screened {
    YinYang,
    Ternary,
}

impl Screened {
    pub fn of(codec: CodecKind) -> Option<Self> {
        match codec {
            CodecKind::YinYangScreened => Some(Self::YinYang),
            CodecKind::TernaryScreened => Some(Self::Ternary),
            _ => None,
        }
    }

    /// Whether a strand is written in the best of several ways. The data strands
    /// of ternary are not, and few of them are outside 40 to 60% GC.
    pub fn is_chosen(self, is_parity: bool) -> bool {
        self == Self::YinYang || is_parity
    }

    /// Whether the strands of a file of `size` bytes can be numbered, those of
    /// its parity too, or why not.
    pub fn fits(self, size: usize, redundancy: usize) -> Result<(), String> {
        if self == Self::Ternary || redundancy > MAX_PARITY {
            return Ok(());
        }
        let rs = ReedSolomon::new(RsConfig::new(redundancy));
        let most = most_bytes(&rs);
        if size <= most {
            return Ok(());
        }
        Err(format!(
            "encoding failed: yin-yang-screened numbers its strands with 16 bits, parity included, so with {redundancy} parity strands for each stripe it \
             takes files up to {most} bytes; this one is {size}. HEDGES and Fountain take larger ones"
        ))
    }

    /// The parity strands of a file with these data strands, to stand between
    /// the primers of `pair`.
    pub fn parity_strands(self, data: &[u8], data_strands: &[DnaStrand], redundancy: usize, pair: &PrimerPair) -> Result<Vec<DnaStrand>, String> {
        let (before, after) = (&pair.forward, pair.reverse.reverse_complement());
        let failed = |e: String| format!("ECC encoding failed: {e}");
        let rows = match self {
            Self::YinYang => ScreenedYinYang::rows(data).map_err(|e| failed(e.to_string()))?,
            Self::Ternary => data_strands.iter().map(|strand| pack_bases(strand.bases(), BASES_PER_SYMBOL)).collect(),
        };
        let parity = ReedSolomon::new(RsConfig::new(redundancy)).encode_block(&rows).map_err(|e| failed(e.to_string()))?;
        let numbered: Vec<(usize, Vec<u8>)> = parity.into_iter().enumerate().collect();
        match self {
            Self::YinYang => {
                let codec = ScreenedYinYang::between(before, &after);
                parallel_map(&numbered, |(j, row)| codec.strand(rows.len() + j, row)).into_iter().collect::<Result<_, _>>().map_err(|e| failed(e.to_string()))
            }
            Self::Ternary => {
                let codec = ScreenedTernary::between(before, &after);
                Ok(parallel_map(&numbered, |(j, row)| codec.parity_strand(*j, row)))
            }
        }
    }

    /// The lengths a file's data and parity strands were written with, and
    /// those of what they hold.
    fn lengths(self, size: usize, data: usize, parity: usize, rs_config: RsConfig) -> ([Vec<usize>; 2], Vec<usize>) {
        match self {
            Self::YinYang => {
                let written = |count: usize| vec![ScreenedYinYang::STRAND_BASES; count];
                ([written(data), written(parity)], vec![ScreenedYinYang::ROW * BASES_PER_SYMBOL; data])
            }
            Self::Ternary => {
                let codec = ScreenedTernary::default();
                let of_data: Vec<usize> = (0..data).map(|i| codec.strand_length(size, i).unwrap_or(0)).collect();
                let of_parity = StrandLayout::new(rs_config, &of_data).parity_lengths().unwrap_or_default().into_iter().map(ScreenedTernary::parity_bases).collect();
                ([of_data.clone(), of_parity], of_data)
            }
        }
    }

    /// What the vote for the strand at `place`, of a file with `data` strands
    /// of data, stands for beside its parity.
    pub fn holds(self, place: Place, data: usize, vote: Cow<DnaStrand>) -> Option<Cow<DnaStrand>> {
        match (self, place) {
            (Self::Ternary, Place::Data(_)) => Some(vote),
            (Self::Ternary, Place::Parity(_)) => ScreenedTernary::read_parity(&vote).map(Cow::Owned),
            (Self::YinYang, place) => {
                let number = match place {
                    Place::Data(i) => i,
                    Place::Parity(j) => data + j,
                };
                let (said, row) = ScreenedYinYang::read(&vote)?;
                (said == number && row.len() == ScreenedYinYang::ROW).then(|| Cow::Owned(DnaStrand::from_packed_bytes(&row)))
            }
        }
    }

    /// Votes, corrects and decodes a file from the reads of its strands, until
    /// it `is_right`: the strands as they were written, and the file.
    pub fn read<'g>(
        self,
        (data_groups, parity_groups): (&'g [Vec<DnaStrand>], &'g [Vec<DnaStrand>]),
        size: usize,
        parity_per_stripe: usize,
        limit: RetryLimit,
        is_right: &dyn Fn(&[u8]) -> bool,
    ) -> (Retried<'g>, Option<Vec<u8>>) {
        let data = data_groups.len();
        let rs_config = RsConfig::new(if parity_groups.is_empty() { 0 } else { parity_per_stripe }).with_bases_per_symbol(BASES_PER_SYMBOL);
        let ([written_data, written_parity], held) = self.lengths(size, data, parity_groups.len(), rs_config);
        let mut file = None;
        let mut decode = |strands: &[Slot], many: bool| {
            let decoded = match self {
                Self::YinYang => {
                    let rows: Option<Vec<Vec<u8>>> = strands.iter().map(|slot| Some(slot.as_ref()?.unpack_bytes())).collect();
                    rows.and_then(|rows| ScreenedYinYang::from_rows(&rows)).filter(|file| is_right(file))
                }
                Self::Ternary => {
                    let strands: Vec<DnaStrand> = strands.iter().flatten().map(|strand| strand.as_ref().clone()).collect();
                    ScreenedTernary::default().decode_right(&StrandCollection::from_strands(strands, size), many, is_right)
                }
            };
            file = decoded;
            file.is_some()
        };
        let retried = retry_decode_written(
            (data_groups, parity_groups),
            (&written_data, &written_parity),
            |place, vote| self.holds(place, data, vote),
            StrandLayout::new(rs_config, &held),
            limit,
            &mut decode,
        );
        let strands = match self {
            Self::Ternary => return (retried, file),
            Self::YinYang => {
                let as_written = |(i, slot): (usize, Slot<'g>)| Some(Cow::Owned(ScreenedYinYang::as_written(i, &slot?.unpack_bytes(), data_groups[i].first())));
                retried.recovered.strands.into_iter().enumerate().map(as_written).collect()
            }
        };
        (Retried { recovered: Recovered { strands, failed: retried.recovered.failed }, ..retried }, file)
    }
}
