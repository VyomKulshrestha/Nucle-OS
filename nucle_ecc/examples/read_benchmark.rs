//! Score this workspace's decoders on one prepared dataset of the read
//! benchmark (docs/benchmark.md).
//!
//! ```text
//! cargo run --release -p nucle_ecc --example read_benchmark -- <prepared folder>
//!     [--out FILE.json] [--threads N] [--caps all,1,2,3,5,10,20] [--seed N] [--idle]
//! ```
//!
//! The folder holds `Centers.txt` and `Clusters.txt` in the layout of the
//! Clustered Nanopore Reads dataset, and `dataset.json`, which
//! `scripts/benchmark/adapters.py` writes and which is copied into the result.
//! Prints a Markdown table; `--out` also writes everything as JSON. If that
//! file already holds scores of the same dataset at the same seed, the new
//! rows are added to it, so a large dataset can be scored one cap at a time.
//! `--idle` says that nothing else was running, which is what it takes for
//! the times to be worth quoting; without it they are marked as not.

use nucle_ecc::benchmark::{score, shared_kmer_share, ClusterReader, Score, CAPS, SAMPLE_SEED, SHARED_K};
use nucle_ecc::realdata::parse_sequences;
use serde_json::{json, Value};
use std::fs::File;
use std::io::BufReader;
use std::path::PathBuf;

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2);
}

fn main() {
    let mut folder: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut caps: Vec<Option<usize>> = std::iter::once(None).chain(CAPS.map(Some)).collect();
    let mut seed = SAMPLE_SEED;
    let mut idle = false;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| fail(&format!("{arg} needs a value")));
        match arg.as_str() {
            "--out" => out = Some(value().into()),
            "--threads" => threads = value().parse().unwrap_or_else(|_| fail("--threads needs a number")),
            "--seed" => seed = value().parse().unwrap_or_else(|_| fail("--seed needs a number")),
            "--idle" => idle = true,
            "--caps" => {
                caps = value()
                    .split(',')
                    .map(|c| match c {
                        "all" => None,
                        c => Some(c.parse().unwrap_or_else(|_| fail("--caps needs numbers, or all, separated by commas"))),
                    })
                    .collect();
            }
            _ if folder.is_none() && !arg.starts_with("--") => folder = Some(arg.into()),
            _ => fail(&format!("unexpected argument {arg}")),
        }
    }
    let folder = folder.unwrap_or_else(|| fail("usage: read_benchmark <prepared folder> [--out FILE.json] [--threads N] [--caps all,1,2] [--seed N] [--idle]"));
    let path = |name: &str| folder.join(name);
    let read = |name: &str| std::fs::read_to_string(path(name)).unwrap_or_else(|e| fail(&format!("{}: {e}", path(name).display())));
    let open = |name: &str| BufReader::new(File::open(path(name)).unwrap_or_else(|e| fail(&format!("{}: {e}", path(name).display()))));
    let dataset: Value = serde_json::from_str(&read("dataset.json")).unwrap_or_else(|e| fail(&format!("dataset.json: {e}")));
    let shared = {
        let (references, _) = parse_sequences(&read("Centers.txt"), false).unwrap_or_else(|e| fail(&format!("Centers.txt: {e}")));
        shared_kmer_share(references.iter(), SHARED_K)
    };
    if let Some(warning) = dataset["warning"].as_str() {
        eprintln!("WARNING: {warning}");
    }

    let clusters = ClusterReader::new(open("Centers.txt"), open("Clusters.txt")).enumerate().map(|(i, cluster)| {
        if i > 0 && i % 10_000 == 0 {
            eprintln!("{i} strands");
        }
        cluster
    });
    let outcome = score(clusters, &caps, seed, threads).unwrap_or_else(|e| fail(&e.to_string()));
    let raw = outcome.raw_error();
    let mut scores = outcome.scores;
    let Some(first) = scores.first() else { fail("no caps given") };
    println!("## {}\n", dataset["title"].as_str().unwrap_or("untitled dataset"));
    println!(
        "{} strands, {} with a read, {:.3}% raw error, {:.2}% of {SHARED_K}-mers shared between strands\n",
        first.strands,
        first.strands_with_reads,
        raw * 100.0,
        shared * 100.0,
    );
    println!("| Reads per strand | Decoder | Reads | Recovered, of strands read | Recovered, of all strands | Errors left per base | Decoding, thread-seconds |");
    println!("|---|---|---:|---:|---:|---:|---:|");
    for s in &scores {
        println!(
            "| {} | {} | {} | {:.2}% | {:.2}% | {:.4}% | {:.1}{} |",
            s.cap.map_or("all".into(), |c| format!("at most {c}")),
            s.decoder.label(),
            s.reads,
            s.recovered_of_read() * 100.0,
            s.recovered_of_all() * 100.0,
            s.residual_error() * 100.0,
            s.decode_seconds,
            if idle { "" } else { " (machine not idle)" },
        );
    }

    let Some(out) = out else { return };
    if let Some(earlier) = std::fs::read_to_string(&out).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
        if earlier["dataset"] != dataset || earlier["seed"] != json!(seed) {
            fail(&format!("{} holds scores of another dataset or seed; not overwriting it", out.display()));
        }
        idle &= earlier["idle_machine"] == json!(true);
        let kept: Vec<Score> = serde_json::from_value(earlier["scores"].clone()).unwrap_or_else(|e| fail(&format!("{}: {e}", out.display())));
        scores.extend(kept.into_iter().filter(|k| scores.iter().all(|s| (s.cap, s.decoder) != (k.cap, k.decoder))).collect::<Vec<_>>());
    }
    // All reads first, then by cap.
    scores.sort_by_key(|s| (s.cap.is_some(), s.cap));
    let result = json!({
        "dataset": dataset,
        "raw_error": raw,
        "shared_16mers": shared,
        "seed": seed,
        "threads": threads,
        "idle_machine": idle,
        "scores": scores,
    });
    let text = serde_json::to_string_pretty(&result).expect("the result is plain data") + "\n";
    std::fs::write(&out, text).unwrap_or_else(|e| fail(&format!("{}: {e}", out.display())));
}
