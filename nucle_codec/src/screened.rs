//! # Strands that can be made, whatever the file holds
//!
//! Vendors of oligos have trouble with long runs of one base and with much or
//! little G and C. The Yin-Yang codec writes a file of zeros as `ATATAT...`
//! from end to end, and Reed-Solomon parity over ternary strands has whatever
//! bases it comes out with. HEDGES keeps to the limits by its construction, at
//! half the density of Yin-Yang.
//!
//! Here a strand is written in [`CHOICES`] ways and the best is kept. Its bytes
//! are XORed with a keystream that depends on the choice, which stands in its
//! first four bases, and on the strand's number, so that strands with one
//! content do not look alike. A way is good if the strand with its primers has
//! 40 to 60% G and C and no run of more than four, as published pools were made,
//! and the best of those has the fewest runs of four and then of three, where
//! sequencers lose bases most often. A reader only needs the choice.
//!
//! - [`ScreenedYinYang`], `yin-yang-screened`: 34 bytes of payload in 148
//!   bases, data and parity alike. The strand's number stands after the choice.
//! - [`ScreenedTernary`], `ternary-screened`: the data strands of the ternary
//!   codec, which keep to the limits as they are, and parity strands with a
//!   choice, 4 bases longer.
//!
//! A strand read with a wrong base in the choice or the number is lost, 12
//! bases of 148.

use crate::base::{DnaCodec, DnaError, DnaStrand, Nucleotide, StrandCollection};
use crate::parallel::parallel_map;
use crate::ternary::{TernaryCodec, TernaryConfig};
use crate::yinyang::YinYangCodec;

/// Ways to write a strand, and all a reader looks for. More of them made
/// strands with fewer runs and no better read ones.
pub const CHOICES: usize = 16;

/// Bases the choice takes: a byte, of which the last four bits say it.
const CHOICE_BASES: usize = 4;
/// What the choice's byte is XORed with. It keeps the first two bases G and T.
const CHOICE_MARK: u8 = 0x96;

/// Stands for the strand's number where the number itself is the content.
const OF_NUMBERS: usize = 1 << 20;

fn choice_bases(choice: usize) -> [Nucleotide; CHOICE_BASES] {
    Nucleotide::byte_to_bases(choice as u8 ^ CHOICE_MARK)
}

fn choice_of(strand: &[Nucleotide]) -> Option<(usize, &[Nucleotide])> {
    let (choice, rest) = strand.split_first_chunk::<CHOICE_BASES>()?;
    Some((usize::from(Nucleotide::bases_to_byte(*choice) ^ CHOICE_MARK) % CHOICES, rest))
}

/// `bytes` XORed with the keystream of a strand and a choice: eight bytes at a
/// time from a mix of both and of the place.
fn keyed(bytes: &[u8], strand: usize, choice: usize) -> Vec<u8> {
    let word = |i: usize| {
        let mut z = (strand as u64) << 32 ^ (choice as u64) << 16 ^ i as u64 ^ 0x6E75_636C_7772_6974;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)).to_le_bytes()
    };
    bytes.chunks(8).enumerate().flat_map(|(i, bytes)| bytes.iter().zip(word(i)).map(|(byte, key)| byte ^ key).collect::<Vec<u8>>()).collect()
}

/// How many bases a strand, as it will be made, is outside what published pools
/// kept to: too many or too few of G and C for 40 to 60%, and more than four of
/// one base in a row. 0 is within.
pub fn outside_practice(whole: &[Nucleotide]) -> usize {
    let gc = whole.iter().filter(|base| base.is_gc()).count();
    let (least, most) = ((2 * whole.len()).div_ceil(5), 3 * whole.len() / 5);
    let longest_run = whole.chunk_by(|a, b| a == b).map(<[Nucleotide]>::len).max().unwrap_or(0);
    least.saturating_sub(gc) + gc.saturating_sub(most) + longest_run.saturating_sub(4)
}

/// What strands stand between once they are made: a file's primers.
#[derive(Debug, Clone, Default)]
struct Between {
    before: Vec<Nucleotide>,
    after: Vec<Nucleotide>,
}

impl Between {
    /// The best strand of those `write` gives for each choice. `place` says
    /// which is looked at first and so kept among equals.
    ///
    /// None may be within. A way fails for 38.5% of strands. By what each way
    /// fails under each of 256 primer pairs, all 16 do for one strand in 10
    /// million: once in 160 files of 65,536 strands. Then the nearest is kept,
    /// and `NucleOS::strands_outside_practice` names it.
    fn best(&self, place: usize, write: impl Fn(usize) -> Vec<Nucleotide>) -> DnaStrand {
        let runs = |bases: &[Nucleotide], of: usize| bases.chunk_by(|a, b| a == b).filter(|run| run.len() >= of).count();
        let trouble = |strand: &Vec<Nucleotide>| {
            let whole = [&self.before, strand, &self.after].map(Vec::as_slice).concat();
            (outside_practice(&whole), runs(strand, 4), runs(strand, 3))
        };
        let best = (0..CHOICES).map(|tried| write((place + tried) % CHOICES)).min_by_key(trouble);
        DnaStrand::new(best.unwrap_or_default())
    }
}

/// Yin-Yang strands that can be made. See the [module](self).
#[derive(Debug, Clone, Default)]
pub struct ScreenedYinYang(Between);

impl ScreenedYinYang {
    /// Bytes of the file in each strand, or of parity.
    pub const ROW: usize = 34;
    /// Bases of every strand.
    pub const STRAND_BASES: usize = CHOICE_BASES + 4 * (2 + Self::ROW);
    /// Strands the 2-byte number can tell apart, parity included.
    pub const MAX_STRANDS: usize = 1 << 16;
    /// Bases that say which strand it is.
    pub const START_BASES: usize = CHOICE_BASES + 8;

    /// For strands that will stand between `before` and `after`. How a file is
    /// read does not depend on them.
    pub fn between(before: &DnaStrand, after: &DnaStrand) -> Self {
        Self(Between { before: before.bases().to_vec(), after: after.bases().to_vec() })
    }

    /// Strands of data a file of `len` bytes takes. Its length, in 4 bytes,
    /// comes first.
    pub fn strands_for(&self, len: usize) -> usize {
        len.saturating_add(4).div_ceil(Self::ROW)
    }

    /// What the data strands of a file hold.
    pub fn rows(data: &[u8]) -> Result<Vec<Vec<u8>>, DnaError> {
        let length = u32::try_from(data.len()).map_err(|_| DnaError::EncodingError(format!("{} bytes are too many for a 32-bit length", data.len())))?;
        let mut whole = [&length.to_be_bytes(), data].concat();
        whole.resize(whole.len().next_multiple_of(Self::ROW), 0);
        Ok(whole.chunks(Self::ROW).map(<[u8]>::to_vec).collect())
    }

    /// Strand `number` of a file, which holds `row`. Parity strands are
    /// numbered after the data strands.
    pub fn strand(&self, number: usize, row: &[u8]) -> Result<DnaStrand, DnaError> {
        let said = u16::try_from(number)
            .map_err(|_| DnaError::EncodingError(format!("strand {number} is past the 16-bit strand number; {} is the last", Self::MAX_STRANDS - 1)))?
            .to_be_bytes();
        Ok(self.0.best(number, |choice| {
            let choice_bases = choice_bases(choice);
            let bytes = [keyed(&said, OF_NUMBERS, choice), keyed(row, number, choice)].concat();
            [&choice_bases[..], &YinYangCodec::encode_bits(&bytes, choice_bases[CHOICE_BASES - 1]).unwrap_or_default()].concat()
        }))
    }

    /// The first [`Self::START_BASES`] that strand `number` of any file can
    /// have, one for each choice.
    pub fn starts(number: usize) -> impl Iterator<Item = Vec<Nucleotide>> {
        let said = (number as u16).to_be_bytes();
        (0..CHOICES).map(move |choice| {
            let choice_bases = choice_bases(choice);
            [&choice_bases[..], &YinYangCodec::encode_bits(&keyed(&said, OF_NUMBERS, choice), choice_bases[CHOICE_BASES - 1]).unwrap_or_default()].concat()
        })
    }

    /// Which strand of its file this is, and what it holds.
    pub fn read(strand: &DnaStrand) -> Option<(usize, Vec<u8>)> {
        let (choice, rest) = choice_of(strand.bases())?;
        let whole = &rest[..rest.len() / 4 * 4];
        let bytes = YinYangCodec::decode_bits(whole, strand.bases()[CHOICE_BASES - 1]).ok()?;
        let (said, row) = bytes.split_first_chunk::<2>()?;
        let number = keyed(said, OF_NUMBERS, choice);
        let number = usize::from(u16::from_be_bytes([number[0], number[1]]));
        Some((number, keyed(row, number, choice)))
    }

    /// Strand `number` as it was written with `row` in it, going by a read of
    /// it, or of nothing, for the choice.
    pub fn as_written(number: usize, row: &[u8], read: Option<&DnaStrand>) -> DnaStrand {
        let differ = |start: &Vec<Nucleotide>| read.map_or(0, |read| start.iter().zip(read.bases()).filter(|(a, b)| a != b).count());
        let start = Self::starts(number).min_by_key(differ).unwrap_or_default();
        let choice = choice_of(&start).map_or(0, |(choice, _)| choice);
        let rest = YinYangCodec::encode_bits(&keyed(row, number, choice), start[Self::START_BASES - 1]).unwrap_or_default();
        DnaStrand::new([start, rest].concat())
    }

    /// The file that the rows of its data strands hold.
    pub fn from_rows(rows: &[Vec<u8>]) -> Option<Vec<u8>> {
        let whole = rows.concat();
        let (length, rest) = whole.split_first_chunk::<4>()?;
        rest.get(..u32::from_be_bytes(*length) as usize).map(<[u8]>::to_vec)
    }
}

impl DnaCodec for ScreenedYinYang {
    fn name(&self) -> &str {
        "yin-yang-screened"
    }

    fn encode(&self, data: &[u8]) -> Result<StrandCollection, DnaError> {
        if data.is_empty() {
            return Err(DnaError::EncodingError("empty input data".into()));
        }
        let needed = self.strands_for(data.len());
        if needed > Self::MAX_STRANDS {
            return Err(DnaError::EncodingError(format!(
                "yin-yang-screened numbers its strands with 16 bits, so it takes files up to {} bytes ({} strands); this one is {}. HEDGES and Fountain take larger ones",
                Self::MAX_STRANDS * Self::ROW - 4,
                Self::MAX_STRANDS,
                data.len()
            )));
        }
        let rows: Vec<(usize, Vec<u8>)> = Self::rows(data)?.into_iter().enumerate().collect();
        let strands = parallel_map(&rows, |(number, row)| self.strand(*number, row)).into_iter().collect::<Result<Vec<_>, _>>()?;
        Ok(StrandCollection::from_strands(strands, data.len()))
    }

    /// Of several strands with one number the first is taken.
    fn decode(&self, strands: &StrandCollection) -> Result<Vec<u8>, DnaError> {
        let missing = |what: String| DnaError::DecodingError(format!("yin-yang-screened: {what}"));
        let read = parallel_map(&strands.strands, Self::read);
        let count = match strands.original_size {
            0 => {
                let first = read.iter().flatten().find(|(number, _)| *number == 0).and_then(|(_, row)| row.first_chunk::<4>());
                self.strands_for(u32::from_be_bytes(*first.ok_or_else(|| missing("strand 0, which has the file's length, is missing".into()))?) as usize)
            }
            size => self.strands_for(size),
        };
        // Before anything is allocated for that many: the size may come from a
        // header.
        if count > read.len() {
            return Err(missing(format!("the file has {count} strands of data, and {} are there", read.len())));
        }
        let mut rows: Vec<Option<Vec<u8>>> = vec![None; count];
        for (number, row) in read.into_iter().flatten().filter(|(_, row)| row.len() == Self::ROW) {
            if let Some(slot) = rows.get_mut(number).filter(|slot| slot.is_none()) {
                *slot = Some(row);
            }
        }
        if let Some(lost) = rows.iter().position(Option::is_none) {
            return Err(missing(format!("strand {lost} of {count} is missing")));
        }
        let file = Self::from_rows(&rows.into_iter().flatten().collect::<Vec<_>>()).ok_or_else(|| missing("the length it says is past its end".into()))?;
        if strands.original_size > 0 && file.len() != strands.original_size {
            return Err(missing(format!("the strands say {} bytes, not the file's {}", file.len(), strands.original_size)));
        }
        Ok(file)
    }

    fn strand_length(&self, data_len: usize, number: usize) -> Option<usize> {
        (number < self.strands_for(data_len)).then_some(Self::STRAND_BASES)
    }
}

/// Ternary strands with parity strands that can be made. See the
/// [module](self).
#[derive(Debug, Clone, Default)]
pub struct ScreenedTernary(Between);

impl ScreenedTernary {
    /// For strands that will stand between `before` and `after`.
    pub fn between(before: &DnaStrand, after: &DnaStrand) -> Self {
        Self(Between { before: before.bases().to_vec(), after: after.bases().to_vec() })
    }

    /// The codec of the data strands.
    pub fn data() -> TernaryCodec {
        TernaryCodec::new(TernaryConfig::no_overlap())
    }

    /// Bases of a parity strand over data strands of `data_bases`.
    pub fn parity_bases(data_bases: usize) -> usize {
        CHOICE_BASES + data_bases.next_multiple_of(4)
    }

    /// Parity strand `place` of a file, which holds `row`: Reed-Solomon parity
    /// over whole data strands, four bases to a byte.
    pub fn parity_strand(&self, place: usize, row: &[u8]) -> DnaStrand {
        self.0.best(place, |choice| [&choice_bases(choice)[..], DnaStrand::from_packed_bytes(&keyed(row, 0, choice)).bases()].concat())
    }

    /// The first `len` bases, choice included, that a parity strand can have
    /// whose [`Self::read_parity`] starts with `start`, one for each choice.
    pub fn parity_starts(start: &[Nucleotide], len: usize) -> impl Iterator<Item = Vec<Nucleotide>> {
        let row = DnaStrand::new(start[..start.len() / 4 * 4].to_vec()).unpack_bytes();
        (0..CHOICES).map(move |choice| {
            let mut bases = choice_bases(choice).to_vec();
            bases.extend_from_slice(DnaStrand::from_packed_bytes(&keyed(&row, 0, choice)).bases());
            bases.truncate(len);
            bases
        })
    }

    /// The parity as it stands beside the data strands. It has no number, but
    /// its first bases are the same sum of the data strands' numbers as the rest
    /// is of the rest, and that names it.
    pub fn read_parity(strand: &DnaStrand) -> Option<DnaStrand> {
        let (choice, rest) = choice_of(strand.bases())?;
        let row = DnaStrand::new(rest[..rest.len() / 4 * 4].to_vec()).unpack_bytes();
        Some(DnaStrand::from_packed_bytes(&keyed(&row, 0, choice)))
    }
}

impl DnaCodec for ScreenedTernary {
    fn name(&self) -> &str {
        "ternary-screened"
    }

    fn encode(&self, data: &[u8]) -> Result<StrandCollection, DnaError> {
        Self::data().encode(data)
    }

    fn decode(&self, strands: &StrandCollection) -> Result<Vec<u8>, DnaError> {
        Self::data().decode(strands)
    }

    fn strand_length(&self, data_len: usize, number: usize) -> Option<usize> {
        Self::data().strand_length(data_len, number)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stable_rng::StableRng;

    fn primers() -> (DnaStrand, DnaStrand) {
        let strand = |bases: &str| DnaStrand::from_str(bases).unwrap();
        (strand("GGACAGGAGACGATCCGAGA"), strand("AACTTATCCTGGATGCCTCG"))
    }

    fn random(seed: u64, len: usize) -> Vec<u8> {
        let mut rng = StableRng::seed_from_u64(seed);
        (0..len).map(|_| rng.gen_u8()).collect()
    }

    fn files() -> Vec<Vec<u8>> {
        let csv: String = (0..400).map(|i| format!("{i},S{:04},{}.5,2026-12-24\n", i * 7 % 999, i % 40)).collect();
        vec![random(1, 5_000), csv.into_bytes(), vec![0; 5_000], vec![0xFF; 5_000], b"0123456789".repeat(400)]
    }

    /// Any file, and parity over it, comes out with 40 to 60% G and C and no
    /// base more than four times in a row, primers included.
    #[test]
    fn every_strand_can_be_made() {
        let (before, after) = primers();
        let (yin_yang, ternary) = (ScreenedYinYang::between(&before, &after), ScreenedTernary::between(&before, &after));
        let mut strands = Vec::new();
        for (i, file) in files().iter().enumerate() {
            strands.extend(yin_yang.encode(file).unwrap().strands);
            // Rows of parity are as random as they can be, or all zeros.
            for place in 0..200 {
                strands.push(ternary.parity_strand(place, &random((1_000 * i + place) as u64, 41)));
                strands.push(ternary.parity_strand(place, &[0; 41]));
            }
        }
        assert!(strands.len() > 2_000);
        for strand in strands {
            let whole = DnaStrand::new([before.bases(), strand.bases(), after.bases()].concat());
            assert!((0.4..=0.6).contains(&whole.gc_content()), "{whole}");
            assert!(whole.bases().chunk_by(|a, b| a == b).all(|run| run.len() <= 4), "{whole}");
        }
    }

    /// With primers that no strand can make up for, the nearest is written.
    #[test]
    fn a_strand_that_cannot_be_within_is_the_nearest_and_reads_back() {
        let g = DnaStrand::from_str(&"G".repeat(20)).unwrap();
        let codec = ScreenedYinYang::between(&g, &g);
        let file = random(5, 100);
        let encoded = codec.encode(&file).unwrap();
        for (number, strand) in encoded.strands.iter().enumerate() {
            let outside = |strand: &DnaStrand| outside_practice(&[g.bases(), strand.bases(), g.bases()].concat());
            let row = &ScreenedYinYang::rows(&file).unwrap()[number];
            let ways = ScreenedYinYang::starts(number).map(|start| ScreenedYinYang::as_written(number, row, Some(&DnaStrand::new(start))));
            assert!(outside(strand) >= 16 && ways.map(|way| outside(&way)).min() == Some(outside(strand)));
        }
        assert_eq!(codec.decode(&encoded).unwrap(), file);
        assert_eq!(outside_practice(DnaStrand::from_str("ACGTACGTAC").unwrap().bases()), 0);
        assert_eq!(outside_practice(DnaStrand::from_str("AATTAACGCG").unwrap().bases()), 0);
        assert_eq!(outside_practice(DnaStrand::from_str("AATTAACATG").unwrap().bases()), 2);
        assert_eq!(outside_practice(DnaStrand::from_str("ACGAAAAACG").unwrap().bases()), 1);
    }

    #[test]
    fn files_come_back_whatever_order_their_strands_are_in() {
        let (before, after) = primers();
        let codec = ScreenedYinYang::between(&before, &after);
        for len in [1, 29, 30, 31, 64, 65, 3_000] {
            let file = random(len as u64, len);
            let mut encoded = codec.encode(&file).unwrap();
            assert!(encoded.strands.len() == codec.strands_for(len) && encoded.strands.iter().all(|s| s.len() == ScreenedYinYang::STRAND_BASES));
            encoded.strands.reverse();
            assert_eq!(codec.decode(&encoded).unwrap(), file);
            // How it is read does not depend on the primers, nor on the size
            // being known.
            encoded.original_size = 0;
            assert_eq!(ScreenedYinYang::default().decode(&encoded).unwrap(), file);
            encoded.strands.pop();
            assert!(codec.decode(&encoded).unwrap_err().to_string().contains("yin-yang-screened"));
        }
        assert!(codec.encode(&[]).is_err());
        let err = codec.encode(&vec![0; ScreenedYinYang::MAX_STRANDS * ScreenedYinYang::ROW - 3]).unwrap_err().to_string();
        assert!(err.contains("up to 2228220 bytes"), "{err}");
    }

    #[test]
    fn parity_strands_come_back_and_strands_say_which_they_are() {
        let (before, after) = primers();
        let (yin_yang, ternary) = (ScreenedYinYang::between(&before, &after), ScreenedTernary::between(&before, &after));
        for place in [0, 1, 255, 40_000] {
            let row = random(place as u64, 41);
            let strand = ternary.parity_strand(place, &row);
            assert_eq!(strand.len(), ScreenedTernary::parity_bases(162));
            assert_eq!(ScreenedTernary::read_parity(&strand).unwrap(), DnaStrand::from_packed_bytes(&row));
            assert!(ScreenedTernary::parity_starts(&DnaStrand::from_packed_bytes(&row).bases()[..12], 12).any(|start| strand.bases().starts_with(&start)));
            let strand = yin_yang.strand(place, &row[..34]).unwrap();
            assert_eq!(ScreenedYinYang::read(&strand).unwrap(), (place, row[..34].to_vec()));
            assert_eq!(ScreenedYinYang::as_written(place, &row[..34], Some(&strand)), strand);
            assert!(ScreenedYinYang::starts(place).any(|start| strand.bases().starts_with(&start)));
        }
        assert!(yin_yang.strand(ScreenedYinYang::MAX_STRANDS, &[0; 34]).is_err());
        assert!(ScreenedYinYang::read(&DnaStrand::from_str("ACGTACG").unwrap()).is_none());
        assert!(ScreenedTernary::read_parity(&DnaStrand::from_str("ACG").unwrap()).is_none());
    }

    /// Strands in a tube are read by these rules for as long as they last.
    #[test]
    fn strands_are_written_as_they_always_were() {
        let (before, after) = primers();
        let (yin_yang, ternary) = (ScreenedYinYang::between(&before, &after), ScreenedTernary::between(&before, &after));
        let mut digest = 0xcbf2_9ce4_8422_2325u64;
        for (i, file) in files().iter().enumerate() {
            let parity = (0..20).map(|place| ternary.parity_strand(place, &random((100 * i + place) as u64, 41)));
            for strand in yin_yang.encode(file).unwrap().strands.into_iter().chain(parity) {
                for base in strand.bases() {
                    digest = (digest ^ u64::from(base.to_bits())).wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
        }
        let first = yin_yang.encode(b"hello").unwrap().strands[0].to_string();
        assert_eq!((first.as_str(), format!("{digest:016x}").as_str()), (
            "GTCAGCTGATCTGAGTTCAGGCTATAGTTCGTTTCTGGTGGTGATGTCGTATGGTTCGATTCCAAGGAGTTATTGGAATCAATTAATGTTCGTATCTGGCAGTTAATATTTACAATCAACTATGCGATGGAACCCTAGTGTGTTCTGG",
            "678d6c8eebd49e2e"
        ));
    }
}
