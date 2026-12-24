//! How often a file comes back through a simulated channel.
//!
//! ```bash
//! cargo run --release -p nucle_vfs --example recovery -- \
//!     --codec hedges --channel array-lofi --reads 3 --parity 0,16,planned --runs 100
//! ```
//!
//! Each row is given at 1,000 and at 10 copies of each strand, unless
//! `--copies` says otherwise.
//!
//! Every run stores `--size` random bytes in a pool of its own and reads
//! them back; run `i` uses the same bytes and the same noise seed for every
//! row. Each row gives the files that came back, with a 95% Wilson interval.

use nucle_codec::stable_rng::StableRng;
use nucle_ecc::parallel::parallel_map;
use nucle_synth::noise::SimulationConfig;
use nucle_synth::profiles::HardwareProfile;
use nucle_vfs::syscall::{CodecKind, NucleOS};
use std::sync::atomic::{AtomicUsize, Ordering};

fn profile(name: &str) -> HardwareProfile {
    match name {
        "illumina" => HardwareProfile::Illumina,
        "nanopore" => HardwareProfile::OxfordNanopore,
        "nanopore-sup" => HardwareProfile::OxfordNanoporeSup,
        "twist" => HardwareProfile::TwistBioscience,
        "idt" => HardwareProfile::Idt,
        "array-hifi" => HardwareProfile::ArrayHighFidelity,
        "array-lofi" => HardwareProfile::ArrayLowFidelity,
        _ => panic!("no channel is called {name}"),
    }
}

/// The 95% Wilson score interval for `hits` in `runs`, as percentages.
fn interval(hits: usize, runs: usize) -> (f64, f64) {
    let (n, p, z2) = (runs as f64, hits as f64 / runs as f64, 1.96f64 * 1.96);
    let centre = p + z2 / (2.0 * n);
    let half = (z2 * (p * (1.0 - p) / n + z2 / (4.0 * n * n))).sqrt();
    let end = |x: f64| 100.0 * (x / (1.0 + z2 / n)).clamp(0.0, 1.0);
    (end(centre - half), end(centre + half))
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let option = |name: &str, default: &str| -> Vec<String> {
        let at = args.iter().position(|a| a == name);
        let value = at.map_or(default, |i| args.get(i + 1).unwrap_or_else(|| panic!("{name} needs a value")));
        value.split(',').map(str::to_string).collect()
    };
    let number = |name: &str, default: &str| -> usize { option(name, default)[0].parse().unwrap_or_else(|e| panic!("{name}: {e}")) };
    let (size, runs, seed) = (number("--size", "1000"), number("--runs", "20"), number("--seed", "1000") as u64);

    println!("{size} bytes, {runs} runs a row\n");
    println!("| Channel | Reads per strand | Codec | Parity | Copies | Files back | 95% interval |");
    println!("|---|---:|---|---:|---:|---:|---:|");
    for channel in option("--channel", "illumina") {
        for reads in option("--reads", "10") {
            for codec in option("--codec", "ternary") {
                for (parity, copies) in option("--parity", "2").iter().flat_map(|p| option("--copies", "1000,10").into_iter().map(move |c| (p.clone(), c))) {
                    let kind = CodecKind::from_codec_name(&codec).unwrap_or_else(|| panic!("no codec is called {codec}"));
                    let coverage: u32 = reads.parse().expect("--reads takes numbers");
                    let molecules: f64 = copies.parse().expect("--copies takes numbers");
                    let numbers: Vec<u64> = (0..runs as u64).collect();
                    let planned = AtomicUsize::new(0);
                    let back = parallel_map(&numbers, |&run| {
                        let mut rng = StableRng::seed_from_u64(0xB17E5 ^ run);
                        let data: Vec<u8> = (0..size).map(|_| rng.gen_u8()).collect();
                        let mut os = NucleOS::new(10).with_noise(SimulationConfig::realistic(profile(&channel), coverage, seed + run).with_copies(molecules));
                        let parity = if parity == "planned" {
                            let plan = os.plan_parity(&data, kind, 1e-3)?;
                            planned.fetch_add(plan.parity, Ordering::Relaxed);
                            plan.parity
                        } else {
                            parity.parse().map_err(|e| format!("--parity: {e}"))?
                        };
                        os.dna_write_with_codec("f", &data, parity, kind)?;
                        Ok::<bool, String>(os.dna_read("f").is_ok_and(|read| read == data))
                    });
                    let parity = if parity == "planned" { format!("planned, {:.0}", planned.into_inner() as f64 / runs as f64) } else { parity };
                    match back.iter().find_map(|run| run.as_ref().err()) {
                        Some(why) => println!("| {channel} | {reads} | {codec} | {parity} | {copies} | {why} | |"),
                        None => {
                            let hits = back.iter().filter(|run| **run == Ok(true)).count();
                            let (low, high) = interval(hits, runs);
                            println!("| {channel} | {reads} | {codec} | {parity} | {copies} | {hits} / {runs} | {low:.0}-{high:.0}% |");
                        }
                    }
                }
            }
        }
    }
}
