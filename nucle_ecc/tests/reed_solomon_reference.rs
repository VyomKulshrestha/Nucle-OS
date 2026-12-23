//! Reed-Solomon against the implementation it replaced.
//!
//! Parity written by earlier versions is in stored pools, so the encoder
//! has to go on making the same bytes, and the decoder has to accept and
//! refuse the same words. `reference` is the earlier algorithm, as free
//! functions: bitwise field arithmetic, a full Lagrange interpolation for
//! every parity byte, and Gao's decoder at every byte position.

use nucle_codec::stable_rng::StableRng;
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig, GF256};

mod reference;

fn random_rows(rng: &mut StableRng, count: usize, len: usize) -> Vec<Vec<u8>> {
    (0..count).map(|_| (0..len).map(|_| rng.gen_u8()).collect()).collect()
}

#[test]
fn field_arithmetic_is_unchanged() {
    for a in 0..=255u8 {
        assert_eq!(GF256::inv(a), reference::inv(a), "1 / {a}");
        for b in 0..=255u8 {
            assert_eq!(GF256::mul(a, b), reference::mul(a, b), "{a} * {b}");
        }
    }
}

fn assert_same_parity(rng: &mut StableRng, k: usize, parity: usize, len: usize) {
    let data = random_rows(rng, k, len);
    let made = ReedSolomon::new(RsConfig::new(parity)).encode_block(&data).unwrap();
    assert!(made == reference::encode(&data, parity), "{k} data strands, {parity} parity strands");
}

#[test]
fn parity_bytes_are_unchanged() {
    let mut rng = StableRng::seed_from_u64(1);
    for k in 1..=20 {
        for parity in 1..=20 {
            assert_same_parity(&mut rng, k, parity, 3);
        }
    }
    // Every stripe size, with all the parity that fits: the first parity
    // strand, the last and one between. Strand i's share of the parity at
    // point x depends on x and the number of data strands, not on how many
    // parity strands there are. With NUCLE_RS_ALL set, every one of the
    // 32,640 parity strands there can be.
    let all = std::env::var_os("NUCLE_RS_ALL").is_some();
    let mut compared = 0;
    for k in 1..=255 {
        let data = random_rows(&mut rng, k, 1);
        let most = 256 - k;
        let made = ReedSolomon::new(RsConfig::new(most)).encode_block(&data).unwrap();
        assert_eq!(made.len(), most);
        let some = [0, rng.gen_range(0..most), most - 1];
        for j in (0..most).filter(|j| all || some.contains(j)) {
            assert_eq!(made[j], reference::parity_strand(&data, j), "{k} data strands, parity strand {j}");
            compared += 1;
        }
    }
    println!("{compared} parity strands, all as before");
    assert_same_parity(&mut rng, 240, 16, 1);
    for _ in 0..20 {
        let k = rng.gen_range(1..100);
        let parity = rng.gen_range(1..20);
        assert_same_parity(&mut rng, k, parity, 2);
    }
}

/// Shorter strands after the first count as padded with zeros.
#[test]
fn parity_over_a_short_last_strand_is_unchanged() {
    let mut rng = StableRng::seed_from_u64(2);
    let mut data = random_rows(&mut rng, 7, 38);
    data[6].truncate(3);
    assert_eq!(ReedSolomon::new(RsConfig::new(5)).encode_block(&data).unwrap(), reference::encode(&data, 5));
}

/// Random damage from none to well past what the parity can correct at each
/// position, erasures included: what the earlier decoder decodes comes out
/// the same. What it refuses is refused or, with the positions taken
/// together, decoded to what was written. NUCLE_RS_CASES sets how many words
/// a longer run tries.
#[test]
fn the_same_words_decode_to_the_same_data() {
    let mut rng = StableRng::seed_from_u64(3);
    let (mut decoded, mut more, mut refused) = (0, 0, 0);
    let cases = std::env::var("NUCLE_RS_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(400);
    let mut shapes: Vec<(usize, usize)> = (0..cases).map(|_| (rng.gen_range(1..30), rng.gen_range(1..17))).collect();
    shapes.extend([(240, 16), (255, 1), (254, 2), (250, 6), (3, 253)]);
    let shapes_tried = shapes.len();
    for (k, parity) in shapes {
        let data = random_rows(&mut rng, k, 2);
        let rs = ReedSolomon::new(RsConfig::new(parity));
        let mut word: Vec<Option<Vec<u8>>> = data.iter().cloned().chain(rs.encode_block(&data).unwrap()).map(Some).collect();
        let erased = rng.gen_range(0..parity + 1);
        let wrong = rng.gen_range(0..(parity - erased) / 2 + 4);
        for damage in 0..erased + wrong {
            // Point 0 often: the decoder handles it apart.
            let at = if damage == 0 && rng.gen_range(0..4) == 0 { 0 } else { rng.gen_range(0..word.len()) };
            if damage < erased {
                word[at] = None;
            } else if let Some(strand) = &mut word[at] {
                strand[rng.gen_range(0..2)] ^= rng.gen_range(1..256) as u8;
            }
        }
        let (received, stored_parity) = word.split_at(k);
        let got = rs.decode_block(received, stored_parity).ok();
        match (got, reference::decode(received, stored_parity)) {
            (got, Some(before)) => {
                assert_eq!(got, Some(before), "{k} data strands, {parity} parity strands");
                decoded += 1;
            }
            (Some(got), None) => {
                assert_eq!(got, data, "{k} data strands, {parity} parity strands");
                more += 1;
            }
            (None, None) => refused += 1,
        }
    }
    println!("{decoded} decoded as before, {more} that were refused, {refused} refused");
    assert!(decoded > shapes_tried / 4 && refused > shapes_tried / 20, "{decoded} decoded, {refused} refused");
}
