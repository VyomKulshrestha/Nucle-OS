//! Whether a set of Fountain droplets gives the file back, and whether it
//! still does after any one or any two of them are lost.
//!
//! A droplet is an equation over GF(2): the XOR of some of the file's
//! segments. The file decodes from a set of droplets exactly when their
//! equations have full rank. Asking that of every pair of losses one by one
//! would take a rank computation per pair; this keeps enough about the
//! equations to answer all of them at once.
//!
//! Droplets split into a *basis*, one per segment, and *spares*, each the
//! sum of some basis droplets. Losing a set of droplets costs rank exactly
//! when some nonzero combination of segments is seen by those droplets
//! alone. Give every basis droplet the list of spares whose sum it is part
//! of, and every spare the list holding only itself. Then the lists are
//! columns of the code's parity-check matrix: losing one droplet hurts
//! exactly when its list is empty, and losing two exactly when one of them
//! is empty or both are the same. For the basis droplets this says that at
//! least two spares lean on each and no two are leaned on by the same ones.

use std::collections::HashMap;

/// What a droplet's segments add to the droplets already taken.
enum Reduced {
    /// A segment combination nothing taken so far covers: a new basis
    /// droplet, with its leading segment.
    New { pivot: usize, row: Row },
    /// The sum of these basis droplets.
    Spare(Vec<usize>),
}

/// An equation in echelon form: the segments left in it, and the basis
/// droplets summed to get it, as bit sets.
struct Row {
    segments: Vec<u64>,
    made_of: Vec<u64>,
}

/// The equations of the droplets taken so far. See the module doc.
pub(crate) struct DropletSet {
    segment_count: usize,
    /// The echelon row that starts at each segment.
    rows: Vec<Option<Row>>,
    /// Per basis droplet: how many spares lean on it, and the sum of those
    /// spares' tags, which stands for the list of them. Two lists with
    /// different sums differ; two that differ almost never share a sum, and
    /// a false match only makes the encoder add a droplet it did not need.
    leaned_on: Vec<(usize, u64)>,
    spares: u64,
    /// Sums more than one basis droplet has, with how many have each;
    /// `None` once a droplet has been taken since they were counted.
    shared: Option<HashMap<u64, usize>>,
}

impl DropletSet {
    /// The most losses [`Self::wanted`] can answer for.
    pub(crate) const MOST_LOSSES: usize = 2;

    pub(crate) fn new(segment_count: usize) -> Self {
        Self {
            segment_count,
            rows: (0..segment_count).map(|_| None).collect(),
            leaned_on: Vec::with_capacity(segment_count),
            spares: 0,
            shared: None,
        }
    }

    /// Segments the droplets taken so far determine.
    pub(crate) fn rank(&self) -> usize {
        self.leaned_on.len()
    }

    fn tag(spare: u64) -> u64 {
        // splitmix64's output function: distinct, well-spread tags.
        let mut x = (spare + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    fn reduce(&self, segments: &[usize]) -> Reduced {
        let words = self.segment_count.div_ceil(64);
        let mut row = Row { segments: vec![0; words], made_of: vec![0; words] };
        for &segment in segments {
            row.segments[segment / 64] ^= 1 << (segment % 64);
        }
        for word in 0..words {
            while row.segments[word] != 0 {
                let pivot = word * 64 + row.segments[word].trailing_zeros() as usize;
                let Some(basis) = &self.rows[pivot] else {
                    return Reduced::New { pivot, row };
                };
                for (a, b) in row.segments[word..].iter_mut().zip(&basis.segments[word..]) {
                    *a ^= b;
                }
                for (a, b) in row.made_of.iter_mut().zip(&basis.made_of) {
                    *a ^= b;
                }
            }
        }
        Reduced::Spare((0..self.rank()).filter(|b| row.made_of[b / 64] >> (b % 64) & 1 == 1).collect())
    }

    /// Takes a droplet, whatever it adds.
    pub(crate) fn take(&mut self, segments: &[usize]) {
        self.shared = None;
        match self.reduce(segments) {
            Reduced::New { pivot, mut row } => {
                let droplet = self.rank();
                row.made_of[droplet / 64] ^= 1 << (droplet % 64);
                self.rows[pivot] = Some(row);
                self.leaned_on.push((0, 0));
            }
            Reduced::Spare(basis) => {
                let tag = Self::tag(self.spares);
                self.spares += 1;
                for droplet in basis {
                    let (count, sum) = &mut self.leaned_on[droplet];
                    *count += 1;
                    *sum ^= tag;
                }
            }
        }
    }

    /// How much taking this droplet brings the set closer to
    /// surviving any `losses`: 1 for raising the rank, and with
    /// the rank full, the basis droplets with too few spares it leans on
    /// plus those it tells apart from others with the same ones. None of
    /// this can be undone, so taking only droplets that help always gets
    /// there.
    pub(crate) fn help(&mut self, losses: usize, segments: &[usize]) -> usize {
        self.count_shared();
        match &self.reduce(segments) {
            Reduced::New { .. } => 1,
            Reduced::Spare(_) if self.rank() < self.segment_count => 0,
            Reduced::Spare(basis) => {
                let short = basis.iter().filter(|&&d| self.leaned_on[d].0 < losses).count();
                let told_apart: usize = self
                    .shared_when(losses)
                    .map(|(sum, count)| {
                        let inside = basis.iter().filter(|&&d| self.leaned_on[d].1 == sum).count();
                        inside.min(count - inside)
                    })
                    .sum();
                short + told_apart
            }
        }
    }

    /// The most [`Self::help`] one droplet could give; 0 when nothing is
    /// left to mend and the file decodes with any `losses` droplets missing,
    /// for up to [`Self::MOST_LOSSES`].
    pub(crate) fn wanted(&mut self, losses: usize) -> usize {
        if self.rank() < self.segment_count {
            return 1;
        }
        self.count_shared();
        let short = self.leaned_on.iter().filter(|&&(count, _)| count < losses).count();
        short + self.shared_when(losses).map(|(_, count)| count / 2).sum::<usize>()
    }

    /// The shared lists, if they matter for this many losses.
    fn shared_when(&self, losses: usize) -> impl Iterator<Item = (u64, usize)> + '_ {
        self.shared.iter().flatten().filter(move |_| losses == Self::MOST_LOSSES).map(|(&sum, &count)| (sum, count))
    }

    fn count_shared(&mut self) {
        if self.shared.is_none() {
            let mut counts: HashMap<u64, usize> = HashMap::new();
            for &(_, sum) in &self.leaned_on {
                *counts.entry(sum).or_default() += 1;
            }
            counts.retain(|_, count| *count > 1);
            self.shared = Some(counts);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stable_rng::StableRng;

    fn rank(segment_count: usize, droplets: impl Iterator<Item = Vec<usize>>) -> usize {
        let mut set = DropletSet::new(segment_count);
        droplets.for_each(|d| set.take(&d));
        set.rank()
    }

    /// The definition: the rank is full with every choice of `losses`
    /// droplets removed.
    fn survives_by_trying(losses: usize, segment_count: usize, droplets: &[Vec<usize>]) -> bool {
        let without = |a: usize, b: usize| {
            let left = droplets.iter().enumerate().filter(|(i, _)| *i != a && *i != b).map(|(_, d)| d.clone());
            rank(segment_count, left) == segment_count
        };
        let none = usize::MAX;
        match losses {
            0 => without(none, none),
            1 => (0..droplets.len()).all(|a| without(a, none)),
            _ => (0..droplets.len()).all(|a| (a..droplets.len()).all(|b| without(a, b))),
        }
    }

    fn random_droplet(rng: &mut StableRng, segment_count: usize) -> Vec<usize> {
        loop {
            let d: Vec<usize> = (0..segment_count).filter(|_| rng.gen_f64() < (2.5 / segment_count as f64).min(0.5)).collect();
            if !d.is_empty() {
                return d;
            }
        }
    }

    #[test]
    fn the_answer_matches_trying_every_loss() {
        let mut rng = StableRng::seed_from_u64(5);
        let mut seen = [[0; 2]; 3];
        for _ in 0..600 {
            let segment_count = rng.gen_range(1..9);
            let count = rng.gen_range(segment_count..3 * segment_count + 5);
            let droplets: Vec<Vec<usize>> = (0..count).map(|_| random_droplet(&mut rng, segment_count)).collect();
            let mut set = DropletSet::new(segment_count);
            droplets.iter().for_each(|d| set.take(d));
            for (losses, seen) in seen.iter_mut().enumerate() {
                let expected = survives_by_trying(losses, segment_count, &droplets);
                assert_eq!((set.wanted(losses) == 0), expected, "{losses} losses, {droplets:?}");
                seen[usize::from(expected)] += 1;
            }
        }
        assert!(seen.iter().flatten().all(|&n| n > 30), "sets that fail and survive 0, 1 and 2 losses: {seen:?}");
    }

    #[test]
    fn taking_only_what_helps_gets_there() {
        let mut rng = StableRng::seed_from_u64(6);
        for segment_count in [1, 2, 3, 7, 20, 64, 65, 130] {
            for losses in 0..=DropletSet::MOST_LOSSES {
                let mut set = DropletSet::new(segment_count);
                let mut kept = Vec::new();
                while set.wanted(losses) > 0 {
                    let droplet = random_droplet(&mut rng, segment_count);
                    if set.help(losses, &droplet) > 0 {
                        set.take(&droplet);
                        kept.push(droplet);
                    }
                }
                assert!(losses > 0 || kept.len() == segment_count);
                if segment_count <= 20 {
                    assert!(survives_by_trying(losses, segment_count, &kept), "{kept:?}");
                }
            }
        }
    }
}
