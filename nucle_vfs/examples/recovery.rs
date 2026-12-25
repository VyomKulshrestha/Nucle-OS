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
//! `dna_read` sorts the reads by what is in them. `--labelled` gives it the
//! number of the strand each read is of instead, which a sequencer does not
//! give, to see what the sorting costs.
//!
//! Every run stores `--size` bytes in a pool of its own and reads them back;
//! run `i` uses the same bytes and the same noise seed (`--seed` and `i`) for
//! every row. Each row gives the files that came back, with a 95% Wilson
//! interval.
//!
//! The bytes are random. `--content random,line,table,json,zeros` takes other
//! kinds as well, each a row: one line of text again and again, a table drawn
//! with lines, JSON records and zeros, another of each kind for every run but
//! the zeros. `--file F` takes a piece of a file, from another place in every
//! run. A text in HEDGES against random bytes:
//!
//! ```bash
//! cargo run --release -p nucle_vfs --example recovery -- --codec hedges \
//!     --channel nanopore --copies 1000 --parity 8 --size 6000 --runs 100 \
//!     --content random,line,table,json --file README.md
//! ```

use nucle_codec::stable_rng::StableRng;
use nucle_synth::noise::SimulationConfig;
use nucle_synth::profiles::HardwareProfile;
use nucle_vfs::syscall::{CodecKind, NucleOS};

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

/// `size` bytes of a kind, others for each run.
fn content(kind: &str, size: usize, run: u64) -> Vec<u8> {
    let mut rng = StableRng::seed_from_u64(0xB17E5 ^ run);
    match kind {
        "random" => (0..size).map(|_| rng.gen_u8()).collect(),
        "line" => {
            let words = ["request", "served", "in", "12 ms", "from", "cache", "node", "retry", "ok", "warning:"];
            let line: Vec<&str> = (0..rng.gen_range(2..9)).map(|_| words[rng.gen_range(0..words.len())]).collect();
            format!("2026-12-25 10:{:02}:00 INFO {}\n", rng.gen_range(0..60), line.join(" ")).bytes().cycle().take(size).collect()
        }
        "table" => {
            let line = "═".repeat(rng.gen_range(20..40));
            (0..).flat_map(|i| format!("╔{line}╗\n║ Files: {i:>width$} ║\n╚{line}╝\n", width = line.chars().count() - 9).into_bytes()).take(size).collect()
        }
        "json" => {
            let first = rng.gen_range(0..100_000);
            (first..).flat_map(|id| format!("{{\"id\": {id}, \"name\": \"sample {}\", \"value\": {}, \"ok\": true}},\n", id % 7, id * 31 % 1_000).into_bytes()).take(size).collect()
        }
        "zeros" => vec![0; size],
        file => {
            let all = std::fs::read(file).unwrap_or_else(|why| panic!("there is no content '{file}', and no such file: {why}"));
            assert!(all.len() >= size, "{file} has {} bytes, and --size asks for {size}", all.len());
            let from = rng.gen_range(0..all.len() - size + 1);
            all[from..from + size].to_vec()
        }
    }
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

    let labelled = args.iter().any(|a| a == "--labelled");
    println!("{size} bytes, {runs} runs a row, reads sorted by {}\n", if labelled { "labels" } else { "what is in them" });
    let of_files = if args.iter().any(|a| a == "--file") { option("--file", "") } else { Vec::new() };
    let kinds = option("--content", if of_files.is_empty() { "random" } else { "" });
    let contents: Vec<String> = kinds.into_iter().filter(|kind| !kind.is_empty()).chain(of_files).collect();
    println!("| Channel | Reads per strand | Codec | Parity | Copies | Content | Files back | 95% interval |");
    println!("|---|---:|---|---:|---:|---|---:|---:|");
    for channel in option("--channel", "illumina") {
        for reads in option("--reads", "10") {
            for codec in option("--codec", "ternary") {
                let copies = option("--copies", "1000,10");
                let rows = option("--parity", "2").into_iter().flat_map(|p| copies.iter().map(move |c| (p.clone(), c.clone())));
                for ((parity, copies), kind_of_file) in rows.flat_map(|row| contents.iter().map(move |kind| (row.clone(), kind))) {
                    let kind = CodecKind::from_codec_name(&codec).unwrap_or_else(|| panic!("no codec is called {codec}"));
                    let coverage: u32 = reads.parse().expect("--reads takes numbers");
                    let molecules: f64 = copies.parse().expect("--copies takes numbers");
                    let mut planned = 0;
                    // One file after the other: reading one uses every core
                    // already, and a HEDGES search takes tens of megabytes.
                    let one = |run: u64| {
                        let data = content(kind_of_file, size, run);
                        let mut os = NucleOS::new(10).with_noise(SimulationConfig::realistic(profile(&channel), coverage, seed + run).with_copies(molecules));
                        os.labelled_reads = labelled;
                        let parity = if parity == "planned" {
                            let plan = os.plan_parity(&data, kind, 1e-3)?;
                            planned += plan.parity;
                            plan.parity
                        } else {
                            parity.parse().map_err(|e| format!("--parity: {e}"))?
                        };
                        os.dna_write_with_codec("f", &data, parity, kind)?;
                        Ok::<bool, String>(os.dna_read("f").is_ok_and(|read| read == data))
                    };
                    let back: Vec<Result<bool, String>> = (0..runs as u64).map(one).collect();
                    let parity = if parity == "planned" { format!("planned, {:.0}", planned as f64 / runs as f64) } else { parity };
                    match back.iter().find_map(|run| run.as_ref().err()) {
                        Some(why) => println!("| {channel} | {reads} | {codec} | {parity} | {copies} | {kind_of_file} | {why} | |"),
                        None => {
                            let hits = back.iter().filter(|run| **run == Ok(true)).count();
                            let (low, high) = interval(hits, runs);
                            println!("| {channel} | {reads} | {codec} | {parity} | {copies} | {kind_of_file} | {hits} / {runs} | {low:.0}-{high:.0}% |");
                        }
                    }
                }
            }
        }
    }
}
