//! Puts strands that carry their own number back in order, or says which
//! are missing or damaged.
//!
//! The ternary and Yin-Yang codecs used to sort what arrived by number and
//! run it together, so a strand that arrived twice, or not at all, shifted
//! everything after it and other bytes came out as if they were the file.

use crate::base::{DnaError, Nucleotide};
use std::collections::BTreeMap;
use std::fmt::Write;

/// A strand as it arrived: its number, if that can still be read, and the
/// bases after it.
pub(crate) type Numbered<'a> = (Option<usize>, &'a [Nucleotide]);

/// Strands listed by number in an error message before the rest are only
/// counted.
const LISTED: usize = 8;

/// The payloads of strands `0..n` in order. `strand_count` reads `n` out of
/// the first strands (both codecs start with the file's length), given a
/// way to look a strand up.
///
/// - Copies of a strand that agree count once, and when copies disagree the
///   one most of them have wins.
/// - Strands past the end are ignored: nothing needs them.
/// - A complete file handed over in order, as a pool hands it over, does not
///   need its numbers: a strand whose number was damaged is still the
///   strand at its place.
///
/// Anything else that is missing, or whose copies disagree with no
/// majority, is an error that names it.
pub(crate) fn in_order<'a>(
    arrived: &[Numbered<'a>],
    strand_count: impl Fn(&dyn Fn(usize) -> Option<&'a [Nucleotide]>) -> Option<usize>,
) -> Result<Vec<&'a [Nucleotide]>, DnaError> {
    let mut copies: BTreeMap<usize, Vec<(&'a [Nucleotide], usize)>> = BTreeMap::new();
    let mut distinct: Vec<Numbered<'a>> = Vec::new();
    for &(number, payload) in arrived {
        let Some(number) = number else {
            distinct.push((None, payload));
            continue;
        };
        let versions = copies.entry(number).or_default();
        match versions.iter_mut().find(|(p, _)| *p == payload) {
            Some((_, count)) => *count += 1,
            None => {
                versions.push((payload, 1));
                distinct.push((Some(number), payload));
            }
        }
    }
    let agreed = |number: usize| -> Option<&'a [Nucleotide]> {
        let versions = copies.get(&number)?;
        let most = versions.iter().map(|&(_, count)| count).max()?;
        let mut best = versions.iter().filter(|&&(_, count)| count == most);
        best.next().filter(|_| best.next().is_none()).map(|&(payload, _)| payload)
    };

    let count = strand_count(&agreed);
    if let Some(count) = count {
        // `count` comes from the strands themselves, so a damaged one can
        // make it anything; there is no point looking past what arrived.
        if count <= copies.len() {
            if let Some(all) = (0..count).map(agreed).collect::<Option<Vec<_>>>() {
                return Ok(all);
            }
        }
    }

    let out_of_place = distinct.iter().enumerate().filter(|&(i, &(number, _))| number != Some(i)).count();
    if out_of_place <= 1 || out_of_place * 2 < distinct.len() {
        let by_place = |number: usize| distinct.get(number).map(|&(_, payload)| payload);
        if strand_count(&by_place) == Some(distinct.len()) {
            return Ok(distinct.into_iter().map(|(_, payload)| payload).collect());
        }
    }

    Err(DnaError::DecodingError(match count {
        None => "the first strands, which hold the file's length, are missing or damaged".into(),
        Some(count) => {
            let arrived: Vec<usize> = copies.range(..count).map(|(&n, _)| n).collect();
            let split: Vec<usize> = arrived.iter().copied().filter(|&n| agreed(n).is_none()).collect();
            what_is_wrong(count, &arrived, &split)
        }
    }))
}

/// The error for a file of `count` strands of which `arrived` (sorted) did,
/// `split` of them in copies that disagree.
fn what_is_wrong(count: usize, arrived: &[usize], split: &[usize]) -> String {
    let list = |total: usize, numbers: &mut dyn Iterator<Item = usize>| {
        let mut shown = String::new();
        for (i, number) in numbers.take(LISTED).enumerate() {
            let _ = write!(shown, "{}{number}", if i == 0 { "" } else { ", " });
        }
        if total > LISTED {
            let _ = write!(shown, " and {} more", total - LISTED);
        }
        shown
    };
    let mut message = Vec::new();
    let missing = count - arrived.len();
    if missing > 0 {
        let which = list(missing, &mut (0..count).filter(|n| arrived.binary_search(n).is_err()));
        message.push(format!("{missing} of {count} strands are missing (numbers from 0: {which})"));
    }
    if !split.is_empty() {
        let which = list(split.len(), &mut split.iter().copied());
        message.push(format!("{} of {count} strands arrived in copies that disagree (numbers from 0: {which})", split.len()));
    }
    message.join(", and ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use Nucleotide::{A, C, G, T};

    /// Strand 0 holds the strand count, as its length.
    fn count<'a>(lookup: &dyn Fn(usize) -> Option<&'a [Nucleotide]>) -> Option<usize> {
        lookup(0).map(<[Nucleotide]>::len)
    }

    const FILE: [&[Nucleotide]; 4] = [&[A, C, G, T], &[C], &[G], &[T]];

    fn numbered() -> Vec<Numbered<'static>> {
        FILE.iter().enumerate().map(|(i, &p)| (Some(i), p)).collect()
    }

    #[test]
    fn order_copies_and_extra_strands_do_not_matter() {
        let mut arrived = numbered();
        arrived.reverse();
        arrived.insert(1, arrived[2]);
        arrived.push((Some(9), &[A]));
        arrived.push((None, &[]));
        assert_eq!(in_order(&arrived, count).unwrap(), FILE);
    }

    #[test]
    fn a_missing_strand_is_named() {
        let mut arrived = numbered();
        arrived.remove(2);
        arrived.push(arrived[1]);
        let err = in_order(&arrived, count).unwrap_err().to_string();
        assert!(err.contains("1 of 4 strands are missing (numbers from 0: 2)"), "{err}");
        let err = in_order(&numbered()[1..], count).unwrap_err().to_string();
        assert!(err.contains("the first strands"), "{err}");
    }

    #[test]
    fn copies_that_disagree_go_to_the_majority_or_are_named() {
        let mut arrived = numbered();
        arrived.push((Some(1), &[A]));
        let err = in_order(&arrived, count).unwrap_err().to_string();
        assert!(err.contains("1 of 4 strands arrived in copies that disagree (numbers from 0: 1)"), "{err}");
        arrived.push((Some(1), &[C]));
        assert_eq!(in_order(&arrived, count).unwrap(), FILE);
    }

    #[test]
    fn a_damaged_number_does_not_move_a_strand_of_a_complete_file() {
        for damaged in [None, Some(0), Some(1), Some(3), Some(77)] {
            let mut arrived = numbered();
            arrived[2].0 = damaged;
            assert_eq!(in_order(&arrived, count).unwrap(), FILE, "{damaged:?}");
        }
        // Down to the smallest files.
        let one: Vec<Numbered> = vec![(Some(5), &[A])];
        assert_eq!(in_order(&one, count).unwrap(), [&[A]]);
        let two: Vec<Numbered> = vec![(Some(0), &[A, C]), (None, &[G])];
        assert_eq!(in_order(&two, count).unwrap(), [&[A, C][..], &[G]]);
        // A copy of a neighbour in its place is not a damaged number.
        let mut arrived = numbered();
        arrived[2] = arrived[1];
        assert!(in_order(&arrived, count).is_err());
    }

    #[test]
    fn long_lists_are_cut() {
        // A damaged length can ask for any number of strands.
        let err = what_is_wrong(usize::MAX, &[0, 1], &[1]);
        let missing = usize::MAX - 2;
        let expected = format!("{missing} of {} strands are missing (numbers from 0: 2, 3, 4, 5, 6, 7, 8, 9 and {} more)", usize::MAX, missing - 8);
        assert!(err.starts_with(&expected), "{err}");
        assert!(err.ends_with("strands arrived in copies that disagree (numbers from 0: 1)"), "{err}");
    }
}
