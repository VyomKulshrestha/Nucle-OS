//! Primers found in reads as a sequencer gives them.
//!
//! [`PrimerPair::untag_strand`] expects a strand that starts and ends with
//! its primers. A read may come from either of a molecule's two strands, so
//! half of them are reverse complements, and it carries the sequencing
//! adapters, which put any number of bases outside the primers. So a read is
//! searched along its whole length and in both directions.
//!
//! Two more things happen to nanopore reads. Many end inside the last primer
//! or have it too full of errors to be found: where the strands' length is
//! known, one good primer and that length say where the strand is
//! ([`PrimerSearch::of_lengths`]). And some are two molecules read as one,
//! so all the strands in a read are looked for.
//!
//! The search counts substitutions, insertions and deletions with Myers'
//! bit-vector algorithm (G. Myers, "A fast bit-vector algorithm for
//! approximate string matching based on dynamic programming", J. ACM 46(3),
//! 1999): a few machine instructions for each base of the read.

use crate::primer::{edit_distance, PrimerPair, MAX_PRIMER_ERROR_FRACTION};
use nucle_codec::base::{DnaStrand, Nucleotide};
use std::collections::{HashMap, HashSet};

/// Bases looked at from the start of a read. Strands are a few hundred
/// bases long; a read past this is something else, and searching it whole
/// would take as long as it is.
pub const MAX_READ_BASES: usize = 4_000;

/// Pairs a read is searched for at most: those it has most [`SEED`]s of.
const MOST_PAIRS: usize = 64;

/// Seeds a pair has to share with a read when there are more pairs than
/// that. A primer with an error in the middle still has 3 or more; bases at
/// random share one with many pairs, and seldom more with any.
const SEEDS_OF_MANY: u16 = 3;

/// Looking up the seeds of a read takes longer than searching it for this
/// many pairs.
const FEW_PAIRS: usize = 4;

/// Exact bases that single out the pairs worth searching for.
const SEED: usize = 8;

/// Strands looked for in one read, and places of one primer in it.
const MAX_STRANDS: usize = 16;

/// Edits a primer may have to place a strand without the other one.
const LONE_PRIMER_ERRORS: usize = 2;

/// Fewer bases than this next to a lone primer are no strand.
const LEAST_LONE_BASES: usize = 40;

/// The longest primer the bit vectors hold.
const MAX_PRIMER_BASES: usize = 64;

/// Where a primer ends or starts in a read, and the edits it has there.
type Place = (usize, usize);

/// A primer to search for, as a bit mask of its places for each base.
#[derive(Debug, Clone)]
struct Pattern {
    places: [u64; 4],
    len: usize,
    max_errors: usize,
}

impl Pattern {
    fn new(bases: impl Iterator<Item = Nucleotide>) -> Self {
        Self::within(bases, None)
    }

    /// To be found with up to `errors` edits, or as many as a primer may
    /// have.
    fn within(bases: impl Iterator<Item = Nucleotide>, errors: Option<usize>) -> Self {
        let (mut places, mut len) = ([0u64; 4], 0);
        for base in bases.take(MAX_PRIMER_BASES) {
            places[usize::from(base.to_bits())] |= 1 << len;
            len += 1;
        }
        Self { places, len, max_errors: errors.unwrap_or((len as f64 * MAX_PRIMER_ERROR_FRACTION).ceil() as usize) }
    }

    /// Where each occurrence in `text` ends and how many edits it is away.
    /// Ends closer together than half the primer are one occurrence, which
    /// is the best of them, or the first of equally good ones.
    fn find(&self, text: impl Iterator<Item = Nucleotide>) -> Vec<Place> {
        let mut found: Vec<Place> = Vec::new();
        if self.len == 0 {
            return found;
        }
        let last = 1u64 << (self.len - 1);
        let (mut plus, mut minus, mut errors) = (u64::MAX, 0u64, self.len);
        let mut previous = 0;
        for (i, base) in text.enumerate() {
            let here = self.places[usize::from(base.to_bits())];
            let vertical = here | minus;
            let horizontal = ((here & plus).wrapping_add(plus) ^ plus) | here;
            let mut up = minus | !(horizontal | plus);
            let mut down = plus & horizontal;
            errors = errors + usize::from(up & last != 0) - usize::from(down & last != 0);
            up <<= 1;
            down <<= 1;
            plus = down | !(vertical | up);
            minus = up & vertical;
            if errors <= self.max_errors {
                match found.last_mut() {
                    Some(best) if i + 1 - previous <= self.len / 2 => {
                        if errors < best.1 {
                            *best = (i + 1, errors);
                        }
                    }
                    _ => found.push((i + 1, errors)),
                }
                previous = i + 1;
            }
        }
        if found.len() > MAX_STRANDS {
            found.sort_by_key(|&(_, errors)| errors);
            found.truncate(MAX_STRANDS);
        }
        found
    }
}

/// Bases that strands of a kind start with, to look for in reads.
#[derive(Debug, Clone)]
pub struct Motif(Pattern);

impl Motif {
    /// Of up to 64 bases, with `errors` edits at most.
    pub fn new(bases: &DnaStrand, errors: usize) -> Self {
        Self(Pattern::within(bases.bases().iter().copied(), Some(errors)))
    }

    /// Where it starts in `bases`, give or take the edits it has there, and
    /// how many those are, for each place it is found.
    pub fn starts(&self, bases: &[Nucleotide]) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.0.find(bases[..bases.len().min(MAX_READ_BASES)].iter().copied()).into_iter().map(|(end, errors)| (end.saturating_sub(self.0.len), errors))
    }
}

/// Both of a pair's sites as they lie on a tagged strand.
#[derive(Debug, Clone)]
struct Sites {
    /// The forward primer.
    head: Pattern,
    /// The reverse primer's complement, back to front, so that a search
    /// from the read's end finds where it starts.
    tail: Pattern,
    /// The bases of both, in the order they are met on the way out of the
    /// strand.
    outward: [Vec<Nucleotide>; 2],
}

/// Where a strand may lie in a read, on the read's own direction.
#[derive(Debug, Clone)]
struct Candidate {
    from: usize,
    to: usize,
    /// Edits in the primers it was found by.
    errors: usize,
    /// How far its length is off, if the length is known.
    off: usize,
    turned: bool,
    pair: usize,
    certain: bool,
}

impl Sites {
    fn new(pair: &PrimerPair) -> Self {
        let head = pair.forward.bases();
        let tail = pair.reverse.reverse_complement().bases().to_vec();
        Self {
            head: Pattern::new(head.iter().copied()),
            tail: Pattern::new(tail.iter().rev().copied()),
            outward: [head.iter().rev().copied().collect(), tail],
        }
    }

    /// Ends of the forward primer in `read`, and starts of the other site,
    /// each with its edits.
    fn places(&self, read: &[Nucleotide]) -> (Vec<Place>, Vec<Place>) {
        let heads = self.head.find(read.iter().copied());
        let tails = self.tail.find(read.iter().rev().copied());
        (heads, tails.into_iter().map(|(end, errors)| (read.len() - end, errors)).collect())
    }
}

/// How far a strand's length in a read may be from the one it was written
/// with.
fn slack(len: usize) -> usize {
    2 + len / 16
}

/// How long the strand is that `bases` start with, if it was written with
/// `len` bases and its primer, `site`, came next. That primer has too many
/// errors to be found on its own, or the read ends inside it, or before.
fn strand_before(site: &[Nucleotide], bases: &[Nucleotide], len: usize) -> Option<usize> {
    /// Primer bases that say more about where it starts than the length.
    const ENOUGH: usize = 8;
    let ends = len.saturating_sub(slack(len))..=(len + slack(len)).min(bases.len());
    let fit = |end: usize| {
        let there = &bases[end..bases.len().min(end + site.len())];
        let errors = edit_distance(there, &site[..there.len()]);
        // Bases that agree count for it and edits against it, as many more
        // as it takes for bases at random to come out below nothing.
        let score = 2 * there.len() as i64 - 5 * errors as i64;
        (there.len() < ENOUGH || score >= 0).then_some((score - end.abs_diff(len) as i64, end))
    };
    ends.filter_map(fit).max_by_key(|&(score, end)| (score, std::cmp::Reverse(end.abs_diff(len)))).map(|(_, end)| end)
}

/// A read's strand, found by a pair's primers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
    /// Which of the pairs searched for.
    pub pair: usize,
    /// The bases between the primers, in the direction the strand was
    /// written, whichever the read had.
    pub strand: DnaStrand,
    /// Whether both primers were found. By one alone, a strand of another
    /// pair can be taken for this one's now and then.
    pub certain: bool,
    /// Whether the read ran the other way.
    pub turned: bool,
    /// Bases of the read before the strand and after it, primers included.
    pub around: (usize, usize),
}

/// Primer pairs to look for in reads.
#[derive(Debug, Clone)]
pub struct PrimerSearch {
    sites: Vec<Sites>,
    /// Pairs with each run of [`SEED`] bases in either site, by the run.
    seeds: Vec<Vec<u32>>,
    lengths: Lengths,
}

/// What is known of the length of the strands between the primers.
#[derive(Debug, Clone)]
enum Lengths {
    Unknown,
    /// That what lies behind one primer is worth having, up to the end of
    /// the read or the next strand.
    Open,
    OfPairs(Vec<Vec<usize>>),
}

impl PrimerSearch {
    pub fn new<'a>(pairs: impl IntoIterator<Item = &'a PrimerPair>) -> Self {
        let (mut sites, mut seeds) = (Vec::new(), vec![Vec::new(); 1 << (2 * SEED)]);
        for (i, pair) in pairs.into_iter().enumerate() {
            sites.push(Sites::new(pair));
            for site in [&pair.forward, &pair.reverse.reverse_complement()] {
                for seed in seeds_of(site.bases()) {
                    let with_it: &mut Vec<u32> = &mut seeds[seed as usize];
                    if with_it.last() != Some(&(i as u32)) {
                        with_it.push(i as u32);
                    }
                }
            }
        }
        Self { sites, seeds, lengths: Lengths::Unknown }
    }

    /// The search for strands of these lengths, in the order of the pairs:
    /// one good primer is enough where the length agrees.
    pub fn of_lengths(mut self, mut lengths: Vec<Vec<usize>>) -> Self {
        lengths.resize(self.sites.len(), Vec::new());
        for lengths in &mut lengths {
            lengths.sort_unstable();
            lengths.dedup();
        }
        self.lengths = Lengths::OfPairs(lengths);
        self
    }

    /// The search for strands that are looked into again: one good primer
    /// is enough, and everything behind it is given.
    pub fn of_any_length(mut self) -> Self {
        self.lengths = Lengths::Open;
        self
    }

    /// The strands in `read`, in their order there, and the pairs whose
    /// primers they were found by. Where two could be taken for the same
    /// bases, it is the one with fewer edits in its primers.
    pub fn locate(&self, read: &DnaStrand) -> Vec<Located> {
        let forward = &read.bases()[..read.len().min(MAX_READ_BASES)];
        let backward: Vec<Nucleotide> = forward.iter().rev().map(|b| b.complement()).collect();
        let directions = [forward, &backward[..]];
        let every = || -> Vec<(usize, usize)> { (0..self.sites.len()).flat_map(|pair| [(0, pair), (1, pair)]).collect() };
        let mut found = if self.sites.len() <= FEW_PAIRS { self.strands(&directions, &every()) } else { self.by_seeds(&directions) };
        found.sort_by_key(|strand| strand.from);
        let n = forward.len();
        found
            .into_iter()
            .map(|c| {
                let (from, to) = if c.turned { (n - c.to, n - c.from) } else { (c.from, c.to) };
                let strand = DnaStrand::new(directions[usize::from(c.turned)][from..to].to_vec());
                Located { pair: c.pair, strand, certain: c.certain, turned: c.turned, around: (from, n - to) }
            })
            .collect()
    }

    /// [`Self::strands`] of the pairs with most bases in common with a read.
    fn by_seeds(&self, directions: &[&[Nucleotide]; 2]) -> Vec<Candidate> {
        // Seeds each pair shares with the read, per direction.
        let pairs = self.sites.len();
        let mut shared = vec![0u16; 2 * pairs];
        let least = if pairs > MOST_PAIRS { SEEDS_OF_MANY } else { 1 };
        let mut hinted: Vec<usize> = Vec::new();
        for (direction, bases) in directions.iter().enumerate() {
            for &pair in seeds_of(bases).flat_map(|seed| &self.seeds[seed as usize]) {
                let at = direction * pairs + pair as usize;
                shared[at] = shared[at].saturating_add(1);
                if shared[at] == least {
                    hinted.push(at);
                }
            }
        }
        hinted.sort_unstable_by_key(|&at| (std::cmp::Reverse(shared[at]), at));
        hinted.truncate(MOST_PAIRS);
        let hinted: Vec<(usize, usize)> = hinted.into_iter().map(|at| (at / pairs, at % pairs)).collect();
        self.strands(directions, &hinted)
    }

    /// The strands these pairs have in a read, given in both directions,
    /// that do not overlap.
    fn strands(&self, directions: &[&[Nucleotide]; 2], pairs: &[(usize, usize)]) -> Vec<Candidate> {
        let n = directions[0].len();
        let placed = |direction: usize, pair: usize, (from, to): (usize, usize), errors: usize, certain: bool| {
            let off = match &self.lengths {
                Lengths::OfPairs(lengths) => lengths[pair].iter().map(|&len| len.abs_diff(to - from).saturating_sub(slack(len))).min().unwrap_or(0),
                _ => 0,
            };
            let (from, to) = if direction == 1 { (n - to, n - from) } else { (from, to) };
            Candidate { from, to, errors, off, turned: direction == 1, pair, certain }
        };
        let places: Vec<_> = pairs.iter().map(|&(direction, pair)| (direction, pair, self.sites[pair].places(directions[direction]))).collect();

        let mut both: Vec<Candidate> = Vec::new();
        for (direction, pair, (heads, tails)) in &places {
            for &(head, head_errors) in heads {
                for &(tail, tail_errors) in tails.iter().filter(|&&(tail, _)| tail > head) {
                    // From one strand into the next, if one ends and another
                    // starts in between.
                    let two = tails.iter().any(|&(end, _)| end > head && heads.iter().any(|&(start, _)| end < start && start < tail));
                    if !two {
                        both.push(placed(*direction, *pair, (head, tail), head_errors + tail_errors, true));
                    }
                }
            }
        }
        both.sort_by_key(|c| (c.off > 0, c.errors, c.off, c.to - c.from, c.turned, c.pair));
        let mut chosen: Vec<Candidate> = Vec::new();
        let free = |chosen: &[Candidate], c: &Candidate| chosen.len() < MAX_STRANDS && chosen.iter().all(|other| c.to <= other.from || other.to <= c.from);
        for c in both {
            if free(&chosen, &c) {
                chosen.push(c);
            }
        }
        if matches!(self.lengths, Lengths::Unknown) {
            return chosen;
        }

        let mut lone: Vec<Candidate> = Vec::new();
        for (direction, pair, (heads, tails)) in &places {
            let bases = directions[*direction];
            // The other strands with their primers, as this direction has
            // them.
            let taken: Vec<(usize, usize)> = chosen
                .iter()
                .map(|c| {
                    let sites = &self.sites[c.pair];
                    let (before, after) = if c.turned { (sites.tail.len, sites.head.len) } else { (sites.head.len, sites.tail.len) };
                    let (from, to) = (c.from.saturating_sub(before), (c.to + after).min(n));
                    if *direction == 1 { (n - to, n - from) } else { (from, to) }
                })
                .collect();
            let good = |places: &[Place]| -> Vec<Place> {
                let own = |at: usize| taken.iter().any(|&(from, to)| from < at && at < to);
                places.iter().copied().filter(|&(at, errors)| errors <= LONE_PRIMER_ERRORS && !own(at)).collect()
            };
            let lengths = |rest: &[Nucleotide], site: &[Nucleotide]| -> Vec<usize> {
                match &self.lengths {
                    Lengths::OfPairs(lengths) => lengths[*pair].iter().filter_map(|&len| strand_before(site, rest, len)).collect(),
                    _ => vec![rest.len()],
                }
            };
            for (head, errors) in good(heads) {
                let end = taken.iter().map(|&(from, _)| from).filter(|&from| from >= head).min().unwrap_or(n);
                for len in lengths(&bases[head..end], &self.sites[*pair].outward[1]) {
                    lone.push(placed(*direction, *pair, (head, head + len), errors, false));
                }
            }
            for (tail, errors) in good(tails) {
                let start = taken.iter().map(|&(_, to)| to).filter(|&to| to <= tail).max().unwrap_or(0);
                let rest: Vec<Nucleotide> = bases[start..tail].iter().rev().copied().collect();
                for len in lengths(&rest, &self.sites[*pair].outward[0]) {
                    lone.push(placed(*direction, *pair, (tail - len, tail), errors, false));
                }
            }
        }
        lone.retain(|c| c.to - c.from >= LEAST_LONE_BASES);
        lone.sort_by_key(|c| (c.errors, c.off, c.to - c.from, c.turned, c.pair));
        for (i, c) in lone.iter().enumerate() {
            // As good a primer of another pair next to the same bases: no
            // telling whose they are.
            let disputed = lone.iter().enumerate().any(|(j, other)| j != i && other.pair != c.pair && other.errors <= c.errors && other.from < c.to && c.from < other.to);
            if !disputed && free(&chosen, c) {
                chosen.push(c.clone());
            }
        }
        chosen
    }
}

/// Every run of [`SEED`] bases, as a number.
fn seeds_of(bases: &[Nucleotide]) -> impl Iterator<Item = u32> + '_ {
    runs_of(bases, SEED)
}

/// Every run of `len` bases, up to 16, as a number.
fn runs_of(bases: &[Nucleotide], len: usize) -> impl Iterator<Item = u32> + '_ {
    bases.windows(len).map(|w| w.iter().fold(0, |run, b| run << 2 | u32::from(b.to_bits())))
}

/// Reads made comparable with the strands they were sequenced from.
#[derive(Debug, Clone, Default)]
pub struct AsWritten {
    pub reads: Vec<DnaStrand>,
    /// Reads that ran the other way and were turned round.
    pub turned: usize,
    /// Reads that had bases outside the strand, which were cut off, or a
    /// primer missing, which was put back.
    pub cut: usize,
}

/// Reads as they would be had the sequencer read each strand from its first
/// base to its last: turned round where they ran the other way, and cut to
/// what lies between the primers, which makes two reads of one that holds
/// two strands.
///
/// `references` are the strands that were ordered. Of them this uses the
/// ends, where two or more share both, which makes those primers, and the
/// lengths between; and for a read without primers, which of its two
/// directions has more in common with them. A read that needs none of this
/// is left exactly as it is.
pub fn as_written(reads: &[DnaStrand], references: &[DnaStrand]) -> AsWritten {
    const PRIMER: usize = crate::primer::DEFAULT_PRIMER_LENGTH;
    const RUN: usize = 12;
    /// Bases a read may start or end off its strand without being cut.
    const SLACK: usize = 3;
    let mut seen = HashSet::new();
    let distinct: Vec<&[Nucleotide]> = references.iter().map(DnaStrand::bases).filter(|bases| seen.insert(*bases)).collect();
    // Strands by both their ends, with their lengths between them.
    let mut ends: HashMap<(&[Nucleotide], &[Nucleotide]), Vec<usize>> = HashMap::new();
    for bases in distinct.iter().filter(|bases| bases.len() > 2 * PRIMER) {
        ends.entry((&bases[..PRIMER], &bases[bases.len() - PRIMER..])).or_default().push(bases.len() - 2 * PRIMER);
    }
    let mut ends: Vec<_> = ends.into_iter().filter(|(_, strands)| strands.len() > 1).collect();
    ends.sort_by_key(|&((head, tail), _)| [head, tail].map(|site| site.iter().map(|b| b.to_bits()).collect::<Vec<u8>>()));
    let (primers, lengths): (Vec<PrimerPair>, Vec<Vec<usize>>) = ends
        .into_iter()
        .map(|((head, tail), lengths)| (PrimerPair::new("", DnaStrand::new(head.to_vec()), DnaStrand::new(tail.to_vec()).reverse_complement()), lengths))
        .unzip();
    let search = PrimerSearch::new(&primers).of_lengths(lengths);
    let known: HashSet<u32> = distinct.iter().flat_map(|bases| runs_of(bases, RUN)).collect();
    let in_common = |read: &DnaStrand| runs_of(&read.bases()[..read.len().min(MAX_READ_BASES)], RUN).filter(|run| known.contains(run)).count();

    let mut out = AsWritten::default();
    for read in reads {
        let found = search.locate(read);
        if !found.is_empty() {
            out.turned += usize::from(found.iter().any(|strand| strand.turned));
            let whole = |f: &Located| f.certain && f.around.0 <= PRIMER + SLACK && f.around.1 <= PRIMER + SLACK && read.len() <= MAX_READ_BASES;
            if let [strand] = &found[..] {
                if whole(strand) {
                    out.reads.push(if strand.turned { read.reverse_complement() } else { read.clone() });
                    continue;
                }
            }
            out.cut += 1;
            out.reads.extend(found.into_iter().map(|strand| primers[strand.pair].tag_strand(&strand.strand)));
            continue;
        }
        let other = read.reverse_complement();
        let turned = in_common(&other) > in_common(read);
        out.turned += usize::from(turned);
        out.reads.push(if turned { other } else { read.clone() });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::primer::PrimerLibrary;
    use nucle_codec::stable_rng::StableRng;

    fn random(rng: &mut StableRng, len: usize) -> Vec<Nucleotide> {
        (0..len).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect()
    }

    fn with_edits(rng: &mut StableRng, bases: &[Nucleotide], edits: usize) -> Vec<Nucleotide> {
        let mut bases = bases.to_vec();
        for _ in 0..edits {
            let at = rng.gen_range(0..bases.len());
            match rng.gen_range(0..3) {
                0 => bases[at] = Nucleotide::ALL[rng.gen_range(0..4)],
                1 => bases.insert(at, Nucleotide::ALL[rng.gen_range(0..4)]),
                _ => drop(bases.remove(at)),
            }
        }
        bases
    }

    /// The textbook table: fewest edits over all stretches of the text, and
    /// the first place such a stretch ends.
    fn slow_find(pattern: &[Nucleotide], text: &[Nucleotide]) -> (usize, usize) {
        let mut column: Vec<usize> = (0..=pattern.len()).collect();
        let mut best = (0, pattern.len());
        for (j, &t) in text.iter().enumerate() {
            let mut diagonal = column[0];
            for i in 1..=pattern.len() {
                let above = column[i];
                column[i] = (diagonal + usize::from(pattern[i - 1] != t)).min(above + 1).min(column[i - 1] + 1);
                diagonal = above;
            }
            if column[pattern.len()] < best.1 {
                best = (j + 1, column[pattern.len()]);
            }
        }
        best
    }

    #[test]
    fn the_bit_vectors_find_what_the_table_does() {
        let mut rng = StableRng::seed_from_u64(1);
        let mut found = 0;
        for case in 0..600 {
            let len = [20, 20, 1, 7, 33, 64][case % 6];
            let pattern = random(&mut rng, len);
            let mut text = random(&mut rng, 80);
            let edits = rng.gen_range(0..len / 4 + 1);
            text.extend(with_edits(&mut rng, &pattern, edits));
            text.extend(random(&mut rng, 40));
            let searched = Pattern::new(pattern.iter().copied());
            let (end, errors) = slow_find(&pattern, &text);
            let expected = (errors <= searched.max_errors).then_some((end, errors));
            // A primer of one base is nearly everywhere.
            let places = searched.find(text.iter().copied());
            assert_eq!(places.iter().copied().min_by_key(|&(end, errors)| (errors, end)), expected);
            found += usize::from(expected.is_some());
        }
        assert!(found > 300, "{found}");
    }

    #[test]
    fn a_strand_is_found_in_either_direction_behind_any_adapters() {
        let library = PrimerLibrary::generate(200, 20, 42);
        let mut rng = StableRng::seed_from_u64(2);
        for count in [3, 200] {
            let search = PrimerSearch::new(&library.primers[..count]);
            for case in 0..400 {
                let pair = rng.gen_range(0..count);
                let strand = DnaStrand::new(random(&mut rng, 152));
                let tagged = library.primers[pair].tag_strand(&strand);
                let before = rng.gen_range(0..70);
                let mut read = random(&mut rng, before);
                read.extend(tagged.bases());
                let after = rng.gen_range(0..70);
                read.extend(random(&mut rng, after));
                let mut read = DnaStrand::new(read);
                if case % 2 == 1 {
                    read = read.reverse_complement();
                }
                let found = search.locate(&read).pop().unwrap();
                assert_eq!((found.pair, found.strand, found.turned), (pair, strand, case % 2 == 1), "case {case} of {count} pairs");
                assert_eq!(found.around, (before + 20, after + 20));
            }
            assert_eq!(search.locate(&DnaStrand::new(random(&mut rng, 230))), []);
            assert_eq!(search.locate(&DnaStrand::new(Vec::new())), []);
        }
    }

    #[test]
    fn primers_with_errors_are_found_and_their_edges_kept() {
        let library = PrimerLibrary::generate(40, 20, 42);
        let search = PrimerSearch::new(&library.primers);
        let mut rng = StableRng::seed_from_u64(3);
        let (mut right_pair, mut exact) = (0, 0);
        for case in 0..500 {
            let pair = &library.primers[case % 40];
            let strand = DnaStrand::new(random(&mut rng, 150));
            let mut read = random(&mut rng, 30);
            read.extend(with_edits(&mut rng, pair.forward.bases(), 2));
            read.extend(strand.bases());
            read.extend(with_edits(&mut rng, pair.reverse.reverse_complement().bases(), 2));
            read.extend(random(&mut rng, 30));
            let found = search.locate(&DnaStrand::new(read)).pop();
            right_pair += usize::from(found.as_ref().is_some_and(|f| f.pair == case % 40));
            exact += usize::from(found.is_some_and(|f| f.strand == strand));
        }
        assert!(right_pair >= 498 && exact >= 350, "{right_pair} and {exact} of 500");
    }

    /// Reads that end inside the last primer or a few bases before it, or
    /// begin inside the first, or have one too full of errors.
    #[test]
    fn one_good_primer_and_the_length_place_a_strand() {
        let library = PrimerLibrary::generate(100, 20, 42);
        let mut rng = StableRng::seed_from_u64(7);
        let search = PrimerSearch::new(&library.primers);
        let informed = search.clone().of_lengths(vec![vec![152, 164]; 100]);
        let (mut found, mut near, mut wrong) = (0, 0, 0);
        for case in 0..600 {
            let pair = rng.gen_range(0..100);
            let strand = random(&mut rng, 152);
            let tail = library.primers[pair].reverse.reverse_complement();
            let mut read = random(&mut rng, 25);
            read.extend(library.primers[pair].forward.bases());
            read.extend(&strand);
            match case % 3 {
                0 => read.extend(&tail.bases()[..case / 3 % 15]),
                1 => read.extend(with_edits(&mut rng, tail.bases(), 8)),
                _ => drop(read.drain(read.len() - 1 - case / 3 % 4..)),
            }
            // From either end of the strand, and in either direction.
            let read = DnaStrand::new(if case % 2 == 0 { read } else { read.iter().rev().map(|b| b.complement()).collect() });
            let located = informed.locate(&read);
            if case % 3 != 1 {
                assert_eq!(search.locate(&read), []);
            }
            if let [one] = &located[..] {
                found += usize::from(one.pair == pair);
                wrong += usize::from(one.pair != pair);
                near += usize::from(edit_distance(one.strand.bases(), &strand) <= 5);
            }
        }
        assert!(found >= 590 && near >= 580 && wrong == 0, "{found} {near} {wrong} of 600");
    }

    #[test]
    fn both_strands_of_a_joined_read_are_found() {
        let library = PrimerLibrary::generate(100, 20, 42);
        let mut rng = StableRng::seed_from_u64(8);
        let search = PrimerSearch::new(&library.primers);
        for case in 0..200 {
            // Of one file or of two, the second as often turned round, with
            // some bases between them or none.
            let pairs = [case % 100, if case % 2 == 0 { case % 100 } else { (case + 7) % 100 }];
            let strands = [DnaStrand::new(random(&mut rng, 152)), DnaStrand::new(random(&mut rng, 152))];
            let [first, second] = [0, 1].map(|i| library.primers[pairs[i]].tag_strand(&strands[i]));
            let second = if case % 4 < 2 { second } else { second.reverse_complement() };
            let between = random(&mut rng, case % 40);
            let read = DnaStrand::new([first.bases(), &between, second.bases()].concat());
            let found = search.locate(&read);
            let expected: Vec<(usize, &DnaStrand)> = pairs.into_iter().zip(&strands).collect();
            assert_eq!(found.iter().map(|f| (f.pair, &f.strand)).collect::<Vec<_>>(), expected, "case {case}");
            assert!(found.iter().all(|f| f.certain));

            // The first without its last primer, and the second whole.
            let read = DnaStrand::new([&first.bases()[..first.len() - 15], second.bases()].concat());
            let found = search.clone().of_lengths(vec![vec![152]; 100]).locate(&read);
            assert_eq!(found.iter().map(|f| f.pair).collect::<Vec<_>>(), pairs, "case {case}");
            assert!(found.iter().zip(&strands).all(|(f, strand)| edit_distance(f.strand.bases(), strand.bases()) <= 5), "case {case}");
        }
    }

    #[test]
    fn reads_are_made_as_the_strands_were_written() {
        let library = PrimerLibrary::generate(2, 20, 42);
        let mut rng = StableRng::seed_from_u64(6);
        let tagged: Vec<DnaStrand> = (0..6).map(|i| library.primers[i % 2].tag_strand(&DnaStrand::new(random(&mut rng, 100 + i)))).collect();
        let bare: Vec<DnaStrand> = (0..4).map(|_| DnaStrand::new(random(&mut rng, 110))).collect();
        let references = [&tagged[..], &bare].concat();

        // As written, errors and all: nothing to do.
        let mut noisy = tagged[3].bases().to_vec();
        noisy.remove(1);
        noisy.remove(60);
        let kept = [&references[..], &[DnaStrand::new(noisy), DnaStrand::new(random(&mut rng, 90))]].concat();
        let same = as_written(&kept, &references);
        assert_eq!((same.reads, same.turned, same.cut), (kept, 0, 0));

        // Behind adapters and turned round. Strands without primers show
        // which way they run and not where they end.
        let sequenced: Vec<DnaStrand> = references
            .iter()
            .map(|s| DnaStrand::new([&random(&mut rng, 33)[..], s.bases(), &random(&mut rng, 17)].concat()).reverse_complement())
            .collect();
        let found = as_written(&sequenced, &references);
        assert_eq!((&found.reads[..6], found.turned, found.cut), (&tagged[..], 10, 6));
        assert!(found.reads[6..].iter().zip(&bare).all(|(read, strand)| read.bases()[33..143] == *strand.bases()));
        assert_eq!(as_written(&bare, &[]).reads, bare);
    }

    #[test]
    fn a_long_read_is_searched_only_so_far() {
        let library = PrimerLibrary::generate(1, 20, 42);
        let search = PrimerSearch::new(&library.primers);
        let mut rng = StableRng::seed_from_u64(4);
        let strand = DnaStrand::new(random(&mut rng, 150));
        let tagged = library.primers[0].tag_strand(&strand);
        for (before, found) in [(MAX_READ_BASES - 190, true), (MAX_READ_BASES, false)] {
            let mut read = random(&mut rng, before);
            read.extend(tagged.bases());
            read.extend(random(&mut rng, 1_000_000));
            assert_eq!(search.locate(&DnaStrand::new(read)).len(), usize::from(found));
        }
    }
}
