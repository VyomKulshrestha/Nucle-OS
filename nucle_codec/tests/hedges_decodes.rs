//! What HEDGES decodes noisy reads to, as a digest. How a search keeps its
//! states must not change it.

use nucle_codec::base::{DnaStrand, Nucleotide};
use nucle_codec::hedges::{HedgesCodec, HedgesConfig};
use nucle_codec::stable_rng::StableRng;

fn noisy(strand: &DnaStrand, rate: f64, rng: &mut StableRng) -> DnaStrand {
    let mut bases = Vec::new();
    for &base in strand.bases() {
        let any = Nucleotide::ALL[rng.gen_range(0..4)];
        let kind = rng.gen_f64() / rate;
        match kind {
            k if k < 0.4 => bases.push(any),
            k if k < 0.6 => bases.extend([base, any]),
            k if k < 1.0 => {}
            _ => bases.push(base),
        }
    }
    DnaStrand::new(bases)
}

#[test]
fn noisy_reads_decode_to_what_they_always_did() {
    let (mut digest, mut decoded, mut wrong) = (0xcbf2_9ce4_8422_2325u64, 0, 0);
    for (context_bits, payload_bytes) in [(12, 16), (8, 9)] {
        let codec = HedgesCodec::new(HedgesConfig { context_bits, payload_bytes, max_expansions: 20_000, ..HedgesConfig::default() });
        let mut rng = StableRng::seed_from_u64(u64::from(context_bits));
        for index in 0..48u32 {
            let payload: Vec<u8> = (0..payload_bytes).map(|_| rng.gen_range(0..256) as u8).collect();
            let read = noisy(&codec.strand_for(index, &payload), 0.01 * f64::from(1 + index % 8), &mut rng);
            let confidence: Vec<f64> = (0..read.len()).map(|_| rng.gen_f64()).collect();
            for found in [codec.decode_read(&read), codec.decode_consensus(&read, &confidence)] {
                decoded += usize::from(found.is_some());
                wrong += usize::from(found.as_ref().is_some_and(|found| *found != (index, payload.clone())));
                for byte in format!("{found:?}").bytes() {
                    digest = (digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
        }
    }
    assert_eq!((decoded, wrong, format!("{digest:016x}")), (72, 0, "2f67478f29ff5533".to_string()));
}

#[test]
fn a_codec_that_could_not_read_its_strands_back_is_refused() {
    let new = |context_bits, payload_bytes| {
        std::panic::catch_unwind(|| HedgesCodec::new(HedgesConfig { context_bits, payload_bytes, ..HedgesConfig::default() }))
    };
    assert!(new(31, 16).is_err());
    assert!(new(12, 4_093).is_err());
    for (context_bits, payload_bytes) in [(30, 16), (12, 4_092)] {
        let codec = new(context_bits, payload_bytes).expect("within the limits");
        let payload: Vec<u8> = (0..payload_bytes).map(|i| (i * 7) as u8).collect();
        assert_eq!(codec.decode_read(&codec.strand_for(3, &payload)), Some((3, payload)));
    }
}
