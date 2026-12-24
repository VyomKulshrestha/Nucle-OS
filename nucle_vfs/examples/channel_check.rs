//! A real pool of strands beside the simulated one.
//!
//! ```bash
//! cargo run --release -p nucle_vfs --example channel_check -- \
//!     --pool path/to/prepared/pool --made array-lofi --read array-lofi --copies 21.3
//! ```
//!
//! `--made` names the synthesis and `--read` the instrument, by profile.
//! `--rates 30.6,12.7,21.0` scales the instrument's substitutions, insertions
//! and deletions so that the reads have these per 1,000 bases, to see what of
//! a difference is the error rate.
//!
//! With `--undiluted path/to/pool` the reads are of a dilution of that pool,
//! and the molecules each strand had in it are counted instead: two reads of
//! one molecule share the insertions it was made with, so how often reads
//! share them, over how often they do in the undiluted pool, says how many
//! molecules there were. Strands without a read play no part in it. Where
//! substitutions are shared less often than insertions, the others were made
//! after the molecules were taken, or in reading.
//!
//! The folder holds `Centers.txt` and `Clusters.txt` in the layout of
//! Microsoft's Clustered Nanopore Reads. The strands in it are sent through
//! the simulated channel at the pool's own number of reads per strand, and
//! both sets of reads are measured and decoded by the same code. Intervals
//! are 95%: Wilson's for shares of strands, a bootstrap over strands for
//! errors. Reads past 30 for a strand are counted but not looked at.

use nucle_codec::base::DnaStrand;
use nucle_codec::stable_rng::StableRng;
use nucle_ecc::parallel::parallel_map;
use nucle_ecc::pipeline::vote_groups_of_lengths;
use nucle_synth::molecules::{sequence, Instrument, Run};
use nucle_synth::noise::SimulationConfig;
use nucle_synth::profiles::HardwareProfile;
use std::fs::File;
use std::io::{BufRead, BufReader};

const KEPT: usize = 30;
const CAPS: [usize; 5] = [1, 3, 5, 10, KEPT];
/// Reads of a strand that are aligned and compared with each other.
const ALIGNED: usize = 12;
/// Strands decoded at each cap.
const DECODED: usize = 3_000;
const RESAMPLES: usize = 200;

/// The reads of one strand that are kept, and how many there were.
#[derive(Default, Clone)]
struct Cluster {
    kept: Vec<DnaStrand>,
    count: usize,
}

impl Cluster {
    /// Keeps a uniform sample.
    fn add(&mut self, read: impl FnOnce() -> Option<DnaStrand>, rng: &mut StableRng) {
        self.count += 1;
        let slot = if self.kept.len() < KEPT { self.kept.len() } else { rng.gen_range(0..self.count) };
        if slot < KEPT {
            match read() {
                Some(read) if slot == self.kept.len() => self.kept.push(read),
                Some(read) => self.kept[slot] = read,
                None => self.count -= 1,
            }
        }
    }

    fn shuffle(&mut self, rng: &mut StableRng) {
        for last in (1..self.kept.len()).rev() {
            self.kept.swap(last, rng.gen_range(0..last + 1));
        }
    }
}

/// An edit that turns a strand into a read: its kind (0 substitution, 1
/// insertion, 2 deletion), where, and the base put there.
type Edit = (u8, usize, u8);

fn edits(strand: &DnaStrand, read: &DnaStrand) -> Vec<Edit> {
    let (r, q) = (strand.bases(), read.bases());
    let width = q.len() + 1;
    let mut cost = vec![0u16; (r.len() + 1) * width];
    for (j, c) in cost.iter_mut().take(width).enumerate() {
        *c = j as u16;
    }
    for i in 1..=r.len() {
        cost[i * width] = i as u16;
        for j in 1..width {
            let across = cost[(i - 1) * width + j - 1] + u16::from(r[i - 1] != q[j - 1]);
            cost[i * width + j] = across.min(cost[(i - 1) * width + j] + 1).min(cost[i * width + j - 1] + 1);
        }
    }
    let (mut i, mut j, mut out) = (r.len(), q.len(), Vec::new());
    while i > 0 || j > 0 {
        let here = cost[i * width + j];
        if i > 0 && j > 0 && here == cost[(i - 1) * width + j - 1] + u16::from(r[i - 1] != q[j - 1]) {
            if r[i - 1] != q[j - 1] {
                out.push((0, i - 1, q[j - 1].to_bits()));
            }
            (i, j) = (i - 1, j - 1);
        } else if i > 0 && here == cost[(i - 1) * width + j] + 1 {
            // In a run of one base any of them may be the one that is gone.
            let first = (0..i).rev().take_while(|&p| r[p] == r[i - 1]).last().unwrap_or(i - 1);
            out.push((2, first, 0));
            i -= 1;
        } else {
            out.push((1, i, q[j - 1].to_bits()));
            j -= 1;
        }
    }
    out
}

/// What one strand adds to the figures.
#[derive(Default, Clone)]
struct Tally {
    bases: f64,
    reads: f64,
    /// Errors by kind; reads with none, and with ten or more.
    kinds: [f64; 3],
    exact: f64,
    broken: f64,
    /// Errors met in pairs of its reads, by kind: all, and those both have.
    met: [f64; 3],
    shared: [f64; 3],
}

fn tally(strand: &DnaStrand, cluster: &Cluster) -> Tally {
    let sample: Vec<Vec<Edit>> = cluster.kept.iter().take(ALIGNED).map(|read| edits(strand, read)).collect();
    let mut t = Tally::default();
    if sample.is_empty() {
        return t;
    }
    // Each read stands for as many as were not looked at.
    let weight = cluster.count as f64 / sample.len() as f64;
    for (i, read) in sample.iter().enumerate() {
        t.reads += weight;
        t.bases += weight * strand.len() as f64;
        t.exact += if read.is_empty() { weight } else { 0.0 };
        t.broken += if read.len() >= 10 { weight } else { 0.0 };
        for edit in read {
            t.kinds[edit.0 as usize] += weight;
        }
        if read.len() < 10 {
            for other in sample.iter().enumerate().filter(|(j, o)| *j != i && o.len() < 10).map(|(_, o)| o) {
                for edit in read {
                    t.met[edit.0 as usize] += 1.0;
                    t.shared[edit.0 as usize] += f64::from(u8::from(other.contains(edit)));
                }
            }
        }
    }
    t
}

/// A figure and its 95% interval.
type Figure = (f64, f64, f64);

fn wilson(hits: usize, of: usize) -> Figure {
    let (n, p, z2) = (of as f64, hits as f64 / of as f64, 1.96f64 * 1.96);
    let (centre, half) = (p + z2 / (2.0 * n), (z2 * (p * (1.0 - p) / n + z2 / (4.0 * n * n))).sqrt());
    (100.0 * p, 100.0 * (centre - half) / (1.0 + z2 / n), 100.0 * (centre + half) / (1.0 + z2 / n))
}

fn bootstrap(tallies: &[Tally], figure: impl Fn(&[&Tally]) -> f64) -> Figure {
    let mut rng = StableRng::seed_from_u64(1);
    let all: Vec<&Tally> = tallies.iter().collect();
    let mut again: Vec<f64> = (0..RESAMPLES)
        .map(|_| {
            let drawn: Vec<&Tally> = (0..all.len()).map(|_| all[rng.gen_range(0..all.len())]).collect();
            figure(&drawn)
        })
        .collect();
    again.sort_by(f64::total_cmp);
    (figure(&all), again[RESAMPLES * 25 / 1000], again[RESAMPLES * 975 / 1000 - 1])
}

fn total(tallies: &[&Tally], of: impl Fn(&Tally) -> f64) -> f64 {
    tallies.iter().map(|t| of(t)).sum()
}

fn figures(strands: &[DnaStrand], clusters: &[Cluster]) -> Vec<(String, Figure)> {
    let mut rows: Vec<(String, Figure)> = Vec::new();
    let n = strands.len();
    let mean = clusters.iter().map(|c| c.count).sum::<usize>() as f64 / n as f64;
    rows.push(("strands without a read, %".into(), wilson(clusters.iter().filter(|c| c.count == 0).count(), n)));
    for part in [0.1, 0.25, 0.5] {
        let few = clusters.iter().filter(|c| (c.count as f64) < part * mean).count();
        rows.push((format!("strands with under {part} of the average reads, %"), wilson(few, n)));
    }
    let many = clusters.iter().filter(|c| c.count as f64 > 2.0 * mean).count();
    rows.push(("strands with over twice the average, %".into(), wilson(many, n)));

    let pairs: Vec<(&DnaStrand, &Cluster)> = strands.iter().zip(clusters).collect();
    let tallies = parallel_map(&pairs, |(strand, cluster)| tally(strand, cluster));
    for (kind, name) in ["substitutions", "insertions", "deletions"].iter().enumerate() {
        rows.push((format!("{name} per 1,000 bases"), bootstrap(&tallies, |t| 1000.0 * total(t, |t| t.kinds[kind]) / total(t, |t| t.bases))));
    }
    rows.push(("reads without an error, %".into(), bootstrap(&tallies, |t| 100.0 * total(t, |t| t.exact) / total(t, |t| t.reads))));
    rows.push(("reads with ten errors or more, %".into(), bootstrap(&tallies, |t| 100.0 * total(t, |t| t.broken) / total(t, |t| t.reads))));
    for (kind, name) in ["substitution", "insertion", "deletion"].iter().enumerate() {
        rows.push((format!("a read's {name} is in another of its strand, %"), bootstrap(&tallies, |t| 100.0 * total(t, |t| t.shared[kind]) / total(t, |t| t.met[kind]))));
    }

    let step = (n / DECODED).max(1);
    let chosen: Vec<usize> = (0..n).step_by(step).take(DECODED).collect();
    for cap in CAPS {
        let groups: Vec<Vec<DnaStrand>> = chosen.iter().map(|&i| clusters[i].kept.iter().take(cap).cloned().collect()).collect();
        let lengths: Vec<usize> = chosen.iter().map(|&i| strands[i].len()).collect();
        let right = vote_groups_of_lengths(&groups, &lengths).iter().zip(&chosen).filter(|(v, &i)| v.as_ref().is_some_and(|v| v.sequence == strands[i])).count();
        rows.push((format!("strands right from at most {cap} reads, %"), wilson(right, chosen.len())));
    }
    rows
}

fn profile(name: &str) -> HardwareProfile {
    match name {
        "twist" => HardwareProfile::TwistBioscience,
        "illumina" => HardwareProfile::Illumina,
        "nanopore" => HardwareProfile::OxfordNanopore,
        "nanopore-sup" => HardwareProfile::OxfordNanoporeSup,
        "array-hifi" => HardwareProfile::ArrayHighFidelity,
        "array-lofi" => HardwareProfile::ArrayLowFidelity,
        _ => panic!("no profile is called {name}"),
    }
}

fn open(folder: &str, file: &str) -> BufReader<File> {
    BufReader::with_capacity(1 << 20, File::open(format!("{folder}/{file}")).unwrap_or_else(|e| panic!("{file}: {e}")))
}

fn read_clusters(folder: &str, strands: usize, rng: &mut StableRng) -> Vec<Cluster> {
    let mut clusters = vec![Cluster::default(); strands];
    let mut at = 0;
    for line in open(folder, "Clusters.txt").lines().map_while(Result::ok) {
        match line.trim() {
            "" => {}
            line if line.starts_with('=') => at += 1,
            line => clusters[at - 1].add(|| DnaStrand::from_str(line).ok(), rng),
        }
    }
    // Some files give a strand's reads in an order that says something.
    clusters.iter_mut().for_each(|c| c.shuffle(rng));
    clusters
}

/// Molecules per strand of a diluted pool, from the strands that have 0.7 to
/// 1.4 times the average reads in the pool it was diluted from, and the share
/// of substitutions that sit in the molecules.
fn molecules_per_strand(strands: &[DnaStrand], diluted: &[Cluster], whole: &[Cluster]) -> (Figure, f64) {
    let mean = whole.iter().map(|c| c.count).sum::<usize>() as f64 / strands.len() as f64;
    let usual: Vec<(usize, f64)> = whole.iter().map(|c| c.count as f64 / mean).enumerate().filter(|(_, share)| (0.7..1.4).contains(share)).collect();
    let shared = |clusters: &[Cluster]| {
        let tallies = parallel_map(&usual, |&(i, _)| tally(&strands[i], &clusters[i]));
        [1, 0].map(|kind: usize| bootstrap(&tallies, |t| total(t, |t| t.shared[kind]) / total(t, |t| t.met[kind])))
    };
    let [(background, _, _), (of_substitutions, _, _)] = shared(whole);
    let [(found, low, high), (substitutions, _, _)] = shared(diluted);
    let above = |shared: f64, background: f64| (shared - background) / (1.0 - background);
    // The chance that two reads are of one molecule, if strands got
    // Poisson-distributed numbers of molecules, `copies` on average.
    let one_molecule = |copies: f64| {
        let (mut sum, mut read) = (0.0, 0.0);
        for (_, share) in &usual {
            let mean = copies * share;
            let mut chance = (-mean).exp();
            for n in 1..(mean + 10.0 * mean.sqrt() + 10.0) as usize {
                chance *= mean / n as f64;
                sum += chance / n as f64;
                read += chance;
            }
        }
        sum / read
    };
    let copies = |seen: f64| {
        let target = above(seen, background);
        let (mut few, mut many) = (0.1f64, 600.0f64);
        for _ in 0..40 {
            let middle = (few * many).sqrt();
            if one_molecule(middle) > target { few = middle } else { many = middle }
        }
        few
    };
    ((copies(found), copies(high), copies(low)), above(substitutions, of_substitutions) / above(found, background))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let option = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let folder = option("--pool").expect("--pool names a folder with Centers.txt and Clusters.txt");
    let strands: Vec<DnaStrand> = open(&folder, "Centers.txt").lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()).map(|l| DnaStrand::from_str(l.trim()).expect("a strand of A, C, G and T")).collect();

    let mut rng = StableRng::seed_from_u64(2021);
    let real = read_clusters(&folder, strands.len(), &mut rng);
    if let Some(undiluted) = option("--undiluted") {
        let whole = read_clusters(&undiluted, strands.len(), &mut rng);
        let ((molecules, low, high), in_molecule) = molecules_per_strand(&strands, &real, &whole);
        println!("{folder}: {molecules:.1} molecules per strand ({low:.1}-{high:.1}); {in_molecule:.2} of the substitutions in them");
        return;
    }
    let depth = real.iter().map(|c| c.count).sum::<usize>() as f64 / strands.len() as f64;

    let copies: f64 = option("--copies").map_or(1000.0, |c| c.parse().expect("--copies takes a number"));
    let seed: u64 = option("--seed").map_or(1, |s| s.parse().expect("--seed takes a number"));
    let made = profile(&option("--made").expect("--made names a synthesis"));
    let read = profile(&option("--read").expect("--read names an instrument"));
    let config = SimulationConfig {
        synthesis_profile: made,
        sequencing_profile: read,
        ..SimulationConfig::realistic(read, depth.round().max(1.0) as u32, seed).with_copies(copies)
    };
    let (synthesis, mut instrument) = (made.synthesis(), read.instrument());
    let run = |instrument: &Instrument, rng: &mut StableRng| {
        let mut simulated = vec![Cluster::default(); strands.len()];
        // In parts, since every read takes memory.
        for (part, some) in strands.chunks(500).enumerate() {
            let run = Run { seed: seed ^ (part as u64) << 32, reads: f64::from(config.coverage_depth), copies, breaks_per_nt: 0.0 };
            for read in sequence(some, &synthesis, instrument, run).reads {
                simulated[part * 500 + read.source].add(|| Some(read.sequence), rng);
            }
        }
        simulated
    };
    if let Some(wanted) = option("--rates") {
        let wanted: Vec<f64> = wanted.split(',').map(|r| r.parse().expect("--rates takes three numbers")).collect();
        let first = figures(&strands, &run(&instrument, &mut rng));
        let by = |kind: usize| wanted[kind] / first.iter().find(|(name, _)| name.starts_with(["substitutions", "insertions", "deletions"][kind])).expect("a figure").1 .0;
        instrument.errors.features = instrument.errors.features.with_substitutions_times(by(0));
        instrument.errors.insertion *= by(1);
        instrument.errors.deletion *= by(2);
    }
    let simulated = run(&instrument, &mut rng);

    println!("{folder}: {} strands, {depth:.1} reads per strand; simulated: {}, {copies} copies per strand, read by {}\n", strands.len(), made.name(), read.name());
    println!("| | Real pool | Simulated |\n|---|---:|---:|");
    for ((name, (r, low, high)), (_, (s, s_low, s_high))) in figures(&strands, &real).into_iter().zip(figures(&strands, &simulated)) {
        println!("| {name} | {r:.2} ({low:.2}-{high:.2}) | {s:.2} ({s_low:.2}-{s_high:.2}) |");
    }
}
