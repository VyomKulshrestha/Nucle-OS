//! # The channel by molecules
//!
//! What a sequencer gives back of a pool, in the order it happens:
//!
//! 1. **Synthesis** makes each strand in its own amount ([`Yield`]) and each
//!    molecule with its own errors. Every read of a molecule has them.
//! 2. **Copies.** What is taken from the tube holds a random number of each
//!    strand's molecules, Poisson around its share. A strand with none is
//!    lost, however deep the sequencing.
//! 3. **Storage** breaks molecules ([`crate::decay`]) and damages bases.
//! 4. **PCR** copies a molecule 95% of the time in each cycle, so the
//!    families of a few molecules differ in size, and some strands a little
//!    better than others.
//! 5. **Sequencing** draws reads from the families. Each read has an error
//!    rate of its own, and some places are misread more often, in every read.
//!
//! [`sequence`] gives each read as the strand it is of, in the direction it was
//! written. [`Sequenced::as_the_sequencer_gives`] turns them into what a
//! sequencer gives: either way round, between adapters, some cut short, two in
//! one read, and in no order.
//!
//! There is no rate of lost strands. A strand is lost because it had no
//! molecule or no read, and errors two reads share come from one molecule,
//! which more reads do not vote out.
//!
//! The numbers and the real pools they come from and were checked on are in
//! [docs/channel.md](https://github.com/VyomKulshrestha/NucleOS/blob/main/docs/channel.md).
//!
//! Each strand's draws depend on the seed and its place alone, not on the
//! other strands, so adding strands changes nothing for those before them.

use crate::errors::MeasuredFeatures;
use crate::strand::{ErrorCounts, SynthStrand};
use nucle_codec::parallel::parallel_map;
use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::stable_rng::StableRng;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Copies of each strand taken from the tube, unless a run says otherwise:
/// the most in the dilution series the channel was checked on, and enough
/// that hardly any strand is lost for want of a molecule.
pub const DEFAULT_COPIES: f64 = 1_000.0;

/// How often a molecule is copied in one cycle of PCR. Chen et al. 2020
/// (doi:10.1038/s41467-020-16958-3) model their dilutions with it.
const PCR_EFFICIENCY: f64 = 0.95;

/// Cycles whose chance in copying is drawn. Later ones add little: a family
/// that has doubled three times evens out.
const DRAWN_CYCLES: u32 = 3;

/// Strands with more molecules than this get families of one size.
const MOST_FAMILIES_DRAWN: u64 = 64;

/// Spread of the logarithm of reads that amplification adds, strand by
/// strand: a standard deviation of 0.005 in the efficiency of each cycle
/// (Gimpel et al. 2023, doi:10.1038/s41467-023-41729-1, who call it an upper
/// bound) over 30 cycles.
const PCR_BIAS: f64 = 0.005 * 30.0;

/// Substitutions per base for each half-life a strand has been stored
/// (Gimpel et al. 2023).
const DAMAGE_PER_HALF_LIFE: f64 = 1.64e-4;

/// The most reads a strand gets, as a multiple of the average.
const MOST_READS_OVER_USUAL: f64 = 1_000.0;

/// The most often one kind of error happens at a place, however prone it is.
const MOST_ERRORS_AT_A_PLACE: f64 = 0.8;

/// Bases of context that say how error-prone a place is.
const CONTEXT: usize = 5;

// ---------------------------------------------------------------------------
// What a pool and an instrument are like
// ---------------------------------------------------------------------------

/// How unevenly a synthesis makes its strands.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Yield {
    /// Standard deviation of the logarithm of a strand's amount.
    pub spread: f64,
    /// Share of strands that come out weak: with anything from nothing to
    /// all of the amount they would have had.
    pub weak: f64,
}

impl Yield {
    pub const EVEN: Yield = Yield { spread: 0.0, weak: 0.0 };

    /// One strand's amount; 1 on average.
    fn draw(&self, rng: &mut StableRng) -> f64 {
        let usual = (self.spread * standard_normal(rng) - self.spread * self.spread / 2.0).exp();
        let part = if rng.gen_f64() < self.weak { rng.gen_f64() } else { 1.0 };
        usual * part / (1.0 - self.weak / 2.0)
    }

    /// The chance that a strand has none of something, such as molecules or
    /// reads, that is drawn in proportion to its amount and comes to `mean`
    /// for each strand on average.
    pub fn chance_of_none(&self, mean: f64) -> f64 {
        const HALF: i32 = 120;
        let (mut sum, mut weights) = (0.0, 0.0);
        for i in -HALF..=HALF {
            let z = f64::from(i) * 6.0 / f64::from(HALF);
            let weight = (-z * z / 2.0).exp();
            let here = mean * (self.spread * z - self.spread * self.spread / 2.0).exp() / (1.0 - self.weak / 2.0);
            let weak = if here > 1e-9 { -(-here).exp_m1() / here } else { 1.0 };
            sum += weight * ((1.0 - self.weak) * (-here).exp() + self.weak * weak);
            weights += weight;
        }
        sum / weights
    }
}

/// Errors made in copying or reading a strand, per base.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Errors {
    /// Outside runs of one base; [`MeasuredFeatures`] raises it in them.
    pub insertion: f64,
    pub deletion: f64,
    /// Substitutions, and how all three follow the place and the bases.
    pub features: MeasuredFeatures,
    /// Share of inserted bases that repeat the one before them. The others
    /// are any of the four.
    pub repeats: f64,
    /// How much places differ, by the five bases around them: the standard
    /// deviation of the logarithm of the rate.
    pub hot_spots: f64,
}

impl Errors {
    pub fn none() -> Self {
        Self::uniform(0.0, 0.0, 0.0)
    }

    /// The same rates everywhere and any base for any other.
    pub fn uniform(substitution: f64, insertion: f64, deletion: f64) -> Self {
        let each = substitution / 3.0;
        let mut to = [[each; 4]; 4];
        for (i, row) in to.iter_mut().enumerate() {
            row[i] = 0.0;
        }
        let features = MeasuredFeatures {
            substitution: to,
            first_base_sub_factor: 1.0,
            sub_ramp: (1.0, 1.0),
            ins_ramp: (1.0, 1.0),
            del_ramp: (1.0, 1.0),
            homopolymer_del: [1.0; 6],
            homopolymer_ins: [1.0; 6],
        };
        Self { insertion, deletion, features, repeats: 0.0, hot_spots: 0.0 }
    }

    fn are_none(&self) -> bool {
        self.insertion <= 0.0 && self.deletion <= 0.0 && self.features.mean_substitution() <= 0.0
    }

    /// Per base, outside runs of one base.
    pub fn total_per_base(&self) -> f64 {
        self.insertion + self.deletion + self.features.mean_substitution()
    }
}

/// The molecules a synthesis makes, amplified as its pool was.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Synthesis {
    pub amounts: Yield,
    pub errors: Errors,
    /// Share of molecules that lack a stretch between their primers. One
    /// that lacks a primer is not amplified and never seen.
    pub gaps: f64,
}

/// A sequencer and its base caller.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Instrument {
    pub errors: Errors,
    /// How much reads differ in quality: the variance of a read's error
    /// rate over the square of its mean.
    pub unevenness: f64,
    pub library: Library,
}

/// What reads hold besides one whole strand.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Library {
    /// Bases of the adapter in front of a strand and behind it, the fewest
    /// and the most.
    pub before: (usize, usize),
    pub after: (usize, usize),
    /// Share of reads that end 7 to 14 bases before the strand does.
    pub cut_short: f64,
    /// Share of reads that hold two strands, one after the other.
    pub joined: f64,
    /// Share of reads that begin as one strand and go on as another.
    pub spliced: f64,
}

impl Library {
    /// Pairs of Illumina reads, merged into whole strands.
    pub const MERGED_PAIRS: Library = Library { before: (0, 0), after: (0, 0), cut_short: 0.0, joined: 0.0, spliced: 0.001 };

    /// Ligated for a MinION: as the raw reads of LCRC's high-fidelity pool
    /// (SRR33980962) hold them.
    pub const LIGATED: Library = Library { before: (26, 40), after: (9, 15), cut_short: 0.41, joined: 0.05, spliced: 0.001 };
}

/// The end of Oxford Nanopore's ligation adapter that is read before a
/// strand. What is read after one is its complement, back to front.
const LIGATION_ADAPTER: &str = "GTTTAACCTTTTTTTTTTAATGTACTTCGTTCAGTTACGTATTGCT";

/// One tube, stored and sequenced once.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Run {
    pub seed: u64,
    /// Reads sequenced, divided by the strands ordered.
    pub reads: f64,
    /// Molecules of each strand taken from the tube, on average.
    pub copies: f64,
    /// Breaks per nucleotide while stored.
    pub breaks_per_nt: f64,
}

/// What came off the sequencer.
#[derive(Debug, Clone, Default)]
pub struct Sequenced {
    /// In the order of the strands they are of.
    pub reads: Vec<SynthStrand>,
    /// Molecules that broke in storage.
    pub broken: u64,
}

impl Sequenced {
    /// The reads as a sequencer gives them. Each still knows its strand
    /// ([`SynthStrand::source`]), and of two that were joined the other as
    /// well ([`SynthStrand::joined_to`]), for measuring what software makes
    /// of them; nothing in the bases says it.
    pub fn as_the_sequencer_gives(self, library: Library, seed: u64) -> Vec<SynthStrand> {
        let mut rng = StableRng::seed_from_u64(seed ^ 0x5EC0_1D5E_0DDB_A115);
        let mut reads = self.reads;
        for last in (1..reads.len()).rev() {
            reads.swap(last, rng.gen_range(0..last + 1));
        }
        let spliced: Vec<Option<DnaStrand>> = (0..reads.len())
            .map(|i| {
                let other = rng.gen_range(0..reads.len());
                let (head, tail) = (reads[i].sequence.bases(), reads[other].sequence.bases());
                let at = (head.len().min(tail.len()) as f64 * rng.gen_f64_range(0.2..0.8)) as usize;
                (rng.gen_f64() < library.spliced && other != i).then(|| DnaStrand::new([&head[..at], &tail[at..]].concat()))
            })
            .collect();
        for (read, spliced) in reads.iter_mut().zip(spliced) {
            read.sequence = spliced.unwrap_or_else(|| std::mem::replace(&mut read.sequence, DnaStrand::new(Vec::new())));
        }

        let front = DnaStrand::from_str(LIGATION_ADAPTER).expect("the adapter is DNA");
        let back = front.reverse_complement();
        let between = |rng: &mut StableRng, (fewest, most): (usize, usize)| rng.gen_range(fewest..most + 1);
        let mut out: Vec<SynthStrand> = Vec::with_capacity(reads.len());
        let mut reads = reads.into_iter();
        while let Some(mut read) = reads.next() {
            let next = if rng.gen_f64() < library.joined { reads.next() } else { None };
            read.joined_to = next.as_ref().map(|next| next.source);
            let mut either_way = |strand: DnaStrand| if rng.gen_f64() < 0.5 { strand.reverse_complement() } else { strand };
            let whole = std::mem::replace(&mut read.sequence, DnaStrand::new(Vec::new()));
            let mut bases = either_way(whole).bases().to_vec();
            if let Some(next) = next {
                let next = either_way(next.sequence);
                // Half are joined end to end, half with both adapters between.
                if rng.gen_f64() < 0.5 {
                    bases.extend_from_slice(&back.bases()[..between(&mut rng, library.after)]);
                    bases.extend_from_slice(&front.bases()[front.len() - between(&mut rng, library.before)..]);
                }
                bases.extend_from_slice(next.bases());
            }
            if rng.gen_f64() < library.cut_short {
                bases.truncate(bases.len().saturating_sub(rng.gen_range(7..15)));
            } else {
                bases.extend_from_slice(&back.bases()[..between(&mut rng, library.after)]);
            }
            let from = front.len() - between(&mut rng, library.before);
            read.sequence = DnaStrand::new([&front.bases()[from..], &bases].concat());
            read.quality_scores = vec![read.quality_scores.first().copied().unwrap_or(40); read.sequence.len()];
            read.strand_id = out.len() as u64;
            out.push(read);
        }
        out
    }
}

// ---------------------------------------------------------------------------
// The channel
// ---------------------------------------------------------------------------

/// Sends `strands` through synthesis, storage, PCR and sequencing.
pub fn sequence(strands: &[DnaStrand], synthesis: &Synthesis, instrument: &Instrument, run: Run) -> Sequenced {
    let made = Prepared::new(&synthesis.errors, 0x5E17);
    let read = Prepared::new(&instrument.errors, 0x4EAD);
    let mut out = Sequenced::default();
    for (source, strand) in strands.iter().enumerate() {
        let (mut rng, drawn) = Drawn::of(source, strand.len(), synthesis, run);
        out.broken += drawn.broken;
        let Some(families) = drawn.families else { continue };
        let half_lives = run.breaks_per_nt * strand.len() as f64 / std::f64::consts::LN_2;
        let mut seen: HashMap<u64, (DnaStrand, ErrorCounts)> = HashMap::new();
        for _ in 0..drawn.reads {
            let (molecule, made_wrong) = seen.entry(families.pick(&mut rng)).or_insert_with(|| {
                let (mut bases, mut counts) = made.copy(strand.bases(), 1.0, &mut rng);
                if rng.gen_f64() < synthesis.gaps {
                    counts.deletions += cut_stretch(&mut bases, &mut rng);
                }
                if half_lives > 0.0 {
                    counts.substitutions += damage(&mut bases, DAMAGE_PER_HALF_LIFE * half_lives, &mut rng);
                }
                (DnaStrand::new(bases), counts)
            });
            let quality = gamma_of_mean_one(instrument.unevenness, &mut rng);
            let (bases, mut errors) = read.copy(molecule.bases(), quality, &mut rng);
            errors.substitutions += made_wrong.substitutions;
            errors.insertions += made_wrong.insertions;
            errors.deletions += made_wrong.deletions;
            let phred = -10.0 * (instrument.errors.total_per_base() * quality).max(1e-4).log10();
            let quality_scores = vec![phred.clamp(2.0, 40.0) as u8; bases.len()];
            let mut found = SynthStrand::new(DnaStrand::new(bases), Some(strand.clone()), quality_scores, out.reads.len() as u64);
            found.error_count = errors;
            found.source = source;
            out.reads.push(found);
        }
    }
    out
}

/// How many of `strands` strands of `len` bases get no read in a run, from what
/// [`sequence`] draws before it makes one. 100,000 take a fraction of a second.
pub fn strands_without_a_read(strands: usize, len: usize, synthesis: &Synthesis, run: Run) -> usize {
    const AT_ONCE: usize = 1_000;
    let parts: Vec<usize> = (0..strands).step_by(AT_ONCE).collect();
    let without = |from: &usize| (*from..strands.min(from + AT_ONCE)).filter(|&source| Drawn::of(source, len, synthesis, run).1.reads == 0).count();
    parallel_map(&parts, without).into_iter().sum()
}

/// What a run makes and takes of one strand.
struct Drawn {
    broken: u64,
    /// `None` if no molecule of it is there.
    families: Option<Families>,
    reads: u64,
}

impl Drawn {
    fn of(source: usize, len: usize, synthesis: &Synthesis, run: Run) -> (StableRng, Self) {
        let mut rng = StableRng::seed_from_u64(run.seed ^ (source as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let amount = synthesis.amounts.draw(&mut rng);
        let whole = (-run.breaks_per_nt * len as f64).exp();
        let molecules = poisson(run.copies * amount * whole, &mut rng);
        let broken = poisson(run.copies * amount * (1.0 - whole), &mut rng);
        if molecules == 0 {
            return (rng, Self { broken, families: None, reads: 0 });
        }
        let families = Families::grow(molecules, &mut rng);
        let bias = (PCR_BIAS * standard_normal(&mut rng) - PCR_BIAS * PCR_BIAS / 2.0).exp();
        // Of the reads, a strand gets its part of all molecules. Where next
        // to none are left the last ones would get every read there is.
        let share = (families.size() / (run.copies * whole) * bias).min(MOST_READS_OVER_USUAL);
        let reads = poisson(run.reads * share, &mut rng);
        (rng, Self { broken, families: Some(families), reads })
    }
}

/// The molecules PCR made of each molecule there was.
struct Families {
    /// Sizes added up, relative to a family that was copied as often as the
    /// average; empty if all are taken as that size.
    up_to: Vec<f64>,
    molecules: u64,
}

impl Families {
    fn grow(molecules: u64, rng: &mut StableRng) -> Self {
        let mut up_to = Vec::new();
        if molecules <= MOST_FAMILIES_DRAWN {
            let usual = (1.0 + PCR_EFFICIENCY).powi(DRAWN_CYCLES as i32);
            let mut sum = 0.0;
            for _ in 0..molecules {
                let mut size = 1u32;
                for _ in 0..DRAWN_CYCLES {
                    size += (0..size).filter(|_| rng.gen_f64() < PCR_EFFICIENCY).count() as u32;
                }
                sum += f64::from(size) / usual;
                up_to.push(sum);
            }
        }
        Self { up_to, molecules }
    }

    fn size(&self) -> f64 {
        self.up_to.last().copied().unwrap_or(self.molecules as f64)
    }

    /// The molecule a read is of.
    fn pick(&self, rng: &mut StableRng) -> u64 {
        if self.up_to.is_empty() {
            return rng.gen_range(0..self.molecules as usize) as u64;
        }
        let at = rng.gen_f64() * self.size();
        (self.up_to.partition_point(|&end| end <= at) as u64).min(self.molecules - 1)
    }
}

/// [`Errors`] with the rate of every context worked out.
struct Prepared<'a> {
    errors: &'a Errors,
    none: bool,
    /// For each context, how much more often than usual a substitution, an
    /// insertion and a deletion happen in it.
    contexts: Vec<[f64; 3]>,
}

impl<'a> Prepared<'a> {
    fn new(errors: &'a Errors, seed: u64) -> Self {
        let mut contexts = Vec::new();
        if errors.hot_spots > 0.0 {
            let mut rng = StableRng::seed_from_u64(seed);
            contexts = (0..1usize << (2 * CONTEXT)).map(|_| [0; 3].map(|_| (errors.hot_spots * standard_normal(&mut rng)).exp())).collect();
            for kind in 0..3 {
                let mean = contexts.iter().map(|c| c[kind]).sum::<f64>() / contexts.len() as f64;
                contexts.iter_mut().for_each(|c| c[kind] /= mean);
            }
        }
        Self { errors, none: errors.are_none(), contexts }
    }

    /// A copy of `original` with errors, each `scale` times as likely as
    /// usual.
    fn copy(&self, original: &[Nucleotide], scale: f64, rng: &mut StableRng) -> (Vec<Nucleotide>, ErrorCounts) {
        let mut counts = ErrorCounts::default();
        if self.none {
            return (original.to_vec(), counts);
        }
        let f = &self.errors.features;
        let runs = MeasuredFeatures::run_lengths(original);
        let last = original.len().saturating_sub(1).max(1) as f64;
        let mut bases = Vec::with_capacity(original.len() + 4);
        let context_of = |at: usize| {
            (0..CONTEXT).fold(0usize, |key, i| {
                let base = (at + i).checked_sub(CONTEXT / 2).and_then(|p| original.get(p));
                key << 2 | base.map_or(0, |b| usize::from(b.to_bits()))
            })
        };
        for (at, &base) in original.iter().enumerate() {
            let along = at as f64 / last;
            let run = runs[at].clamp(1, 6) - 1;
            let here = if self.contexts.is_empty() { [1.0; 3] } else { self.contexts[context_of(at)] };
            let row = &f.substitution[MeasuredFeatures::base_index(base)];
            let first = if at == 0 { f.first_base_sub_factor } else { 1.0 };
            let substitution_scale = scale * here[0] * first * MeasuredFeatures::ramp(f.sub_ramp, along);
            let substitution = (row.iter().sum::<f64>() * substitution_scale).min(MOST_ERRORS_AT_A_PLACE);
            let insertion = (self.errors.insertion * scale * here[1] * MeasuredFeatures::ramp(f.ins_ramp, along) * f.homopolymer_ins[run]).min(MOST_ERRORS_AT_A_PLACE);
            let deletion = (self.errors.deletion * scale * here[2] * MeasuredFeatures::ramp(f.del_ramp, along) * f.homopolymer_del[run]).min(MOST_ERRORS_AT_A_PLACE);

            let mut draw = rng.gen_f64();
            if draw < deletion {
                counts.deletions += 1;
                continue;
            }
            draw -= deletion;
            if draw < substitution {
                counts.substitutions += 1;
                bases.push(chosen(row, draw / substitution, base));
                continue;
            }
            bases.push(base);
            if draw - substitution < insertion {
                counts.insertions += 1;
                let repeats = rng.gen_f64() < self.errors.repeats;
                bases.push(if repeats { base } else { Nucleotide::ALL[rng.gen_range(0..4)] });
            }
        }
        (bases, counts)
    }
}

/// The base a substitution puts for `base`, with `draw` in [0, 1) picking
/// among them in proportion to their rates.
fn chosen(rates: &[f64; 4], draw: f64, base: Nucleotide) -> Nucleotide {
    let mut left = draw * rates.iter().sum::<f64>();
    let mut last = base;
    for (&other, &rate) in Nucleotide::ALL.iter().zip(rates).filter(|(_, rate)| **rate > 0.0) {
        last = other;
        if left < rate {
            break;
        }
        left -= rate;
    }
    last
}

/// Takes a stretch of 5% to half of a strand out of it, away from the ends,
/// where the primers have to bind. Returns its length.
fn cut_stretch(bases: &mut Vec<Nucleotide>, rng: &mut StableRng) -> usize {
    let length = bases.len();
    let end = 20.min(length / 4);
    let cut = ((length as f64 * rng.gen_f64_range(0.05..0.5)) as usize).clamp(1, (length - 2 * end).max(1));
    if length < 2 * end + cut + 1 {
        return 0;
    }
    let from = rng.gen_range(end..length - end - cut + 1);
    bases.drain(from..from + cut);
    cut
}

/// Damages bases as storage does, `rate` of them: of the substitutions 77%
/// are C to T or G to A, 7% C to A or G to T, 6% C to G or G to C (Gimpel et
/// al. 2023), and the rest are taken as any at A and T.
fn damage(bases: &mut [Nucleotide], rate: f64, rng: &mut StableRng) -> usize {
    use Nucleotide::{A, C, G, T};
    let mut hit = 0;
    for base in bases {
        // C and G are about half of all bases, so each takes twice its part.
        let to = match *base {
            C => [(T, 0.77), (A, 0.07), (G, 0.06)],
            G => [(A, 0.77), (T, 0.07), (C, 0.06)],
            A => [(G, 0.10 / 3.0), (T, 0.10 / 3.0), (C, 0.10 / 3.0)],
            T => [(C, 0.10 / 3.0), (A, 0.10 / 3.0), (G, 0.10 / 3.0)],
        };
        let mut draw = rng.gen_f64();
        for (other, part) in to {
            let chance = 2.0 * rate * part;
            if draw < chance {
                *base = other;
                hit += 1;
                break;
            }
            draw -= chance;
        }
    }
    hit
}

// ---------------------------------------------------------------------------
// Draws
// ---------------------------------------------------------------------------

/// One draw from a standard normal distribution (Box-Muller).
pub(crate) fn standard_normal(rng: &mut StableRng) -> f64 {
    let u1: f64 = rng.gen_f64().max(f64::MIN_POSITIVE);
    let u2: f64 = rng.gen_f64();
    (-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).cos()
}

/// One draw from a Poisson distribution. Past 1,000 it is a rounded normal,
/// whose skew nothing here could tell.
fn poisson(mean: f64, rng: &mut StableRng) -> u64 {
    if mean <= 0.0 || mean.is_nan() {
        return 0;
    }
    if mean > 1_000.0 {
        return (mean + mean.sqrt() * standard_normal(rng)).round().max(0.0) as u64;
    }
    // Draws add up: parts of at most 16 keep the first term far from zero.
    let parts = (mean / 16.0).ceil();
    let each = mean / parts;
    (0..parts as u64)
        .map(|_| {
            let mut left = rng.gen_f64();
            let (mut n, mut chance) = (0u64, (-each).exp());
            while left >= chance && n < 200 {
                left -= chance;
                n += 1;
                chance *= each / n as f64;
            }
            n
        })
        .sum()
}

/// One draw from a gamma distribution with mean 1 and the given variance
/// (Marsaglia and Tsang 2000); 1 if the variance is 0.
fn gamma_of_mean_one(variance: f64, rng: &mut StableRng) -> f64 {
    if variance <= 0.0 {
        return 1.0;
    }
    let shape = 1.0 / variance;
    // Below shape 1, a draw of shape + 1 times a power of a uniform.
    let boost = if shape < 1.0 { rng.gen_f64().max(f64::MIN_POSITIVE).powf(variance) } else { 1.0 };
    let d = if shape < 1.0 { shape + 1.0 } else { shape } - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let x = standard_normal(rng);
        let v = (1.0 + c * x).powi(3);
        let u = rng.gen_f64().max(f64::MIN_POSITIVE);
        if v > 0.0 && u.ln() < 0.5 * x * x + d - d * v + d * v.ln() {
            return d * v * boost * variance;
        }
    }
}
