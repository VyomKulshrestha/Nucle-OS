//! `DnaCodec::strand_length` against the strands the codecs write.

use nucle_codec::base::DnaCodec;
use nucle_codec::fountain::{FountainCodec, FountainConfig};
use nucle_codec::hedges::{HedgesCodec, HedgesConfig};
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use nucle_codec::yinyang::{YinYangCodec, YinYangConfig};

fn assert_lengths(codec: &dyn DnaCodec, sizes: impl IntoIterator<Item = usize>) {
    for size in sizes {
        let data: Vec<u8> = (0..size).map(|i| (i * 89 + size) as u8).collect();
        for (number, strand) in codec.encode(&data).unwrap().strands.iter().enumerate() {
            assert_eq!(codec.strand_length(size, number), Some(strand.len()), "{}, {size} bytes, strand {number}", codec.name());
        }
    }
}

#[test]
fn strands_have_the_length_the_codec_says() {
    for config in [TernaryConfig::no_overlap(), TernaryConfig::default(), TernaryConfig::high_redundancy()] {
        assert_lengths(&TernaryCodec::new(config), (1..200).chain([1_000, 5_000]));
    }
    for strand_length in [150, 99, 20, 8] {
        let codec = YinYangCodec::new(YinYangConfig { strand_length, ..YinYangConfig::default() });
        assert_lengths(&codec, (1..200).chain([1_000, 5_000]));
        // 5 bytes are 36 bases with the length, never 20 strands.
        assert_eq!(codec.strand_length(5, 20), None);
    }
    assert_lengths(&HedgesCodec::new(HedgesConfig::default()), 1..60);
    for segment_size in [16, 5] {
        assert_lengths(&FountainCodec::new(FountainConfig { segment_size, ..FountainConfig::unscreened() }), 1..60);
    }
}
