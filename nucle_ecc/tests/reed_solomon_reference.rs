//! Reed-Solomon against the implementation it replaced.
//!
//! Parity written by earlier versions is in stored pools, so the encoder
//! has to go on making the same bytes, and the decoder has to accept and
//! refuse the same words. `reference` is the earlier algorithm, as free
//! functions: bitwise field arithmetic, a full Lagrange interpolation for
//! every parity byte, and Gao's decoder at every byte position.

use nucle_codec::stable_rng::StableRng;
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig, GF256};

mod reference {
    /// Bitwise (Russian peasant) multiplication modulo 0x11D.
    pub fn mul(a: u8, b: u8) -> u8 {
        let (mut product, mut a, mut b) = (0u16, u16::from(a), b);
        while b != 0 {
            if b & 1 != 0 {
                product ^= a;
            }
            a <<= 1;
            if a & 0x100 != 0 {
                a ^= 0x11D;
            }
            b >>= 1;
        }
        product as u8
    }

    pub fn inv(a: u8) -> u8 {
        // a^254, by square and multiply.
        let (mut result, mut power) = (1, a);
        for bit in 0..8 {
            if 254 >> bit & 1 != 0 {
                result = mul(result, power);
            }
            power = mul(power, power);
        }
        result
    }

    fn div(a: u8, b: u8) -> u8 {
        assert_ne!(b, 0);
        mul(a, inv(b))
    }

    fn xor(a: u8, b: u8) -> u8 {
        a ^ b
    }

    /// Evaluate a polynomial at point x.
    /// Coefficients are [c0, c1, c2, ...] for c0 + c1*x + c2*x^2 + ...
    fn poly_eval(coeffs: &[u8], x: u8) -> u8 {
        let mut result: u8 = 0;
        let mut x_pow: u8 = 1;
        for &c in coeffs {
            result = xor(result, mul(c, x_pow));
            x_pow = mul(x_pow, x);
        }
        result
    }

    /// Divide polynomial `dividend` by `divisor` (both little-endian
    /// coefficient lists, i.e. index 0 is the constant term), returning
    /// `(quotient, remainder)`.
    fn poly_divmod(dividend: &[u8], divisor: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let mut divisor_deg = divisor.len();
        while divisor_deg > 0 && divisor[divisor_deg - 1] == 0 {
            divisor_deg -= 1;
        }
        assert!(divisor_deg > 0, "division by zero polynomial");
        let lead_inv = inv(divisor[divisor_deg - 1]);

        let mut rem = dividend.to_vec();
        let mut rem_deg = rem.len();
        while rem_deg > 0 && rem[rem_deg - 1] == 0 {
            rem_deg -= 1;
        }

        if rem_deg < divisor_deg {
            return (vec![0], rem);
        }

        let quot_deg = rem_deg - divisor_deg;
        let mut quotient = vec![0u8; quot_deg + 1];

        for shift in (0..=quot_deg).rev() {
            let cur_top = shift + divisor_deg - 1;
            if cur_top >= rem.len() {
                continue;
            }
            let coeff = mul(rem[cur_top], lead_inv);
            quotient[shift] = coeff;
            if coeff != 0 {
                for i in 0..divisor_deg {
                    rem[shift + i] = xor(rem[shift + i], mul(coeff, divisor[i]));
                }
            }
        }

        (quotient, rem)
    }

    /// Degree of a little-endian polynomial, `None` for the zero
    /// polynomial (trailing zero coefficients ignored).
    fn poly_degree(p: &[u8]) -> Option<usize> {
        p.iter().rposition(|&c| c != 0)
    }

    /// `a + b` (and `a - b`: the same in characteristic 2).
    fn poly_add(a: &[u8], b: &[u8]) -> Vec<u8> {
        let mut sum = vec![0u8; a.len().max(b.len())];
        for (i, value) in sum.iter_mut().enumerate() {
            *value = a.get(i).copied().unwrap_or(0) ^ b.get(i).copied().unwrap_or(0);
        }
        sum
    }

    /// `a * b`.
    fn poly_mul(a: &[u8], b: &[u8]) -> Vec<u8> {
        if a.is_empty() || b.is_empty() {
            return Vec::new();
        }
        let mut product = vec![0u8; a.len() + b.len() - 1];
        for (i, &x) in a.iter().enumerate() {
            if x == 0 {
                continue;
            }
            for (j, &y) in b.iter().enumerate() {
                product[i + j] ^= mul(x, y);
            }
        }
        product
    }

    /// The polynomial of degree below `points.len()` through every
    /// `(x, y)`, by Newton's divided differences; the `x`s must be
    /// distinct.
    fn interpolate(points: &[(u8, u8)]) -> Vec<u8> {
        let n = points.len();
        let mut coef: Vec<u8> = points.iter().map(|&(_, y)| y).collect();
        for j in 1..n {
            for i in (j..n).rev() {
                coef[i] = div(xor(coef[i], coef[i - 1]), xor(points[i].0, points[i - j].0));
            }
        }
        // c0 + (x - x0)(c1 + (x - x1)(c2 + ...)), from the inside out.
        let mut poly: Vec<u8> = Vec::new();
        for i in (0..n).rev() {
            poly = poly_add(&poly_mul(&poly, &[points[i].0, 1]), &[coef[i]]);
        }
        poly
    }

    /// The polynomial of degree below `k` through all but at most
    /// `(N - k) / 2` of the `N` available points, wherever the wrong ones
    /// sit, or `None` when more are wrong than that. Gao's algorithm (S.
    /// Gao, "A New Algorithm for Decoding Reed-Solomon Codes", 2003):
    /// interpolate `g1` through every point, run the extended Euclidean
    /// algorithm on `g0 = prod (x - x_i)` and `g1` until the remainder's
    /// degree drops below `(N + k) / 2`, and divide that remainder by its
    /// Bezout coefficient.
    fn gao_decode(avail: &[(u8, u8)], k: usize) -> Option<Vec<u8>> {
        let n = avail.len();
        if n < k {
            return None;
        }
        let mut g0 = vec![1u8];
        for &(x, _) in avail {
            g0 = poly_mul(&g0, &[x, 1]);
        }
        let (mut r_prev, mut r) = (g0, interpolate(avail));
        let (mut v_prev, mut v): (Vec<u8>, Vec<u8>) = (Vec::new(), vec![1]);
        while poly_degree(&r).is_some_and(|d| 2 * d >= n + k) {
            let (q, rem) = poly_divmod(&r_prev, &r);
            let v_next = poly_add(&v_prev, &poly_mul(&q, &v));
            r_prev = std::mem::replace(&mut r, rem);
            v_prev = std::mem::replace(&mut v, v_next);
        }
        let (p, rem) = poly_divmod(&r, &v);
        if poly_degree(&rem).is_some() || poly_degree(&p).is_some_and(|d| d >= k) {
            return None;
        }
        let mut p = p;
        p.resize(k, 0);
        Some(p)
    }

    /// Lagrange interpolation: evaluate the polynomial through `points` at `x_target`.
    fn lagrange_eval(points: &[(u8, u8)], x_target: u8) -> u8 {
        let mut value: u8 = 0;

        for (j, &(x_j, y_j)) in points.iter().enumerate() {
            let mut basis: u8 = 1;
            for (m, &(x_m, _)) in points.iter().enumerate() {
                if m != j {
                    let num = xor(x_target, x_m);
                    let den = xor(x_j, x_m);
                    basis = mul(basis, div(num, den));
                }
            }
            value = xor(value, mul(y_j, basis));
        }

        value
    }

    /// The parity of one stripe, at most 256 strands with its parity.
    pub fn encode(data: &[Vec<u8>], parity_count: usize) -> Vec<Vec<u8>> {
        (0..parity_count).map(|j| parity_strand(data, j)).collect()
    }

    /// Parity strand `j` of the stripe.
    pub fn parity_strand(data: &[Vec<u8>], j: usize) -> Vec<u8> {
        let points = |pos: usize| -> Vec<(u8, u8)> { data.iter().enumerate().map(|(i, s)| (i as u8, s.get(pos).copied().unwrap_or(0))).collect() };
        (0..data[0].len()).map(|pos| lagrange_eval(&points(pos), (data.len() + j) as u8)).collect()
    }

    /// The data of one stripe, or `None` if it cannot be corrected.
    pub fn decode(received: &[Option<Vec<u8>>], parity: &[Option<Vec<u8>>]) -> Option<Vec<Vec<u8>>> {
        let k = received.len();
        let arrived: Vec<(u8, &Vec<u8>)> = received.iter().chain(parity).enumerate().filter_map(|(x, s)| Some((x as u8, s.as_ref()?))).collect();
        if arrived.len() < k {
            return None;
        }
        let strand_len = arrived.iter().map(|(_, s)| s.len()).max().unwrap_or(0);
        let mut result = vec![vec![0u8; strand_len]; k];
        for pos in 0..strand_len {
            let word: Vec<(u8, u8)> = arrived.iter().map(|&(x, s)| (x, s.get(pos).copied().unwrap_or(0))).collect();
            let p = gao_decode(&word, k)?;
            for (i, strand) in result.iter_mut().enumerate() {
                strand[pos] = poly_eval(&p, i as u8);
            }
        }
        Some(result)
    }
}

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
