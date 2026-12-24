//! # HEDGES-style indel-correcting codec
//!
//! Press, Hawkins, Jones, Schaub and Finkelstein, "HEDGES error-correcting
//! code for DNA storage corrects indels and allows sequence constraints",
//! PNAS 117(31), 2020. The other codecs here need consensus over many
//! reads before they can decode a strand, because a single insertion or
//! deletion shifts everything after it. HEDGES decodes a strand from one
//! noisy read.
//!
//! **Encoding.** Each base carries one payload bit. The base for bit `i` is
//! chosen from the three bases that differ from the previous base (so the
//! code never writes a homopolymer), in an order fixed by a hash of a
//! secret salt, the bit position and the previous `context_bits` bits. The
//! bit picks the first or second base of that order. Because every base
//! depends on the bits before it, a wrong guess about any bit makes the
//! bases that follow stop matching the read.
//!
//! **Decoding.** A best-first (A*) search over states (bits decoded, read
//! bases consumed, recent bits, previous base). From each state it tries
//! both values of the next bit as a match or substitution, both as a
//! deletion, and an insertion of the next read base. Each edit costs about
//! `-ln(probability)` of that edit on the channel ([`EditCosts`]), so the
//! cheapest path is the most likely one, not merely the one with the fewest
//! edits. The lower bound `|read bases left - bits left|` times the cheaper
//! indel cost keeps the search admissible. When the cheapest path fails the
//! strand's CRC, the search keeps going and tries the next-cheapest
//! complete path (list decoding), up to [`HedgesConfig::max_candidates`].
//!
//! **Strands.** Each strand carries a 2-byte index, `payload_bytes` of
//! data and a CRC-8. In a file of more than 65,536 strands, parity included,
//! the index has 3 bytes ([`HedgesConfig::numbering`]). So a read that decodes to the wrong bits is rejected
//! rather than trusted. Lost or rejected strands are erasures for an outer
//! code such as the Reed-Solomon layer the VFS puts around the other codecs.
//!
//! This is a rate-1/2 variant (one bit per base) with the homopolymer
//! constraint built into the base choice; the published code also offers
//! other rates and a GC-window constraint.

use crate::base::{DnaCodec, DnaError, DnaStrand, Nucleotide, StrandCollection};
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

const ORDER: [Nucleotide; 4] = [Nucleotide::A, Nucleotide::C, Nucleotide::G, Nucleotide::T];

/// The six orderings of three candidate bases.
const PERMUTATIONS: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];

/// Search cost of each edit, about `-10 ln(p)` for an edit of probability
/// `p` per base.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditCosts {
    pub substitution: u32,
    pub insertion: u32,
    pub deletion: u32,
}

impl EditCosts {
    /// Costs for a channel with these per-base edit probabilities.
    pub fn for_channel(substitution: f64, insertion: f64, deletion: f64) -> Self {
        let cost = |p: f64| (-10.0 * p.clamp(1e-9, 0.5).ln()).round().max(1.0) as u32;
        Self { substitution: cost(substitution), insertion: cost(insertion), deletion: cost(deletion) }
    }
}

impl EditCosts {
    fn with_deletion(self, deletion: u32) -> Self {
        Self { deletion, ..self }
    }
}

impl Default for EditCosts {
    /// The low-fidelity array pool measured on ERP173549 (run ERR15127744):
    /// substitution 0.98%, insertion 0.10%, deletion 0.43% per base.
    fn default() -> Self {
        Self::for_channel(0.0098, 0.0010, 0.0043)
    }
}

/// What a state of the search has room for.
const MOST_CONTEXT_BITS: u32 = 30;
/// Half the bases a state can count, so that a read with as many extra ones
/// as its strand has still fits.
const MOST_PAYLOAD_BYTES: usize = u16::MAX as usize / 16 - 3;
/// Each expansion adds at most five states, and a state's number has 30 bits.
const MOST_EXPANSIONS: usize = 200_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HedgesConfig {
    /// Data bytes per strand, at most 4,092 (strand length is
    /// `(index_bytes + payload_bytes + 1) * 8`).
    pub payload_bytes: usize,
    /// Bytes of the number each strand starts with: 2, or 3 in a file of more
    /// strands than those count ([`HedgesConfig::numbering`]).
    pub index_bytes: usize,
    /// How many previous bits feed the hash, at most 30.
    pub context_bits: u32,
    pub salt: u64,
    /// Search states expanded per read before giving up on it, with
    /// 200 million as the most.
    pub max_expansions: usize,
    /// Complete decodes tried per read before giving up when each fails
    /// its CRC.
    pub max_candidates: usize,
    pub costs: EditCosts,
}

impl Default for HedgesConfig {
    fn default() -> Self {
        Self {
            payload_bytes: 16,
            index_bytes: 2,
            context_bits: 12,
            salt: 0x4845_4447_4553,
            max_expansions: 400_000,
            max_candidates: 16,
            costs: EditCosts::default(),
        }
    }
}

impl HedgesConfig {
    /// This configuration as a file of `strands` strands has it, parity
    /// included. Up to 65,536 take the 2 bytes there have always been. More
    /// take 3, and 8 bases more in each: 5% of a strand's 152. No release
    /// before this one wrote such a file, so the number of strands is all a
    /// reader needs to know.
    pub fn numbering(self, strands: usize) -> Self {
        Self { index_bytes: if strands > most_with_two_bytes() { 3 } else { self.index_bytes }, ..self }
    }
}

/// The strands that two bytes number. A debug build takes fewer from
/// `NUCLE_TEST_TWO_BYTE_STRANDS`, so that a test of wide numbers through the
/// CLI does not need 65,537 strands. A release build does not look.
fn most_with_two_bytes() -> usize {
    #[cfg(debug_assertions)]
    {
        static MOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        *MOST.get_or_init(|| std::env::var("NUCLE_TEST_TWO_BYTE_STRANDS").ok().and_then(|most| most.parse().ok()).unwrap_or(1 << 16).min(1 << 16))
    }
    #[cfg(not(debug_assertions))]
    {
        1 << 16
    }
}

#[derive(Debug, Clone)]
pub struct HedgesCodec {
    config: HedgesConfig,
}

impl HedgesCodec {
    /// Strands the widest index can tell apart.
    pub const MAX_STRANDS: usize = 1 << 24;

    /// # Panics
    ///
    /// If `config` has more than 30 context bits or more than 4,092 bytes in
    /// a strand: such strands could be written, but not read back. Or if its
    /// numbers have neither 2 bytes nor 3.
    pub fn new(config: HedgesConfig) -> Self {
        assert!(config.context_bits <= MOST_CONTEXT_BITS, "HEDGES reads back at most {MOST_CONTEXT_BITS} context bits, not {}", config.context_bits);
        assert!(config.payload_bytes <= MOST_PAYLOAD_BYTES, "HEDGES reads back at most {MOST_PAYLOAD_BYTES} bytes in a strand, not {}", config.payload_bytes);
        assert!(matches!(config.index_bytes, 2 | 3), "HEDGES numbers strands with 2 bytes or 3, not {}", config.index_bytes);
        Self { config }
    }

    /// The largest file this codec can number the strands of, with no
    /// parity strands, which are numbered after the data.
    pub fn max_bytes(&self) -> usize {
        Self::MAX_STRANDS * self.config.payload_bytes
    }

    /// Data strands a file of `len` bytes takes.
    pub fn strands_for(&self, len: usize) -> usize {
        len.div_ceil(self.config.payload_bytes).max(1)
    }

    pub fn strand_len(&self) -> usize {
        (self.config.index_bytes + self.config.payload_bytes + 1) * 8
    }

    /// Bytes of the number each strand starts with.
    pub fn index_bytes(&self) -> usize {
        self.config.index_bytes
    }

    /// This codec with another [`HedgesConfig::max_expansions`].
    pub fn with_expansions(&self, max_expansions: usize) -> Self {
        Self::new(HedgesConfig { max_expansions, ..self.config })
    }

    /// This codec for a file of `strands` strands, parity included.
    pub fn numbering(&self, strands: usize) -> Self {
        Self::new(self.config.numbering(strands))
    }

    fn mask(&self) -> u64 {
        (1u64 << self.config.context_bits) - 1
    }

    fn choose(&self, i: usize, history: u64, prev: Nucleotide, bit: u8) -> Nucleotide {
        let h = mix(self.config.salt ^ ((i as u64) << 40) ^ (history & self.mask()));
        let mut candidates = [Nucleotide::A; 3];
        let mut k = 0;
        for &b in &ORDER {
            if b != prev {
                candidates[k] = b;
                k += 1;
            }
        }
        candidates[PERMUTATIONS[(h % 6) as usize][bit as usize]]
    }

    /// The bases for `bits` (each 0 or 1).
    pub fn encode_bits(&self, bits: &[u8]) -> Vec<Nucleotide> {
        let mut prev = Nucleotide::A;
        let mut history = 0u64;
        bits.iter()
            .enumerate()
            .map(|(i, &b)| {
                let base = self.choose(i, history, prev, b);
                history = (history << 1) | b as u64;
                prev = base;
                base
            })
            .collect()
    }

    /// The `n_bits` most consistent with `read`, allowing substitutions,
    /// insertions and deletions, with the path's cost; `None` if the search
    /// exceeds `max_expansions`.
    pub fn decode_bits(&self, read: &[Nucleotide], n_bits: usize) -> Option<(Vec<u8>, u32)> {
        self.decode_bits_where(read, n_bits, |_| true)
    }

    /// Like [`Self::decode_bits`], but keeps searching past complete paths
    /// that `accept` rejects, returning the cheapest accepted one (at most
    /// `max_candidates` complete paths are tried).
    pub fn decode_bits_where(
        &self,
        read: &[Nucleotide],
        n_bits: usize,
        accept: impl FnMut(&[u8]) -> bool,
    ) -> Option<(Vec<u8>, u32)> {
        let costs = vec![self.config.costs; read.len()];
        self.search(read, &costs, n_bits, accept)
    }

    /// The A* search behind the decoders, with the cost of substituting or
    /// inserting each read base given per position (`costs[j]` for read
    /// base `j`; deletions use the configured cost).
    fn search(
        &self,
        read: &[Nucleotide],
        costs: &[EditCosts],
        n_bits: usize,
        mut accept: impl FnMut(&[u8]) -> bool,
    ) -> Option<(Vec<u8>, u32)> {
        // A search keeps every state it has seen, and a file is decoded with
        // one on every thread, so states are kept small: the strand's bases
        // so far, the read's, the bits that feed the hash and the last base,
        // in one number.
        let context = self.config.context_bits;
        if read.len() > usize::from(u16::MAX) || n_bits > usize::from(u16::MAX) || context > MOST_CONTEXT_BITS {
            return None;
        }
        let state = |i: usize, j: usize, history: u64, prev: Nucleotide| (i as u64) << 48 | (j as u64) << 32 | (history & self.mask()) << 2 | prev as u64;
        /// The end of `parent` for the first state, which has none.
        const NO_PARENT: u32 = u32::MAX >> 2;
        #[derive(Clone, Copy)]
        struct Node {
            state: u64,
            cost: u32,
            /// The state before, and in the lowest two bits the bit decoded
            /// on the way, or 2.
            parent_and_bit: u32,
        }
        let deletion = self.config.costs.deletion;
        let indel = costs.iter().map(|c| c.insertion).min().unwrap_or(u32::MAX).min(deletion);
        let mut candidates = 0usize;
        let len = read.len();
        let bound = |i: usize, j: usize| ((len - j) as i64 - (n_bits - i) as i64).unsigned_abs() as u32 * indel;
        let mut arena: Vec<Node> = vec![Node { state: state(0, 0, 0, Nucleotide::A), cost: 0, parent_and_bit: NO_PARENT << 2 | 2 }];
        let mut heap = BinaryHeap::new();
        heap.push(Reverse((bound(0, 0), 0u32)));
        let mut best: HashMap<u64, u32, BuildHasherDefault<StateHasher>> = HashMap::default();
        let mut expansions = 0usize;

        while let Some(Reverse((_, idx))) = heap.pop() {
            let node = arena[idx as usize];
            let (i, j) = ((node.state >> 48) as usize, (node.state >> 32) as usize & 0xFFFF);
            if i == n_bits && j == len {
                let mut bits = vec![0u8; n_bits];
                let mut k = idx;
                while k != NO_PARENT {
                    let n = arena[k as usize];
                    let bit = (n.parent_and_bit & 3) as u8;
                    if bit < 2 {
                        bits[(n.state >> 48) as usize - 1] = bit;
                    }
                    k = n.parent_and_bit >> 2;
                }
                if accept(&bits) {
                    return Some((bits, node.cost));
                }
                candidates += 1;
                if candidates >= self.config.max_candidates {
                    return None;
                }
                continue;
            }
            if best.get(&node.state).is_some_and(|&c| c < node.cost) {
                continue;
            }
            expansions += 1;
            if expansions > self.config.max_expansions.min(MOST_EXPANSIONS) {
                return None;
            }
            let history = node.state >> 2 & self.mask();
            let prev = Nucleotide::ALL[(node.state & 3) as usize];

            let mut push = |arena: &mut Vec<Node>, heap: &mut BinaryHeap<Reverse<(u32, u32)>>, (i, j): (usize, usize), history: u64, prev: Nucleotide, cost: u32, bit: u32| {
                let state = state(i, j, history, prev);
                let goal = i == n_bits && j == len;
                if !goal && best.get(&state).is_some_and(|&c| c <= cost) {
                    return;
                }
                best.insert(state, cost);
                arena.push(Node { state, cost, parent_and_bit: idx << 2 | bit });
                heap.push(Reverse((cost + bound(i, j), arena.len() as u32 - 1)));
            };

            // An extra base in the read.
            if j < len {
                push(&mut arena, &mut heap, (i, j + 1), history, prev, node.cost + costs[j].insertion, 2);
            }
            if i < n_bits {
                for b in 0..2u8 {
                    let expected = self.choose(i, history, prev, b);
                    let history = (history << 1) | u64::from(b);
                    // Read base matches or was substituted.
                    if j < len {
                        let cost = node.cost + if read[j] != expected { costs[j].substitution } else { 0 };
                        push(&mut arena, &mut heap, (i + 1, j + 1), history, expected, cost, u32::from(b));
                    }
                    // The written base is missing from the read.
                    push(&mut arena, &mut heap, (i + 1, j), history, expected, node.cost + deletion, u32::from(b));
                }
            }
        }
        None
    }

    /// Decode one read into (strand index, payload), or `None` if it does
    /// not decode or its CRC fails.
    pub fn decode_read(&self, read: &DnaStrand) -> Option<(u32, Vec<u8>)> {
        self.decode_with_costs(read, &vec![self.config.costs; read.len()])
    }

    /// Like [`Self::decode_read`], for a consensus of several reads:
    /// `confidence[j]` is the share of reads that agreed on base `j`. A base
    /// every read agreed on is expensive to call a substitution or an
    /// insertion, one they split on is cheap, so the search spends its
    /// budget where the reads disagreed (soft-decision decoding). Falls back
    /// to [`Self::decode_read`] when the lengths do not match.
    pub fn decode_consensus(&self, consensus: &DnaStrand, confidence: &[f64]) -> Option<(u32, Vec<u8>)> {
        if confidence.len() != consensus.len() {
            return self.decode_read(consensus);
        }
        self.decode_with_costs(consensus, &self.costs_of(confidence))
    }

    /// The payload that explains a consensus best, whatever its checksum: of
    /// strands that hold the same and were voted as one, which disagree in
    /// the bases of their numbers and checksums. Not to be trusted by itself.
    pub fn likeliest_payload(&self, consensus: &DnaStrand, confidence: &[f64]) -> Option<Vec<u8>> {
        if confidence.len() != consensus.len() {
            return None;
        }
        let (bits, _) = self.search(consensus.bases(), &self.costs_of(confidence), self.strand_len(), |_| true)?;
        let bytes = bits_to_bytes(&bits);
        Some(bytes[self.config.index_bytes..bytes.len() - 1].to_vec())
    }

    /// What it costs to call each base of a consensus wrong.
    fn costs_of(&self, confidence: &[f64]) -> Vec<EditCosts> {
        let floor = CONSENSUS_ERROR_FLOOR;
        let cost = |&c: &f64| {
            let wrong = (1.0 - c).clamp(floor, 0.5);
            EditCosts::for_channel(wrong, wrong, 0.0).with_deletion(self.config.costs.deletion)
        };
        confidence.iter().map(cost).collect()
    }

    fn decode_with_costs(&self, read: &DnaStrand, costs: &[EditCosts]) -> Option<(u32, Vec<u8>)> {
        let crc_ok = |bits: &[u8]| {
            let bytes = bits_to_bytes(bits);
            let body = bytes.len() - 1;
            crc8(&bytes[..body]) == bytes[body]
        };
        let (bits, _) = self.search(read.bases(), costs, self.strand_len(), crc_ok)?;
        let bytes = bits_to_bytes(&bits);
        let (index, payload) = bytes[..bytes.len() - 1].split_at(self.config.index_bytes);
        Some((index.iter().fold(0, |index, &byte| index << 8 | u32::from(byte)), payload.to_vec()))
    }

    /// The strand that carries `payload` (padded to `payload_bytes`) at
    /// position `index`.
    pub fn strand_for(&self, index: u32, payload: &[u8]) -> DnaStrand {
        let (p, index_bytes) = (self.config.payload_bytes, self.config.index_bytes);
        let mut bytes = index.to_be_bytes()[4 - index_bytes..].to_vec();
        bytes.extend_from_slice(&payload[..payload.len().min(p)]);
        bytes.resize(index_bytes + p, 0);
        bytes.push(crc8(&bytes));
        DnaStrand::new(self.encode_bits(&bytes_to_bits(&bytes)))
    }

    /// The written strand at position `index`, rebuilt exactly from noisy
    /// reads of it. Each read is decoded on its own and the first payload
    /// two reads agree on is re-encoded (a lone decode stands if nothing
    /// else decodes); decodes that name another index are ignored. After
    /// [`MAX_REPAIR_MISSES`] reads in a row fail with nothing decoded yet,
    /// the reads are taken to be too noisy and `None` comes back, so the
    /// caller can fall back to consensus without paying for every read.
    pub fn repair(&self, reads: &[DnaStrand], index: u32) -> Option<DnaStrand> {
        self.repair_counting(reads, index, &mut RepairStats::default())
    }

    /// [`Self::repair`], adding the reads it tried and decoded to `stats`,
    /// so a caller can tell when per-read decoding stops paying off.
    pub fn repair_counting(&self, reads: &[DnaStrand], index: u32, stats: &mut RepairStats) -> Option<DnaStrand> {
        let mut votes: HashMap<Vec<u8>, usize> = HashMap::new();
        let mut misses = 0;
        for read in reads {
            stats.tried += 1;
            match self.decode_read(read).filter(|(i, _)| *i == index) {
                Some((_, payload)) => {
                    stats.decoded += 1;
                    let n = votes.entry(payload.clone()).or_insert(0);
                    *n += 1;
                    if *n >= 2 {
                        return Some(self.strand_for(index, &payload));
                    }
                }
                None => {
                    misses += 1;
                    if votes.is_empty() && misses >= MAX_REPAIR_MISSES {
                        return None;
                    }
                }
            }
        }
        votes
            .into_iter()
            .max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0)))
            .map(|(payload, _)| self.strand_for(index, &payload))
    }
}

/// The lowest error probability a consensus base is given, however many
/// reads agreed on it: errors made in synthesis are shared by every read
/// of that molecule.
pub const CONSENSUS_ERROR_FLOOR: f64 = 0.002;

/// Hashes the search's small integer state keys with one multiply and
/// rotate per field (the Fx scheme). The default SipHash resists
/// adversarial keys, which these are not, and costs several times more per
/// lookup in a search that does one per expanded state.
#[derive(Default)]
struct StateHasher(u64);

impl StateHasher {
    fn add(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for StateHasher {
    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.add(u64::from(b)));
    }
    fn write_u8(&mut self, x: u8) {
        self.add(u64::from(x));
    }
    fn write_u32(&mut self, x: u32) {
        self.add(u64::from(x));
    }
    fn write_u64(&mut self, x: u64) {
        self.add(x);
    }
    fn write_usize(&mut self, x: usize) {
        self.add(x as u64);
    }
    fn finish(&self) -> u64 {
        // The map picks its bucket by the lowest bits, and those a product
        // mixes least.
        self.0.rotate_left(26)
    }
}

/// Consecutive undecodable reads after which [`HedgesCodec::repair`] gives
/// up on a strand.
pub const MAX_REPAIR_MISSES: usize = 3;

/// Reads tried and decoded by [`HedgesCodec::repair_counting`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RepairStats {
    pub tried: usize,
    pub decoded: usize,
}

impl DnaCodec for HedgesCodec {
    fn name(&self) -> &str {
        "hedges"
    }

    fn encode(&self, data: &[u8]) -> Result<StrandCollection, DnaError> {
        let p = self.config.payload_bytes;
        let chunks = self.strands_for(data.len());
        if chunks > Self::MAX_STRANDS {
            return Err(DnaError::EncodingError(format!(
                "HEDGES numbers its strands with at most 24 bits, so it takes files up to {} bytes ({} strands); this one is {}. \
                 Split it into parts",
                self.max_bytes(),
                Self::MAX_STRANDS,
                data.len(),
            )));
        }
        let codec = self.numbering(chunks);
        let strands = (0..chunks)
            .map(|k| codec.strand_for(k as u32, &data[(k * p).min(data.len())..((k + 1) * p).min(data.len())]))
            .collect();
        Ok(StrandCollection::from_strands(strands, data.len()))
    }

    fn decode(&self, strands: &StrandCollection) -> Result<Vec<u8>, DnaError> {
        let needed = self.strands_for(strands.original_size);
        if needed > Self::MAX_STRANDS {
            return Err(DnaError::DecodingError(format!(
                "no HEDGES file is {} bytes: the codec takes at most {}",
                strands.original_size,
                self.max_bytes()
            )));
        }
        // Before anything is allocated for that many: the size may come from a
        // header.
        if needed > strands.strand_count().max(1 << 16) {
            return Err(DnaError::DecodingError(format!(
                "a HEDGES file of {} bytes has {needed} strands of data, and {} are there",
                strands.original_size,
                strands.strand_count()
            )));
        }
        let codec = self.numbering(needed);
        // A CRC-8 passes about one wrong decode in 256, so when several
        // reads cover a strand the most common payload wins.
        let mut votes: Vec<HashMap<Vec<u8>, usize>> = vec![HashMap::new(); needed];
        for read in &strands.strands {
            if let Some((index, payload)) = codec.decode_read(read) {
                if let Some(slot) = votes.get_mut(index as usize) {
                    *slot.entry(payload).or_insert(0) += 1;
                }
            }
        }
        let missing: Vec<usize> = votes.iter().enumerate().filter(|(_, v)| v.is_empty()).map(|(k, _)| k).collect();
        if !missing.is_empty() {
            return Err(DnaError::DecodingError(format!("{} of {} strands did not decode: {:?}", missing.len(), needed, missing)));
        }
        let mut out: Vec<u8> = votes
            .into_iter()
            .flat_map(|v| v.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(payload, _)| payload).unwrap_or_default())
            .collect();
        out.truncate(strands.original_size);
        Ok(out)
    }

    fn strand_length(&self, data_len: usize, _number: usize) -> Option<usize> {
        Some(self.numbering(self.strands_for(data_len)).strand_len())
    }
}

fn bytes_to_bits(bytes: &[u8]) -> Vec<u8> {
    bytes.iter().flat_map(|&b| (0..8).rev().map(move |k| (b >> k) & 1)).collect()
}

fn bits_to_bytes(bits: &[u8]) -> Vec<u8> {
    bits.chunks(8).map(|c| c.iter().fold(0u8, |acc, &b| (acc << 1) | b)).collect()
}

fn crc8(bytes: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in bytes {
        crc ^= b;
        for _ in 0..8 {
            crc = if crc & 0x80 != 0 { (crc << 1) ^ 0x07 } else { crc << 1 };
        }
    }
    crc
}

fn mix(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A read with independent substitutions, insertions and deletions at
    /// `rate` each, from a small deterministic generator.
    fn corrupt(bases: &[Nucleotide], rate: f64, seed: u64) -> Vec<Nucleotide> {
        let mut x = seed;
        let mut next = || {
            x = mix(x);
            (x >> 11) as f64 / (1u64 << 53) as f64
        };
        let mut out = Vec::new();
        for &b in bases {
            let r = next();
            if r < rate {
                continue;
            }
            if r < 2.0 * rate {
                out.push(ORDER[((next() * 4.0) as usize).min(3)]);
            } else {
                out.push(b);
            }
            if next() < rate {
                out.push(ORDER[((next() * 4.0) as usize).min(3)]);
            }
        }
        out
    }

    /// Strands with one payload, voted as one, disagree in the bases of their
    /// number and checksum. The payload is what they agree on, whether the
    /// number has two bytes or three.
    #[test]
    fn the_payload_of_strands_voted_as_one_is_found() {
        let payload: Vec<u8> = (0..16).map(|i| 200 - 11 * i).collect();
        for strands in [3, 70_000] {
            let codec = HedgesCodec::new(HedgesConfig::default().numbering(strands));
            let one = codec.strand_for(1, &payload);
            let other = codec.strand_for(2, &payload);
            // Half the reads for each, and one read more for the first.
            let confidence: Vec<f64> = one.bases().iter().zip(other.bases()).map(|(a, b)| if a == b { 1.0 } else { 0.52 }).collect();
            assert!(confidence.iter().filter(|&&c| c < 1.0).count() > 2);
            let mut mixed = one.bases().to_vec();
            let last = mixed.len() - 1;
            // A checksum that is neither's.
            mixed[last] = Nucleotide::ALL.into_iter().find(|&base| base != mixed[last] && base != mixed[last - 1]).unwrap();
            let mut confidence = confidence;
            confidence[last] = 0.52;
            assert_eq!(codec.likeliest_payload(&DnaStrand::new(mixed), &confidence), Some(payload.clone()), "{strands} strands");
        }
    }

    #[test]
    fn round_trips_and_never_writes_a_homopolymer() {
        let codec = HedgesCodec::new(HedgesConfig::default());
        let data: Vec<u8> = (0..200u32).map(|i| (i * 37 % 256) as u8).collect();
        let encoded = codec.encode(&data).unwrap();
        assert_eq!(encoded.strands.len(), 13);
        for s in &encoded.strands {
            assert_eq!(s.len(), codec.strand_len());
            assert!(s.bases().windows(2).all(|w| w[0] != w[1]));
        }
        assert_eq!(codec.decode(&encoded).unwrap(), data);
    }

    #[test]
    fn decodes_single_reads_with_indels() {
        let codec = HedgesCodec::new(HedgesConfig { costs: EditCosts::for_channel(0.01, 0.01, 0.01), ..HedgesConfig::default() });
        let data: Vec<u8> = (0..16 * 40).map(|i| (i * 7 + 3) as u8).collect();
        let encoded = codec.encode(&data).unwrap();
        // About 1% substitutions, 1% insertions and 1% deletions per base:
        // several indels in most 152 nt reads.
        let reads: Vec<DnaStrand> = encoded
            .strands
            .iter()
            .enumerate()
            .map(|(k, s)| DnaStrand::new(corrupt(s.bases(), 0.01, k as u64 + 1)))
            .collect();
        let decoded = reads.iter().filter(|r| codec.decode_read(r).is_some()).count();
        assert!(decoded >= 38, "{decoded} of 40 single reads decoded");
        let with_indels = reads.iter().zip(&encoded.strands).filter(|(r, s)| r.len() != s.len()).count();
        assert!(with_indels >= 15, "the channel should shift most reads: {with_indels}");
    }

    #[test]
    fn a_wrong_decode_is_rejected_not_returned() {
        let codec = HedgesCodec::new(HedgesConfig::default());
        let encoded = codec.encode(&[42u8; 16]).unwrap();
        // Garbage of the right length must not decode to a valid strand.
        let junk = DnaStrand::new((0..codec.strand_len()).map(|k| ORDER[k * 7 % 4]).collect());
        assert!(codec.decode_read(&junk).is_none());
        // The real strand still decodes.
        assert_eq!(codec.decode_read(&encoded.strands[0]).unwrap().1, vec![42u8; 16]);
    }

    #[test]
    fn the_last_number_of_two_bytes_is_used_and_the_next_takes_three() {
        let codec = HedgesCodec::new(HedgesConfig { payload_bytes: 2, ..HedgesConfig::default() });
        let data: Vec<u8> = (0..131_073).map(|i| (i / 7 % 251) as u8).collect();
        let narrow = codec.encode(&data[..131_072]).unwrap();
        assert_eq!((narrow.strand_count(), narrow.strands[65_535].len()), (65_536, 40));
        assert!(codec.decode(&narrow).unwrap() == data[..131_072]);
        let wide = codec.encode(&data).unwrap();
        assert_eq!((wide.strand_count(), wide.strands[0].len()), (65_537, 48));
        assert!(codec.decode(&wide).unwrap() == data);
        let read = codec.numbering(65_537).decode_read(&wide.strands[65_536]).unwrap();
        assert_eq!(read, (65_536, vec![data[131_072], 0]));
    }

    #[test]
    fn the_longest_strand_with_a_wide_number_reads_back() {
        let codec = HedgesCodec::new(HedgesConfig { payload_bytes: MOST_PAYLOAD_BYTES, index_bytes: 3, ..HedgesConfig::default() });
        let payload: Vec<u8> = (0..MOST_PAYLOAD_BYTES).map(|i| (i * 7 % 251) as u8).collect();
        assert_eq!(codec.decode_read(&codec.strand_for(70_000, &payload)), Some((70_000, payload)));
    }

    #[test]
    fn a_file_past_the_last_strand_number_is_refused() {
        let codec = HedgesCodec::new(HedgesConfig { payload_bytes: 1, ..HedgesConfig::default() });
        let err = codec.encode(&vec![0; (1 << 24) + 1]).unwrap_err().to_string();
        assert!(err.contains("up to 16777216 bytes (16777216 strands)"), "{err}");
        assert_eq!(HedgesCodec::new(HedgesConfig::default()).max_bytes(), 268_435_456);
    }

    /// The size can come from a header, and used to be allocated for.
    #[test]
    fn a_size_no_file_could_have_is_refused() {
        let codec = HedgesCodec::new(HedgesConfig::default());
        let mut encoded = codec.encode(&[1u8; 40]).unwrap();
        for (size, why) in [(32_000_000, "2000000 strands of data, and 3 are there"), (300_000_000, "at most 268435456")] {
            encoded.original_size = size;
            let err = codec.decode(&encoded).unwrap_err().to_string();
            assert!(err.contains(why), "{err}");
        }
    }

    #[test]
    fn missing_strands_are_reported() {
        let codec = HedgesCodec::new(HedgesConfig::default());
        let mut encoded = codec.encode(&[1u8; 40]).unwrap();
        encoded.strands.remove(1);
        let err = codec.decode(&encoded).unwrap_err();
        assert!(err.to_string().contains("1 of 3 strands did not decode"), "{err}");
    }

    #[test]
    fn the_most_common_payload_wins_when_reads_disagree() {
        let codec = HedgesCodec::new(HedgesConfig::default());
        let truth = codec.encode(&[7u8; 16]).unwrap();
        // A valid strand for the same index with other data stands in for
        // a read whose wrong decode slipped past the CRC; it arrives first.
        let impostor = codec.encode(&[9u8; 16]).unwrap().strands[0].clone();
        let mut reads = truth.clone();
        reads.strands = vec![impostor, truth.strands[0].clone(), truth.strands[0].clone()];
        assert_eq!(codec.decode(&reads).unwrap(), vec![7u8; 16]);
    }

    #[test]
    fn repair_rebuilds_the_exact_strand_from_noisy_reads() {
        let codec = HedgesCodec::new(HedgesConfig { costs: EditCosts::for_channel(0.01, 0.01, 0.01), ..HedgesConfig::default() });
        let written = codec.encode(&(0..48u8).collect::<Vec<_>>()).unwrap();
        for (k, strand) in written.strands.iter().enumerate() {
            let reads: Vec<DnaStrand> =
                (0..5).map(|r| DnaStrand::new(corrupt(strand.bases(), 0.01, 100 * k as u64 + r))).collect();
            assert!(reads.iter().any(|r| r != strand), "the reads should carry errors");
            assert_eq!(codec.repair(&reads, k as u32).as_ref(), Some(strand), "strand {k}");
        }
        // A strand's reads never repair to another position.
        assert_eq!(codec.repair(&written.strands[..1], 1), None);
    }

    #[test]
    fn consensus_confidence_steers_the_search_to_disputed_bases() {
        let budget = HedgesConfig { max_expansions: 3_000, ..HedgesConfig::default() };
        let codec = HedgesCodec::new(budget);
        let written = codec.encode(&[0x5Au8; 16]).unwrap().strands.remove(0);
        // Five wrong bases, each in a column the reads split on.
        let mut bases = written.bases().to_vec();
        let mut confidence = vec![1.0; bases.len()];
        for k in [9, 37, 70, 101, 133] {
            bases[k] = ORDER[(ORDER.iter().position(|&n| n == bases[k]).unwrap() + 2) % 4];
            confidence[k] = 1.0 / 3.0;
        }
        let consensus = DnaStrand::new(bases);
        let decoded = codec.decode_consensus(&consensus, &confidence).expect("soft decoding fits the budget");
        assert_eq!(decoded, (0, vec![0x5Au8; 16]));
        // Mismatched lengths fall back to the plain decoder.
        assert_eq!(codec.decode_consensus(&written, &[1.0]).map(|d| d.0), Some(0));
        // Without the confidence, the same budget runs out.
        assert_eq!(codec.decode_read(&consensus), None);
    }

    #[test]
    fn repair_gives_up_on_reads_it_cannot_decode() {
        let codec = HedgesCodec::new(HedgesConfig { max_expansions: 20_000, ..HedgesConfig::default() });
        let junk: Vec<DnaStrand> =
            (0..10).map(|r| DnaStrand::new((0..codec.strand_len()).map(|k| ORDER[(k * 7 + r) % 4]).collect())).collect();
        assert_eq!(codec.repair(&junk, 0), None);
    }

    #[test]
    fn bits_bytes_and_crc_helpers() {
        assert_eq!(bits_to_bytes(&bytes_to_bits(&[0xA5, 0x01])), vec![0xA5, 0x01]);
        // CRC-8 (poly 0x07) check value.
        assert_eq!(crc8(b"123456789"), 0xF4);
    }
}
