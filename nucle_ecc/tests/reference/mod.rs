//! The Reed-Solomon implementation before syndromes, as free functions:
//! bitwise field arithmetic, a full Lagrange interpolation for every parity
//! byte, and Gao's decoder at every byte position.
#![allow(dead_code)] // each test file uses its part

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
