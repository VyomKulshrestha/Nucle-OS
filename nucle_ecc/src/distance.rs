//! How many substitutions, insertions and deletions lie between two strands.
//!
//! Counted 64 bases at a time (G. Myers, "A fast bit-vector algorithm for
//! approximate string matching based on dynamic programming", J. ACM 46, 1999,
//! in the form of H. Hyyrö for the distance between two whole strings). The
//! numbers are those of the table with a row for each base of one strand and a
//! column for each of the other.

use nucle_codec::base::Nucleotide;

/// One column of the table for 64 rows: in which of them the number is one more
/// than in the row above, and in which one less.
#[derive(Clone, Copy)]
struct Block {
    more: u64,
    less: u64,
    /// The rows whose base is each of the four.
    same: [u64; 4],
}

/// Levenshtein distance between two base sequences.
pub fn edit_distance(a: &[Nucleotide], b: &[Nucleotide]) -> usize {
    let mut blocks = vec![Block { more: !0, less: 0, same: [0; 4] }; a.len().div_ceil(64)];
    let Some(last) = blocks.len().checked_sub(1) else { return b.len() };
    for (i, base) in a.iter().enumerate() {
        blocks[i / 64].same[usize::from(base.to_bits())] |= 1 << (i % 64);
    }
    let bottom = (a.len() - 1) % 64;
    let mut distance = a.len();
    for base in b {
        // Whether the row above the block is one more than in the column
        // before, or one less.
        let (mut more_in, mut less_in) = (1, 0);
        for (k, block) in blocks.iter_mut().enumerate() {
            let same = block.same[usize::from(base.to_bits())];
            let level = same | block.less;
            let same = same | less_in;
            let across = (((same & block.more).wrapping_add(block.more)) ^ block.more) | same;
            let (more, less) = (block.less | !(across | block.more), block.more & across);
            if k == last {
                distance = distance + (more >> bottom & 1) as usize - (less >> bottom & 1) as usize;
            }
            let (shifted_more, shifted_less) = (more << 1 | more_in, less << 1 | less_in);
            (more_in, less_in) = (more >> 63, less >> 63);
            block.more = shifted_less | !(level | shifted_more);
            block.less = shifted_more & level;
        }
    }
    distance
}

/// The same if it is at most `limit`.
pub fn bounded_edit_distance(a: &[Nucleotide], b: &[Nucleotide], limit: usize) -> Option<usize> {
    if a.len().abs_diff(b.len()) > limit {
        return None;
    }
    Some(edit_distance(a, b)).filter(|&distance| distance <= limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use nucle_codec::stable_rng::StableRng;

    fn by_table(a: &[Nucleotide], b: &[Nucleotide]) -> usize {
        let mut row: Vec<usize> = (0..=b.len()).collect();
        for (i, x) in a.iter().enumerate() {
            let mut diagonal = std::mem::replace(&mut row[0], i + 1);
            for (j, y) in b.iter().enumerate() {
                let here = (diagonal + usize::from(x != y)).min(row[j] + 1).min(row[j + 1] + 1);
                diagonal = std::mem::replace(&mut row[j + 1], here);
            }
        }
        row[b.len()]
    }

    #[test]
    fn distances_are_those_of_the_table() {
        let mut rng = StableRng::seed_from_u64(3);
        let mut random = |len: usize, bases: usize| -> Vec<Nucleotide> { (0..len).map(|_| Nucleotide::ALL[rng.gen_range(0..bases)]).collect() };
        let lengths = [0, 1, 2, 31, 63, 64, 65, 110, 127, 128, 129, 192, 200, 260];
        let mut checked = 0;
        for a_len in lengths {
            for b_len in lengths {
                // Unlike each other, and with few different bases much alike.
                for bases in [4, 2, 1] {
                    let (a, b) = (random(a_len, bases), random(b_len, bases));
                    assert_eq!(edit_distance(&a, &b), by_table(&a, &b), "{a:?} {b:?}");
                    checked += 1;
                }
            }
        }
        // A strand and a noisy read of it.
        let mut rng = StableRng::seed_from_u64(4);
        for len in lengths {
            for _ in 0..20 {
                let a: Vec<Nucleotide> = (0..len).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect();
                let mut b = Vec::new();
                for &base in &a {
                    match rng.gen_range(0..20) {
                        0 => {}
                        1 => b.extend([base, Nucleotide::ALL[rng.gen_range(0..4)]]),
                        2 => b.push(base.complement()),
                        _ => b.push(base),
                    }
                }
                let distance = by_table(&a, &b);
                assert_eq!((edit_distance(&a, &b), edit_distance(&b, &a)), (distance, distance));
                assert_eq!(bounded_edit_distance(&a, &b, distance), Some(distance));
                assert_eq!(distance.checked_sub(1).and_then(|less| bounded_edit_distance(&a, &b, less)), None);
                checked += 1;
            }
        }
        assert_eq!(checked, 14 * 14 * 3 + 14 * 20);
    }
}
