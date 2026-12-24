//! Whatever the retries of v0.1.98 got out of a damaged file, today's get too.
//!
//! `earlier` is that release's search: decode without one strand after
//! another of the whole file and, when Reed-Solomon refuses, hand the codec
//! the strands as they are without the doubted ones. It does not know how long
//! the strands were, and cuts them to the length most of them have.

use nucle_codec::base::{DnaCodec, DnaStrand, Nucleotide, StrandCollection};
use nucle_codec::fountain::{FountainCodec, FountainConfig};
use nucle_codec::stable_rng::StableRng;
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use nucle_codec::yinyang::{YinYangCodec, YinYangConfig};
use nucle_ecc::pipeline::{pack_bases, retry_decode_within, unpack_bases, vote_groups, RetryLimit, StrandLayout, RETRY_WORK};
use nucle_ecc::reed_solomon::{ReedSolomon, RsConfig};

mod reference;

type Slots = Vec<Option<DnaStrand>>;

/// Every trial of the search, until one is valid.
fn earlier(data: &Slots, parity: &Slots, certainty: &[f64], parity_count: usize, is_valid: impl Fn(&[DnaStrand]) -> bool) -> bool {
    let k = data.len();
    let attempt = |left_out: &[usize]| -> bool {
        let slot = |i: usize| if left_out.contains(&i) { None } else { data.iter().chain(parity).nth(i).unwrap().as_ref() };
        let received: Vec<Option<&DnaStrand>> = (0..k).map(slot).collect();
        let stored_parity: Vec<Option<&DnaStrand>> = (k..k + parity.len()).map(slot).collect();
        let as_they_are = || received.iter().flatten().map(|&s| s.clone()).collect::<Vec<_>>();
        if stored_parity.iter().all(Option::is_none) {
            return is_valid(&as_they_are());
        }
        let rows: Vec<Option<Vec<u8>>> = received.iter().map(|s| s.map(|s| pack_bases(s.bases(), 4))).collect();
        let parity_rows: Vec<Option<Vec<u8>>> = stored_parity.iter().map(|s| s.map(DnaStrand::unpack_bytes)).collect();
        let mut lengths: Vec<usize> = received.iter().flatten().map(|s| s.len()).collect();
        lengths.sort_unstable();
        let usual = lengths.chunk_by(|a, b| a == b).max_by_key(|alike| (alike.len(), alike[0])).map_or(usize::MAX, |alike| alike[0]);
        let decoded: Option<Vec<Vec<u8>>> = rows
            .chunks(256 - parity_count)
            .zip(parity_rows.chunks(parity_count))
            .map(|(data, parity)| reference::decode(data, parity))
            .collect::<Option<Vec<_>>>()
            .map(|stripes| stripes.concat());
        match decoded {
            Some(rows) => is_valid(&rows.iter().map(|row| DnaStrand::new(unpack_bases(row, 4, usual))).collect::<Vec<_>>()),
            None => is_valid(&as_they_are()),
        }
    };
    if attempt(&[]) {
        return true;
    }
    let mut remaining: Vec<usize> = (0..k + parity.len()).filter(|&i| data.iter().chain(parity).nth(i).unwrap().is_some()).collect();
    remaining.sort_by(|&a, &b| certainty[a].total_cmp(&certainty[b]));
    let budget = parity.len().min(parity_count).saturating_sub(k + parity.len() - remaining.len());
    let mut left_out: Vec<usize> = Vec::new();
    for _ in 0..budget.min(remaining.len()) {
        for &i in &remaining {
            left_out.push(i);
            if attempt(&left_out) {
                return true;
            }
            left_out.pop();
        }
        left_out.push(remaining.remove(0));
    }
    false
}

fn random_strand(rng: &mut StableRng, len: usize) -> DnaStrand {
    DnaStrand::new((0..len).map(|_| Nucleotide::ALL[rng.gen_range(0..4)]).collect())
}

/// Loses some strands and makes others wrong: other bases throughout, a few
/// other bases, the reads of another strand, or bases cut off. Some of the
/// wrong ones have a right read beside them, so that the vote is not sure.
/// Or strands change places, which is no damage to a codec that finds their
/// order in them.
fn damage(rng: &mut StableRng, groups: &mut [Vec<DnaStrand>], parity: usize) {
    let lost = rng.gen_range(0..parity + 2);
    let wrong = rng.gen_range(0..parity + 3);
    let kind = rng.gen_range(0..5);
    for _ in 0..lost {
        let i = rng.gen_range(0..groups.len());
        groups[i].clear();
    }
    if kind == 4 {
        for _ in 0..wrong {
            let (a, b) = (rng.gen_range(0..groups.len()), rng.gen_range(0..groups.len()));
            groups.swap(a, b);
        }
        return;
    }
    for _ in 0..wrong {
        let (i, other) = (rng.gen_range(0..groups.len()), rng.gen_range(0..groups.len()));
        let Some(right) = groups[i].first().cloned() else { continue };
        let mut bases = right.bases().to_vec();
        let new = match kind {
            0 => random_strand(rng, right.len()),
            1 => {
                for _ in 0..3 {
                    let at = rng.gen_range(0..bases.len());
                    bases[at] = Nucleotide::ALL[rng.gen_range(0..4)];
                }
                DnaStrand::new(bases)
            }
            2 => groups[other].first().cloned().unwrap_or(right.clone()),
            _ => {
                bases.truncate(right.len() - 1 - rng.gen_range(0..3));
                DnaStrand::new(bases)
            }
        };
        groups[i] = if rng.gen_range(0..2) == 0 { vec![new] } else { vec![new.clone(), new, right] };
    }
}

/// `NUCLE_RETRY_CASES` sets how many damaged files a longer run tries.
#[test]
fn every_file_the_earlier_retries_read_is_read() {
    let cases: usize = std::env::var("NUCLE_RETRY_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(60);
    let ternary = TernaryCodec::new(TernaryConfig::no_overlap());
    let yinyang = YinYangCodec::new(YinYangConfig::default());
    let fountain = FountainCodec::new(FountainConfig::default());
    let codecs: [(&str, &dyn DnaCodec); 3] = [("ternary", &ternary), ("yin-yang", &yinyang), ("fountain", &fountain)];
    for (name, codec) in codecs {
        let mut rng = StableRng::seed_from_u64(33);
        let (mut before, mut now, mut lost) = (0, 0, Vec::new());
        for case in 0..cases {
            let size = rng.gen_range(100..1_001);
            let parity_count = rng.gen_range(2..5);
            let data: Vec<u8> = (0..size).map(|_| rng.gen_u8()).collect();
            let strands = match name {
                "fountain" => fountain.encode_accepted(&data, 0, 2, |_| true).unwrap().strands,
                _ => codec.encode(&data).unwrap().strands,
            };
            let config = RsConfig::new(parity_count).with_bases_per_symbol(4);
            let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), 4)).collect();
            let parity = ReedSolomon::new(config).encode_block(&rows).unwrap();
            let mut groups: Vec<Vec<DnaStrand>> = strands.iter().cloned().chain(parity.iter().map(|p| DnaStrand::from_packed_bytes(p))).map(|s| vec![s]).collect();
            damage(&mut rng, &mut groups, parity_count);

            let lengths: Vec<usize> = strands.iter().map(DnaStrand::len).collect();
            let is_right = |strands: &[DnaStrand]| codec.decode(&StrandCollection::from_strands(strands.to_vec(), size)).is_ok_and(|read| read == data);
            let (data_groups, parity_groups) = groups.split_at(strands.len());
            let (voted_data, voted_parity) = (vote_groups(data_groups), vote_groups(parity_groups));
            let certainty: Vec<f64> =
                voted_data.iter().chain(&voted_parity).map(|v| v.as_ref().map_or(1.0, |v| v.confidence.iter().copied().fold(1.0, f64::min))).collect();
            let slots = |voted: Vec<Option<nucle_ecc::consensus::ConsensusResult>>| -> Slots { voted.into_iter().map(|v| v.map(|v| v.sequence)).collect() };
            let read_before = earlier(&slots(voted_data), &slots(voted_parity), &certainty, parity_count, is_right);

            let limit = RetryLimit { work: RETRY_WORK, per_check: 0, spare: strands.len() - codec.strands_needed(size, strands.len()) };
            let retried = retry_decode_within(data_groups, parity_groups, StrandLayout::new(config, &lengths), limit, |slots, _| {
                is_right(&slots.iter().flatten().map(|strand| strand.as_ref().clone()).collect::<Vec<_>>())
            });
            if read_before && !retried.valid {
                lost.push(format!("case {case}: {size} bytes at parity {parity_count}; {retried}"));
            }
            before += usize::from(read_before);
            now += usize::from(retried.valid);
        }
        println!("{name}: of {cases} damaged files, {before} were read before and {now} are read now");
        assert!(lost.is_empty(), "{name}: {} files used to be read and are not:\n{}", lost.len(), lost[..lost.len().min(10)].join("\n"));
        assert!(before > cases / 10 && now < cases, "{name}: {before} and {now} of {cases} say little");
    }
}

/// Three data strands in each other's places. Their errors depend on each
/// other, and the stripe can come out as another codeword. As they were read,
/// all the strands are there, and these codecs find their order in them.
#[test]
fn a_file_whose_strands_changed_places_is_read() {
    let ternary = TernaryCodec::new(TernaryConfig::no_overlap());
    let yinyang = YinYangCodec::new(YinYangConfig::default());
    let codecs: [(&str, &dyn DnaCodec); 2] = [("ternary", &ternary), ("yin-yang", &yinyang)];
    let mut rng = StableRng::seed_from_u64(3);
    for (name, codec) in codecs {
        for parity_count in 2..6 {
            for case in 0..25 {
                let data: Vec<u8> = (0..600).map(|_| rng.gen_u8()).collect();
                let strands = codec.encode(&data).unwrap().strands;
                let config = RsConfig::new(parity_count).with_bases_per_symbol(4);
                let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), 4)).collect();
                let parity = ReedSolomon::new(config).encode_block(&rows).unwrap();
                let parity: Vec<Vec<DnaStrand>> = parity.iter().map(|p| vec![DnaStrand::from_packed_bytes(p)]).collect();
                let mut read: Vec<Vec<DnaStrand>> = strands.iter().map(|s| vec![s.clone()]).collect();
                // Not the last, which can be shorter than the others.
                let first = rng.gen_range(0..strands.len() - 4);
                read[first..first + 3].rotate_left(1);
                let lengths: Vec<usize> = strands.iter().map(DnaStrand::len).collect();
                let limit = RetryLimit { work: RETRY_WORK, per_check: 0, spare: 0 };
                let retried = retry_decode_within(&read, &parity, StrandLayout::new(config, &lengths), limit, |slots, _| {
                    let strands: Vec<DnaStrand> = slots.iter().flatten().map(|strand| strand.as_ref().clone()).collect();
                    codec.decode(&StrandCollection::from_strands(strands, 600)).is_ok_and(|read| read == data)
                });
                assert!(retried.valid, "{name}, parity {parity_count}, case {case}: {retried}");
            }
        }
    }
}

/// The first parity strand of 15 is the plain sum of the 15, which is the same
/// in any order. So it restores one that is lost although others changed
/// places, but the last strand of this file is shorter, and one in its place
/// was cut to its length.
#[test]
fn a_strand_in_the_place_of_a_shorter_one_keeps_its_length() {
    let codec = YinYangCodec::new(YinYangConfig::default());
    let data: Vec<u8> = (0..506).map(|i| (i * 7 % 251) as u8).collect();
    let strands = codec.encode(&data).unwrap().strands;
    let lengths: Vec<usize> = strands.iter().map(DnaStrand::len).collect();
    assert!(strands.len() == 15 && lengths[14] < lengths[0]);
    let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), 4)).collect();
    for parity_count in [1, 2] {
        let config = RsConfig::new(parity_count).with_bases_per_symbol(4);
        let parity = ReedSolomon::new(config).encode_block(&rows).unwrap();
        let parity: Vec<Vec<DnaStrand>> = parity.iter().map(|p| vec![DnaStrand::from_packed_bytes(p)]).collect();
        let mut read: Vec<Vec<DnaStrand>> = strands.iter().map(|s| vec![s.clone()]).collect();
        read.swap(5, 14);
        read.swap(11, 14);
        read[3].clear();
        let limit = RetryLimit { work: RETRY_WORK, per_check: 0, spare: 0 };
        let retried = retry_decode_within(&read, &parity, StrandLayout::new(config, &lengths), limit, |slots, _| {
            let strands: Vec<DnaStrand> = slots.iter().flatten().map(|strand| strand.as_ref().clone()).collect();
            codec.decode(&StrandCollection::from_strands(strands, 506)).is_ok_and(|read| read == data)
        });
        assert!(retried.valid, "parity {parity_count}: {retried}");
    }
}

/// A droplet that is too short is wrong whatever it says, and the codec
/// refuses a file with one. Three of them and a lost one are more than the two
/// that every file can spare, and still leave this one enough.
#[test]
fn a_fountain_file_is_read_without_its_short_droplets() {
    let codec = FountainCodec::new(FountainConfig::default());
    let mut rng = StableRng::seed_from_u64(498);
    let data: Vec<u8> = (0..498).map(|_| rng.gen_u8()).collect();
    let strands = codec.encode_accepted(&data, 0, 2, |_| true).unwrap().strands;
    let lengths: Vec<usize> = strands.iter().map(DnaStrand::len).collect();
    let config = RsConfig::new(3).with_bases_per_symbol(4);
    let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), 4)).collect();
    let parity = ReedSolomon::new(config).encode_block(&rows).unwrap();
    let mut parity: Vec<Vec<DnaStrand>> = parity.iter().map(|p| vec![DnaStrand::from_packed_bytes(p)]).collect();
    parity[1].clear();
    let limit = RetryLimit { work: RETRY_WORK, per_check: 0, spare: strands.len() - codec.strands_needed(498, strands.len()) };
    let mut read_all = |wrong: &dyn Fn(&DnaStrand, &mut StableRng) -> DnaStrand| {
        let mut read: Vec<Vec<DnaStrand>> = strands.iter().map(|s| vec![s.clone()]).collect();
        read[2].clear();
        for i in [5, 17, 30] {
            read[i] = vec![wrong(&strands[i], &mut rng)];
        }
        let retried = retry_decode_within(&read, &parity, StrandLayout::new(config, &lengths), limit, |slots, _| {
            let strands: Vec<DnaStrand> = slots.iter().flatten().map(|strand| strand.as_ref().clone()).collect();
            codec.decode(&StrandCollection::from_strands(strands, 498)).is_ok_and(|read| read == data)
        });
        assert!(retried.valid, "{retried}");
    };
    read_all(&|strand, _| DnaStrand::new(strand.bases()[..strand.len() - 2].to_vec()));
    // As long as they should be, the others show them.
    read_all(&|strand, rng| random_strand(rng, strand.len()));
}

/// Nine wrong droplets in one stripe of a file of 50 KB, where parity 8
/// corrects seven: it has 4,689, more than the decoder checks against each
/// other, and enough without the stripe. At parity 2 the stripe can come out
/// as another codeword, and nothing shows which it is. In smaller files the
/// decoder tells the wrong ones itself.
#[test]
fn a_fountain_file_is_read_without_a_stripe_past_correction() {
    let codec = FountainCodec::new(FountainConfig::default());
    let mut rng = StableRng::seed_from_u64(20);
    for (size, parity_count, wrong) in [(50_000, 8, 9), (50_000, 2, 5), (20_000, 8, 9), (5_000, 2, 4)] {
        let data: Vec<u8> = (0..size).map(|_| rng.gen_u8()).collect();
        let strands = codec.encode_accepted(&data, 0, 2, |_| true).unwrap().strands;
        let lengths: Vec<usize> = strands.iter().map(DnaStrand::len).collect();
        let config = RsConfig::new(parity_count).with_bases_per_symbol(4);
        let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), 4)).collect();
        let parity = ReedSolomon::new(config).encode_block(&rows).unwrap();
        let parity: Vec<Vec<DnaStrand>> = parity.iter().map(|p| vec![DnaStrand::from_packed_bytes(p)]).collect();
        let mut read: Vec<Vec<DnaStrand>> = strands.iter().map(|s| vec![s.clone()]).collect();
        for i in 0..wrong {
            read[7 + 23 * i] = vec![random_strand(&mut rng, lengths[0])];
        }
        let mut checks = 0;
        let limit = RetryLimit { work: RETRY_WORK, per_check: 0, spare: strands.len() - codec.strands_needed(size, strands.len()) };
        let retried = retry_decode_within(&read, &parity, StrandLayout::new(config, &lengths), limit, |slots, _| {
            checks += 1;
            let strands: Vec<DnaStrand> = slots.iter().flatten().map(|strand| strand.as_ref().clone()).collect();
            codec.decode(&StrandCollection::from_strands(strands, size)).is_ok_and(|read| read == data)
        });
        assert!(retried.valid, "{size} bytes: {retried}");
        assert!(checks <= if size > 20_000 { 2 + strands.len().div_ceil(248) } else { 2 }, "{size} bytes: {checks} checks");
    }
}

/// Sets of the droplets that were read, some left out at random: the search
/// for the wrong ones before droplets were checked against each other.
fn a_set_at_random_is_right(read: &Slots, spare: usize, is_right: impl Fn(&[DnaStrand]) -> bool) -> bool {
    let mut arrived: Vec<usize> = (0..read.len()).filter(|&i| read[i].is_some()).collect();
    let most = (arrived.len() + spare).saturating_sub(read.len());
    let mut rng = StableRng::seed_from_u64(0);
    most >= 2
        && (0..1_000).any(|_| {
            let mut some = read.clone();
            for at in 0..rng.gen_range(2..most + 1) {
                let other = rng.gen_range(at..arrived.len());
                arrived.swap(at, other);
                some[arrived[at]] = None;
            }
            is_right(&some.into_iter().flatten().collect::<Vec<_>>())
        })
}

/// Files of 1 to 300 bytes have 3 to 40 droplets, and in the smallest three
/// wrong ones are no minority: checked against each other they do not show.
/// The hash still tells a set without them. `NUCLE_RETRY_CASES` sets how many
/// files a longer run tries.
#[test]
fn a_small_fountain_file_is_read_whichever_droplets_are_wrong() {
    let cases: usize = std::env::var("NUCLE_RETRY_CASES").ok().and_then(|n| n.parse().ok()).unwrap_or(400);
    let codec = FountainCodec::new(FountainConfig::default());
    let mut rng = StableRng::seed_from_u64(54);
    let (mut before, mut now, mut lost) = (0, 0, Vec::new());
    for case in 0..cases {
        let size = [20, 45, 70, rng.gen_range(1..301)][case % 4];
        let parity_count = [0, 2, 4][case / 4 % 3];
        let data: Vec<u8> = (0..size).map(|_| rng.gen_u8()).collect();
        let strands = codec.encode_accepted(&data, 0, 2, |_| true).unwrap().strands;
        let rows: Vec<Vec<u8>> = strands.iter().map(|s| pack_bases(s.bases(), 4)).collect();
        let config = RsConfig::new(parity_count).with_bases_per_symbol(4);
        let parity: Vec<Vec<DnaStrand>> = match parity_count {
            0 => Vec::new(),
            _ => ReedSolomon::new(config).encode_block(&rows).unwrap().iter().map(|p| vec![DnaStrand::from_packed_bytes(p)]).collect(),
        };
        // Other bases throughout, the same ten in each, one other base, or the
        // same error in each: in any of them, or in the first.
        let mut read: Slots = strands.iter().cloned().map(Some).collect();
        let wrong = rng.gen_range(1..5).min(read.len());
        let kind = case / 12 % 5;
        let at = rng.gen_range(32..86);
        for n in 0..wrong {
            let i = if kind == 4 { n } else { rng.gen_range(0..read.len()) };
            let mut bases = strands[i].bases().to_vec();
            match kind {
                0 | 4 => bases = random_strand(&mut rng, bases.len()).bases().to_vec(),
                1 => bases[at..at + 10].copy_from_slice(DnaStrand::from_str("ACGTACGTAC").unwrap().bases()),
                2 => bases[32 + rng.gen_range(0..64)] = Nucleotide::ALL[rng.gen_range(0..4)],
                _ => bases[at] = Nucleotide::from_bits(bases[at].to_bits() ^ 2).unwrap(),
            }
            read[i] = Some(DnaStrand::new(bases));
        }

        let is_right = |strands: &[DnaStrand], many: bool| {
            codec.decode_right(&StrandCollection::from_strands(strands.to_vec(), size), many, &|read| read == data).is_some()
        };
        let spare = strands.len() - codec.strands_needed(size, strands.len());
        let read_before = a_set_at_random_is_right(&read, spare, |strands| is_right(strands, true));
        let groups: Vec<Vec<DnaStrand>> = read.into_iter().map(Vec::from_iter).collect();
        let lengths: Vec<usize> = strands.iter().map(DnaStrand::len).collect();
        let limit = RetryLimit { work: RETRY_WORK, per_check: 0, spare };
        let retried = retry_decode_within(&groups, &parity, StrandLayout::new(config, &lengths), limit, |slots, many| {
            is_right(&slots.iter().flatten().map(|strand| strand.as_ref().clone()).collect::<Vec<_>>(), many)
        });
        if read_before && !retried.valid {
            lost.push(format!("case {case}: {size} bytes, {} droplets, {wrong} wrong, kind {kind}, parity {parity_count}; {retried}", strands.len()));
        }
        before += usize::from(read_before);
        now += usize::from(retried.valid);
    }
    println!("of {cases} damaged files, sets at random read {before} and {now} are read");
    assert!(lost.is_empty(), "{} files are read by sets at random and not now:\n{}", lost.len(), lost[..lost.len().min(10)].join("\n"));
    assert!(before > cases / 2, "{before} of {cases} say little");
}
