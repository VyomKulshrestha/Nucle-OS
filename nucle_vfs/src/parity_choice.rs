//! # Rows that belong together
//!
//! Where strands of several headers or files are mixed, each row of a stripe
//! has several contents, and nothing in a strand says whose it is. The parity
//! does: the parity rows of one agree with its own data rows, and those of a
//! mixture do not.

use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig};

/// The data rows, of `len` bytes, that a stripe can have, with the votes for
/// them, those with most first. `contents` are what reads say each of its rows
/// is, the `rows` of data first and then the parity, and how many say so.
///
/// If the strand of a row was read of one stripe and not of another, what the
/// row says is wrong for that other. So rows with fewer contents than others
/// have are also tried as if they had not been read, up to two at a time.
pub(crate) fn consistent(contents: &[Vec<(&[u8], usize)>], rows: usize, len: usize) -> Vec<(usize, Vec<Vec<u8>>)> {
    /// For how long rows are left out, by the square of how many there are.
    const TRIES: usize = 20_000;
    let most = contents.iter().map(Vec::len).max().unwrap_or(0);
    let mut few: Vec<usize> = (0..contents.len()).filter(|&row| (1..most).contains(&contents[row].len())).collect();
    few.sort_by_key(|&row| contents[row].len());
    let pairs = few.iter().enumerate().flat_map(|(i, &a)| few[i + 1..].iter().map(move |&b| vec![a, b]));
    let left_out = std::iter::once(Vec::new()).chain(few.iter().map(|&row| vec![row])).chain(pairs);
    let mut stripes: Vec<(usize, Vec<Vec<u8>>)> = Vec::new();
    for left_out in left_out.take((TRIES / contents.len().max(1).pow(2)).clamp(1, 64)) {
        let mut contents = contents.to_vec();
        left_out.into_iter().for_each(|row| contents[row].clear());
        for found in agreeing(&contents, rows, len) {
            if !stripes.iter().any(|(_, known)| *known == found.1) {
                stripes.push(found);
            }
        }
    }
    stripes.sort_by_key(|&(votes, _)| std::cmp::Reverse(votes));
    stripes
}

/// Every choice of one of the `contents` of each row of a stripe, data rows
/// first, whose parity rows are those of its data rows, with the votes it has.
/// A data row without any content is worked out.
///
/// Parity is linear, and to add in its field is to add bits without carry. So
/// each row is its first content, plus the difference to another or not, and
/// which differences to add is what as many equations say as the parity rows
/// have bits.
fn agreeing(contents: &[Vec<(&[u8], usize)>], rows: usize, len: usize) -> Vec<(usize, Vec<Vec<u8>>)> {
    /// Equations there must be over the unknowns, so that no choice agrees by
    /// chance, and choices looked at, in powers of two.
    const SPARE: usize = 32;
    const MOST_CHOICES: usize = 10;
    let parity: Vec<usize> = (rows..contents.len()).filter(|&row| !contents[row].is_empty()).collect();
    let zero = vec![0; len];
    let first = |row: usize| contents[row].first().map_or(&zero[..], |(content, _)| content);
    let sum = |a: &[u8], b: &[u8]| -> Vec<u8> { a.iter().zip(b).map(|(a, b)| a ^ b).collect() };
    // Which content of a row each unknown puts in, or a bit of a row that was
    // not read.
    let mut unknowns: Vec<(usize, Option<usize>, Vec<u8>)> = Vec::new();
    for (row, contents) in contents.iter().enumerate() {
        unknowns.extend(contents.iter().enumerate().skip(1).map(|(which, (content, _))| (row, Some(which), sum(first(row), content))));
        if contents.is_empty() && row < rows {
            unknowns.extend((0..8 * len).map(|bit| (row, None, (0..len).map(|byte| if byte == bit / 8 { 1 << (bit % 8) } else { 0 }).collect())));
        }
    }
    if unknowns.len() + SPARE > 8 * len * parity.len() {
        return Vec::new();
    }
    let code = ReedSolomon::new(RsConfig::new(contents.len() - rows));
    // What the parity rows read differ by from those of the data rows.
    let differ = |data: &[Vec<u8>], read: &dyn Fn(usize) -> Vec<u8>| -> Vec<u8> {
        let encoded = code.encode_block(data).unwrap_or_default();
        parity.iter().flat_map(|&row| sum(&encoded[row - rows], &read(row))).collect()
    };
    // Each with the unknowns it is the sum of.
    let mut independent: Vec<(usize, Vec<u8>, Vec<bool>)> = Vec::new();
    let mut nothing: Vec<Vec<bool>> = Vec::new();
    let reduce = |independent: &[(usize, Vec<u8>, Vec<bool>)], bits: &mut Vec<u8>, of: &mut Vec<bool>| {
        for (bit, others, their) in independent {
            if bits[bit / 8] >> (bit % 8) & 1 == 1 {
                bits.iter_mut().zip(others).for_each(|(bits, other)| *bits ^= other);
                of.iter_mut().zip(their).for_each(|(of, their)| *of ^= their);
            }
        }
        (0..8 * bits.len()).find(|bit| bits[bit / 8] >> (bit % 8) & 1 == 1)
    };
    for (i, (row, _, difference)) in unknowns.iter().enumerate() {
        let mut data = vec![zero.clone(); rows];
        if let Some(changed) = data.get_mut(*row) {
            changed.clone_from(difference);
        }
        let mut bits = differ(&data, &|read| if read == *row { difference.clone() } else { zero.clone() });
        let mut of: Vec<bool> = (0..unknowns.len()).map(|unknown| unknown == i).collect();
        match reduce(&independent, &mut bits, &mut of) {
            Some(bit) => independent.push((bit, bits, of)),
            None => nothing.push(of),
        }
    }
    let mut bits = differ(&(0..rows).map(|row| first(row).to_vec()).collect::<Vec<_>>(), &|row| first(row).to_vec());
    let mut one = vec![false; unknowns.len()];
    if reduce(&independent, &mut bits, &mut one).is_some() || nothing.len() > MOST_CHOICES {
        return Vec::new();
    }
    // Adding what makes no difference to the parity gives the other choices.
    let mut choices: Vec<(usize, Vec<Vec<u8>>)> = Vec::new();
    for others in 0..1usize << nothing.len() {
        let mut added = one.clone();
        for (_, more) in nothing.iter().enumerate().filter(|(i, _)| others >> i & 1 == 1) {
            added.iter_mut().zip(more).for_each(|(added, more)| *added ^= more);
        }
        let mut chosen = vec![0; contents.len()];
        let mut stripe: Vec<Vec<u8>> = (0..rows).map(|row| first(row).to_vec()).collect();
        let mut is_one = true;
        for ((row, which, difference), _) in unknowns.iter().zip(&added).filter(|(_, &added)| added) {
            if let Some(which) = which {
                is_one &= chosen[*row] == 0;
                chosen[*row] = *which;
            }
            if let Some(content) = stripe.get_mut(*row) {
                *content = sum(content, difference);
            }
        }
        if is_one {
            let votes = contents.iter().zip(&chosen).filter_map(|(contents, &which)| Some(contents.get(which)?.1)).sum();
            choices.push((votes, stripe));
        }
    }
    choices
}
