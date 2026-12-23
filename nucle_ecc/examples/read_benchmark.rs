//! Score decoders on one prepared dataset of the read benchmark
//! (docs/benchmark.md).
//!
//! ```text
//! cargo run --release -p nucle_ecc --example read_benchmark -- <prepared folder>
//!     [--out FILE.json] [--fates FOLDER] [--threads N] [--caps all,1,2,3,5,10,20] [--seed N] [--version COMMIT] [--idle]
//! read_benchmark <prepared folder> --caps N --export FILE
//! read_benchmark <prepared folder> --caps N --answers FILE --decoder NAME [--version COMMIT] [--seconds S] [--out FILE.json]
//!     [--fates FOLDER]
//! ```
//!
//! The folder holds `Centers.txt` and `Clusters.txt` in the layout of the
//! Clustered Nanopore Reads dataset, and `dataset.json`, which
//! `scripts/benchmark/adapters.py` writes and which is copied into the result.
//! Prints a Markdown table; `--out` also writes everything as JSON. If that
//! file already holds scores of the same dataset at the same seed, the new
//! rows are added to it, so a large dataset can be scored one cap at a time.
//! `--fates` writes, for every row, one character per strand to
//! `FOLDER/<decoder>-<version>-<cap>.txt`: 1 for exact, 0 for wrong, - for no
//! reads. `scripts/benchmark/pairs.py` compares decoders with them.
//! `--version` goes into every row, to say which code it came from.
//! `--idle` says that nothing else was running, which is what it takes for
//! the times to be worth quoting; without it they are marked as not.
//!
//! The other two forms let another program take part on the same reads:
//! `--export` writes the reads a cap keeps, laid out like `Clusters.txt`, and
//! `--answers` scores what the program made of them, one strand a line in the
//! same order, an empty line where it gave none.

use nucle_codec::base::DnaStrand;
use nucle_ecc::benchmark::{kept_reads, score, score_answers, shared_kmer_share, ClusterReader, Score, CAPS, SAMPLE_SEED, SHARED_K};
use nucle_ecc::realdata::parse_sequences;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

fn fail(message: &str) -> ! {
    eprintln!("{message}");
    std::process::exit(2);
}

/// The value, or the end of the program with a message naming `what`.
fn need<T, E: std::fmt::Display>(result: Result<T, E>, what: impl std::fmt::Display) -> T {
    result.unwrap_or_else(|e| fail(&format!("{what}: {e}")))
}

fn open(path: &Path) -> BufReader<File> {
    BufReader::new(need(File::open(path), path.display()))
}

struct Options {
    folder: PathBuf,
    out: Option<PathBuf>,
    export: Option<PathBuf>,
    fates: Option<PathBuf>,
    answers: Option<PathBuf>,
    decoder: Option<String>,
    version: String,
    seconds: f64,
    threads: usize,
    caps: Vec<Option<usize>>,
    seed: u64,
    idle: bool,
}

fn options() -> Options {
    let mut o = Options {
        folder: PathBuf::new(),
        out: None,
        export: None,
        fates: None,
        answers: None,
        decoder: None,
        version: String::new(),
        seconds: 0.0,
        threads: std::thread::available_parallelism().map_or(1, |n| n.get()),
        caps: std::iter::once(None).chain(CAPS.map(Some)).collect(),
        seed: SAMPLE_SEED,
        idle: false,
    };
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_else(|| fail(&format!("{arg} needs a value")));
        match arg.as_str() {
            "--out" => o.out = Some(value().into()),
            "--export" => o.export = Some(value().into()),
            "--fates" => o.fates = Some(value().into()),
            "--answers" => o.answers = Some(value().into()),
            "--decoder" => o.decoder = Some(value()),
            "--version" => o.version = value(),
            "--seconds" => o.seconds = need(value().parse(), &arg),
            "--threads" => o.threads = need(value().parse(), &arg),
            "--seed" => o.seed = need(value().parse(), &arg),
            "--idle" => o.idle = true,
            "--caps" => o.caps = value().split(',').map(|c| (c != "all").then(|| need(c.parse(), &arg))).collect(),
            _ if o.folder.as_os_str().is_empty() && !arg.starts_with("--") => o.folder = arg.into(),
            _ => fail(&format!("unexpected argument {arg}")),
        }
    }
    if o.folder.as_os_str().is_empty() {
        fail("which prepared folder? See the top of nucle_ecc/examples/read_benchmark.rs");
    }
    if (o.export.is_some() || o.answers.is_some()) && o.caps.len() != 1 {
        fail("--export and --answers work on one cap at a time: give --caps one value");
    }
    o
}

fn main() {
    let mut o = options();
    let file = |name: &str| o.folder.join(name);
    let clusters = || ClusterReader::new(open(&file("Centers.txt")), open(&file("Clusters.txt")));

    if let Some(path) = &o.export {
        let mut out = BufWriter::new(need(File::create(path), path.display()));
        for (i, cluster) in clusters().enumerate() {
            let cluster = need(cluster, o.folder.display());
            let mut block = "=".repeat(20) + "\n";
            for read in kept_reads(&cluster, o.caps[0], o.seed, i) {
                block += &(read.to_string() + "\n");
            }
            need(out.write_all(block.as_bytes()), path.display());
        }
        need(out.flush(), path.display());
        return;
    }

    let text = |name: &str| need(std::fs::read_to_string(file(name)), file(name).display());
    let dataset: Value = need(serde_json::from_str(&text("dataset.json")), "dataset.json");
    let earlier: Option<Value> = o.out.as_ref().and_then(|out| std::fs::read_to_string(out).ok()).and_then(|t| serde_json::from_str(&t).ok());
    if let Some(earlier) = &earlier {
        if earlier["dataset"] != dataset || earlier["seed"] != json!(o.seed) {
            fail("--out holds scores of another dataset or seed; not overwriting it");
        }
    }

    // Raw error and overlap are of the pool, so another program's answers
    // can take them from the scores already there.
    let (mut scores, fates, raw, shared) = if let Some(path) = &o.answers {
        let name = o.decoder.as_deref().unwrap_or_else(|| fail("--answers needs --decoder NAME"));
        // Anything that is not bases is no answer.
        let answers = open(path).lines().map(|line| DnaStrand::from_str(need(line, path.display()).trim()).ok().filter(|s| !s.is_empty()));
        let (score, fates) = need(score_answers(clusters(), answers, name, o.caps[0], o.seconds), o.folder.display());
        let known = |key: &str| earlier.as_ref().map_or(Value::Null, |e| e[key].clone());
        (vec![score], vec![fates], known("raw_error"), known("shared_16mers"))
    } else {
        if let Some(warning) = dataset["warning"].as_str() {
            eprintln!("WARNING: {warning}");
        }
        let shared = {
            let (references, _) = need(parse_sequences(&text("Centers.txt"), false), "Centers.txt");
            shared_kmer_share(references.iter(), SHARED_K)
        };
        let counted = clusters().enumerate().map(|(i, cluster)| {
            if i > 0 && i % 10_000 == 0 {
                eprintln!("{i} strands");
            }
            cluster
        });
        let outcome = need(score(counted, &o.caps, o.seed, o.threads), o.folder.display());
        let raw = outcome.raw_error();
        (outcome.scores, outcome.fates, json!(raw), json!(shared))
    };

    scores.iter_mut().for_each(|s| s.version.clone_from(&o.version));
    if let Some(folder) = &o.fates {
        need(std::fs::create_dir_all(folder), folder.display());
        for (s, fates) in scores.iter().zip(&fates) {
            let path = folder.join(format!("{}-{}-{}.txt", s.decoder, s.version, s.cap.map_or("all".into(), |c| c.to_string())));
            need(std::fs::write(&path, fates.iter().map(|f| f.symbol()).chain(['\n']).collect::<String>()), path.display());
        }
    }
    let Some(first) = scores.first() else { fail("no caps given") };
    println!("## {}\n", dataset["title"].as_str().unwrap_or("untitled dataset"));
    println!("{} strands, {} with a read; raw error {raw}, share of {SHARED_K}-mers in more than one strand {shared}\n", first.strands, first.strands_with_reads);
    println!("| Reads per strand | Decoder | Reads | Recovered, of strands read | Recovered, of all strands | Errors left per base | Decoding, thread-seconds |");
    println!("|---|---|---:|---:|---:|---:|---:|");
    for s in &scores {
        println!(
            "| {} | {} | {} | {:.2}% | {:.2}% | {:.4}% | {:.1}{} |",
            s.cap.map_or("all".into(), |c| format!("at most {c}")),
            s.decoder,
            s.reads,
            s.recovered_of_read() * 100.0,
            s.recovered_of_all() * 100.0,
            s.residual_error() * 100.0,
            s.decode_seconds,
            if o.idle { "" } else { " (machine not idle)" },
        );
    }

    let Some(out) = &o.out else { return };
    if let Some(earlier) = &earlier {
        o.idle &= earlier["idle_machine"] == json!(true);
        let kept: Vec<Score> = need(serde_json::from_value(earlier["scores"].clone()), out.display());
        scores.extend(kept.into_iter().filter(|k| scores.iter().all(|s| (s.cap, &s.decoder) != (k.cap, &k.decoder))).collect::<Vec<_>>());
    }
    // All reads first, then by cap; by name within a cap.
    scores.sort_by(|a, b| (a.cap.is_some(), a.cap, &a.decoder).cmp(&(b.cap.is_some(), b.cap, &b.decoder)));
    let result = json!({
        "dataset": dataset,
        "raw_error": raw,
        "shared_16mers": shared,
        "seed": o.seed,
        "idle_machine": o.idle,
        "scores": scores,
    });
    need(std::fs::write(out, serde_json::to_string_pretty(&result).expect("the result is plain data") + "\n"), out.display());
}
