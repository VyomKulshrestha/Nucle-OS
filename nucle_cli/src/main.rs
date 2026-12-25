//! # NucleOS CLI — Full Stack DNA Storage Interface
//!
//! Unified command-line tool tying all layers together.

#[macro_use]
mod failure;
mod agent_cli;
mod bootstrap_cli;
mod cost_cli;
mod export_strands;
mod hardware_cli;
mod order_cli;
mod output_dir;
mod output_file;
mod parity_cli;
mod reads_cli;
mod restore_cli;
mod shelf_life_cli;
mod strand_file;
mod tenant;
mod tube;

use clap::{Parser, Subcommand};
use nucle_hardware::JobHandle;
use nucle_vfs::pool_name;
use nucle_vfs::syscall::{CodecKind, NucleOS};
use nucle_agent::tools;
use nucle_codec::base::DnaCodec;
use nucle_codec::ternary::{TernaryCodec, TernaryConfig};
use nucle_codec::fountain::{FountainCodec, FountainConfig};
use nucle_codec::yinyang::{YinYangCodec, YinYangConfig};
use nucle_codec::constraints::{ConstraintValidator, ConstraintConfig};
use nucle_codec::benchmark::{benchmark_codec, BenchmarkResult, ComparisonReport};
use nucle_vfs::update::{PoolAt, UpdateError};
use output_file::OutputFile;
use nucle_synth::noise::{NoiseEngine, SimulationConfig};
use nucle_synth::profiles::HardwareProfile;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use std::fs;
use std::time::Instant;

/// NucleOS — DNA Storage Engine CLI
#[derive(Parser)]
#[command(name = "nucle")]
#[command(version = concat!(env!("CARGO_PKG_VERSION"), " (NucleScript 1.0)"))]
#[command(about = "A full software stack for molecular DNA data storage")]
#[command(long_about = "NucleOS provides encode/decode, error correction, primer-based \
    addressing, CRISPR random access, and a virtual filesystem for DNA storage.")]
struct Cli {
    /// Output in JSON format
    #[arg(long, global = true)]
    json: bool,

    /// Directory the DNA storage pool persists to. Defaults to
    /// NUCLEOS_POOL_DIR if set, else a project-local .nucleos/ directory
    /// (created on first use, like .git/). `run` keeps its pools only if this
    /// is given: neither default counts for it.
    #[arg(long, global = true)]
    pool_dir: Option<String>,

    /// Passphrase to unlock an encrypted pool (see `nucle encrypt-pool`).
    /// Defaults to NUCLEOS_POOL_PASSPHRASE if set. Refused (with a warning only
    /// for the variable)
    /// if the pool isn't actually encrypted. Note: passing this directly
    /// on the command line can leak via shell history or a process
    /// listing (`ps`) -- the environment variable is marginally safer,
    /// though not perfectly so either.
    #[arg(long, global = true)]
    pool_key: Option<String>,

    /// Scope every command to a named tenant's own, fully isolated pool
    /// (a subdirectory of the resolved pool directory). Defaults to
    /// NUCLEOS_TENANT if set. Omit for today's single-tenant behavior,
    /// unchanged. An explicit identifier, not tied to the OS user --
    /// see `nucle tenants` to list which tenants already have data.
    #[arg(long, global = true)]
    tenant: Option<String>,

    /// Seconds a command that changes the pool waits for another one that is
    /// changing it. When it cannot have the pool by then, nothing is changed.
    #[arg(long, global = true, value_name = "SECONDS", default_value_t = 60)]
    wait: u64,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Encode a file to DNA strands
    Encode {
        /// Input file path
        file: String,
        /// Output file for DNA strands (default: stdout)
        #[arg(short, long)]
        output: Option<String>,
        /// Replace the output file if it exists
        #[arg(long, requires = "output")]
        force: bool,
    },

    /// Decode DNA strands back to binary
    Decode {
        /// Input file containing DNA strands
        file: String,
        /// Output file path; a file that is there is replaced
        #[arg(short, long)]
        output: Option<String>,
        /// Size of the original file in bytes. A strand file without
        /// checksums is refused if it holds another number of bytes
        #[arg(short, long)]
        size: usize,
    },

    /// Store a file in the DNA storage pool
    Store {
        /// File to store
        file: String,
        /// Reed-Solomon parity strands per stripe (default 2, or planned for --channel)
        #[arg(short, long)]
        redundancy: Option<usize>,
        /// Storage codec: ternary, fountain, yin-yang, hedges,
        /// yin-yang-screened or ternary-screened
        #[arg(short, long, default_value = "ternary")]
        codec: String,
        /// Plan parity for reads through this channel: illumina, nanopore,
        /// nanopore-sup, twist, idt, column-synthesis, pristine, array-hifi, array-lofi
        #[arg(long)]
        channel: Option<String>,
        /// Sequencing reads per strand on --channel
        #[arg(long, default_value = "10", requires = "channel")]
        coverage: u32,
        /// Molecules of each strand taken from the tube on --channel, on average
        #[arg(long, default_value = "1000", requires = "channel")]
        copies: f64,
        /// Highest acceptable chance of losing the file on --channel
        #[arg(long, default_value = "0.001", requires = "channel")]
        max_failure: f64,
    },

    /// Retrieve a file from the DNA storage pool
    Retrieve {
        /// Filename to retrieve
        name: String,
        /// Retrieve this historical version instead of the current version
        #[arg(long)]
        version: Option<u32>,
        /// Write the file here. Without it the bytes go to standard output
        #[arg(short, long)]
        output: Option<String>,
        /// Replace the output file if it exists
        #[arg(long, requires = "output")]
        force: bool,
    },

    /// List every stored version of a file, oldest first
    History {
        /// Filename whose version history should be shown
        name: String,
    },

    /// Rename a file and its complete version history
    Rename {
        /// Current stored filename
        old_name: String,
        /// New stored filename
        new_name: String,
    },

    /// Delete a file and its complete version history from the pool
    Delete {
        /// Filename to delete
        name: String,
        /// Required acknowledgement because deletion removes every version
        #[arg(long)]
        confirm: bool,
    },

    /// Migrate a file to new storage parameters (e.g. redundancy, codec)
    Migrate {
        /// Filename to migrate
        name: String,
        /// New number of RS parity strands
        #[arg(short, long)]
        redundancy: Option<usize>,
        /// New codec name: ternary, fountain, yin-yang, hedges,
        /// yin-yang-screened or ternary-screened
        #[arg(short, long)]
        codec: Option<String>,
        /// Plan parity for reads through this channel: illumina, nanopore,
        /// nanopore-sup, twist, idt, column-synthesis, pristine, array-hifi, array-lofi
        #[arg(long)]
        channel: Option<String>,
        /// Sequencing reads per strand on --channel
        #[arg(long, default_value = "10", requires = "channel")]
        coverage: u32,
        /// Molecules of each strand taken from the tube on --channel, on average
        #[arg(long, default_value = "1000", requires = "channel")]
        copies: f64,
        /// Highest acceptable chance of losing the file on --channel
        #[arg(long, default_value = "0.001", requires = "channel")]
        max_failure: f64,
    },

    /// Re-encode a Fountain file with more droplets as a new version
    ExtendFountain {
        /// Stored Fountain filename to extend
        name: String,
        /// Number of additional Fountain droplets
        #[arg(short, long)]
        droplets: usize,
    },

    /// Search for files in the storage pool
    Search {
        /// Search query (supports name:, type:, size: filters)
        query: String,
        /// Maximum results
        #[arg(short = 'k', long, default_value = "5")]
        top_k: usize,
    },

    /// Show DNA storage pool status
    #[command(name = "pool")]
    Pool,

    /// List stored files, optionally filtered to a name prefix (e.g. "docs/")
    List {
        /// Only list files whose name starts with this prefix
        prefix: Option<String>,
    },

    /// Show or set the pool's capacity limit (in total nucleotides)
    Capacity {
        /// New capacity limit to set. Omit to just show the current limit and usage.
        max_nucleotides: Option<usize>,
        /// Clear the capacity limit (unlimited growth) -- takes precedence over max_nucleotides
        #[arg(long)]
        unlimited: bool,
    },

    /// Show the pool's audit log -- every store/retrieve/delete event,
    /// including failed ones, oldest first
    Audit {
        /// Only show the last N events (omit to show the whole log)
        #[arg(long)]
        tail: Option<usize>,
    },

    /// Show or edit the OS usernames allowed to pass --confirm for
    /// cost-bearing/destructive `nucle hardware export` requests against
    /// this pool. Omit both flags to just show the current allowlist --
    /// empty means unrestricted, matching today's default.
    ConfirmUsers {
        /// Add a username to the allowlist
        #[arg(long)]
        add: Option<String>,
        /// Remove a username from the allowlist
        #[arg(long)]
        remove: Option<String>,
    },

    /// Enable encryption at rest for this pool's stored state, protected
    /// by a passphrase (--pool-key or NUCLEOS_POOL_PASSPHRASE). Errors if
    /// the pool is already encrypted.
    EncryptPool {
        /// Take a state that is not encrypted, in a pool that is, for the
        /// pool's own, because encrypt-pool or decrypt-pool of a release up
        /// to v0.1.98 was cut off there. Someone else could have put it
        /// there too
        #[arg(long)]
        finish: bool,
    },

    /// Disable encryption at rest for this pool, decrypting its state
    /// back to plaintext. Requires the pool's current passphrase
    /// (--pool-key or NUCLEOS_POOL_PASSPHRASE). Errors if the pool isn't
    /// encrypted.
    DecryptPool,

    /// Proactively scan the pool for silent corruption, instead of only
    /// discovering it passively when a `retrieve` happens to run into
    /// it. Attempts a real recovery of every file (optionally filtered
    /// to a name prefix) and reports which ones failed and why.
    Scan {
        /// Only scan files whose name starts with this prefix
        prefix: Option<String>,
    },

    /// Serve this pool's current state as Prometheus metrics over HTTP,
    /// re-read fresh on every scrape at GET /metrics. This is a small,
    /// separate exporter process -- it never handles store/retrieve/etc.
    /// itself; those still only ever run as direct CLI invocations
    /// against the same pool_dir. Runs until killed (Ctrl+C).
    Serve {
        /// Port to serve metrics on
        #[arg(long, default_value_t = 9898)]
        port: u16,
        /// Bind address -- defaults to localhost only. Pass 0.0.0.0 to
        /// expose beyond this machine, as an explicit opt-in.
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
    },

    /// List tenants that already have data under the resolved pool
    /// directory (i.e. subdirectories of its `tenants/` folder). Ignores
    /// --tenant/NUCLEOS_TENANT itself, since this command's job is to
    /// enumerate tenants, not operate inside one.
    #[command(name = "tenants")]
    Tenants,

    /// Write or read a pool's self-describing header strands
    Bootstrap {
        #[command(subcommand)]
        action: BootstrapAction,
    },

    /// Create and operate persistent simulated molecular block devices
    Block {
        #[command(subcommand)]
        action: BlockAction,
    },

    /// Simulate synthesis/sequencing noise on data
    Simulate {
        /// Input file to simulate
        file: String,
        /// Hardware profile: illumina, nanopore, nanopore-sup, twist, idt,
        /// column-synthesis, pristine, array-hifi, array-lofi
        #[arg(short, long, default_value = "illumina")]
        profile: String,
        /// Reads sequenced, divided by the strands
        #[arg(short, long, default_value = "1")]
        coverage: usize,
        /// Molecules of each strand taken from the tube, on average
        #[arg(long, default_value = "1000")]
        copies: f64,
        /// Age the pool this many years in storage before sequencing
        #[arg(long)]
        years: Option<f64>,
        /// Storage temperature for --years, °C
        #[arg(long, default_value = "25")]
        celsius: f64,
        /// Storage medium for --years: encapsulated, bone, silica
        #[arg(long, default_value = "encapsulated")]
        medium: String,
    },

    /// Estimate what storing a file in DNA costs, its density and its mass
    Cost {
        /// File to encode
        file: String,
        /// Codec: ternary, fountain, yin-yang, hedges, yin-yang-screened,
        /// ternary-screened
        #[arg(short, long, default_value = "ternary")]
        codec: String,
        /// Reed-Solomon parity strands
        #[arg(short, long, default_value = "2")]
        redundancy: usize,
        /// USD per synthesized nucleotide (assumption)
        #[arg(long, default_value = "0.00015")]
        synthesis_usd_per_nt: f64,
        /// USD per billion sequenced bases (assumption)
        #[arg(long, default_value = "10")]
        sequencing_usd_per_gbase: f64,
        /// Sequencing reads per strand when reading back
        #[arg(long, default_value = "10")]
        coverage: f64,
        /// Physical copies kept per strand
        #[arg(long, default_value = "10")]
        copies: f64,
        /// Sequencer for read-side carbon: novaseq-x, novaseq-6000, miseq-i100, miseq
        #[arg(long, default_value = "novaseq-x")]
        sequencer: String,
        /// Synthesis chemistry for life-cycle carbon: phosphoramidite, bio-acetonitrile, enzymatic
        #[arg(long, default_value = "phosphoramidite")]
        chemistry: String,
        /// kg CO2e per synthesized nucleotide, replacing the bottom-up range
        #[arg(long)]
        synthesis_kg_co2e_per_nt: Option<f64>,
    },

    /// Plan the Reed-Solomon parity a file needs to come back through a channel
    Parity {
        /// File to plan for
        file: String,
        /// Storage codec: ternary, fountain, yin-yang, hedges,
        /// yin-yang-screened or ternary-screened
        #[arg(short, long, default_value = "ternary")]
        codec: String,
        /// Channel profile: illumina, nanopore, nanopore-sup, twist, idt,
        /// column-synthesis, pristine, array-hifi, array-lofi
        #[arg(short, long, default_value = "illumina")]
        profile: String,
        /// Sequencing reads per strand
        #[arg(long, default_value = "10")]
        coverage: u32,
        /// Molecules of each strand taken from the tube, on average
        #[arg(long, default_value = "1000")]
        copies: f64,
        /// Highest acceptable chance of losing the file
        #[arg(long, default_value = "0.001")]
        max_failure: f64,
    },

    /// Score consensus decoding on real clustered sequencing reads
    Reads {
        /// Reference strands, one per line
        centers: String,
        /// Reads grouped per reference, each block introduced by a line of '='
        clusters: String,
        /// Only score the first N references
        #[arg(long)]
        limit: Option<usize>,
        /// Also discard the cluster labels and decode from the reads alone
        #[arg(long)]
        blind: bool,
    },

    /// Rebuild the files a pool held from sequencing reads alone (FASTQ,
    /// FASTA or one read per line), using the archive header among them
    Restore {
        /// Reads to rebuild from
        reads: String,
        /// Directory to write the files into, by the names the header gives
        #[arg(short, long)]
        out: String,
        /// Replace files that exist. Without it they are left alone and named
        #[arg(long)]
        force: bool,
        /// Primer pair the order was flanked with, as FORWARD,REVERSE
        #[arg(long)]
        flank: Option<String>,
    },

    /// Estimate how long an archive stays readable in storage (Arrhenius decay)
    #[command(name = "shelf-life")]
    ShelfLife {
        /// Storage medium: encapsulated (Coudy 2021), bone (Allentoft 2012), silica (Grass 2015)
        #[arg(long, default_value = "encapsulated")]
        medium: String,
        /// Storage temperature, °C
        #[arg(long, default_value = "25")]
        celsius: f64,
        /// Strand length in nucleotides, primers included
        #[arg(long, default_value = "150")]
        length: usize,
        /// Data strands per Reed-Solomon stripe
        #[arg(long, default_value = "100")]
        data: usize,
        /// Parity strands per stripe (sequences that may be lost)
        #[arg(long, default_value = "20")]
        parity: usize,
        /// Physical copies of each sequence in the stored sample
        #[arg(long, default_value = "10")]
        copies: u32,
        /// Required whole-file recovery probability, percent
        #[arg(long, default_value = "99.9")]
        target: f64,
        /// Use the strand counts of a file already stored in the pool
        #[arg(long)]
        stored: Option<String>,
    },

    /// Compare density, GC content and speed of the ternary, Yin-Yang and Fountain codecs
    Bench {
        /// Input file to benchmark (or use built-in test data)
        file: Option<String>,
        /// Hardware profile used to estimate recovery probability and cost:
        /// illumina, nanopore, twist, idt, column-synthesis, pristine
        #[arg(short, long, default_value = "illumina")]
        profile: String,
    },

    /// Run a full-pipeline benchmark on a file or standard fixtures
    Benchmark {
        /// Input file to benchmark (default: all standard fixtures)
        file: Option<String>,
        /// Hardware profile for noise simulation: illumina, nanopore, twist, pristine
        #[arg(short, long, default_value = "illumina")]
        profile: String,
        /// Reed-Solomon parity strands per stripe (planned for the profile if not given)
        #[arg(short, long)]
        redundancy: Option<usize>,
        /// Molecules of each strand taken from the tube, on average; several
        /// give a row for each
        #[arg(long, value_delimiter = ',', default_value = "1000,10")]
        copies: Vec<f64>,
    },

    /// Stress test all codecs against diverse data distributions
    Stress {
        /// Data size in bytes for stress testing
        #[arg(short, long, default_value = "256")]
        size: usize,
    },

    /// Full-pipeline stress test: encode → noise → ECC → recover across many files
    Pipeline {
        /// Number of files to generate and test
        #[arg(short, long, default_value = "100")]
        files: usize,
        /// Size of each test file in bytes
        #[arg(short, long, default_value = "1024")]
        size: usize,
        /// Hardware noise profile: illumina, nanopore, twist, pristine
        #[arg(short, long, default_value = "illumina")]
        profile: String,
        /// Sequencing coverage depth
        #[arg(short, long, default_value = "10")]
        coverage: usize,
        /// Molecules of each strand taken from the tube, on average
        #[arg(long, default_value = "1000")]
        copies: f64,
        /// Reed-Solomon parity strands per stripe (planned for the profile if not given)
        #[arg(short, long)]
        redundancy: Option<usize>,
    },

    /// Run compile-only validation on a NucleScript source file
    Check {
        /// NucleScript source file to check
        source: String,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },

    /// Explain safety confirmations and optimizer notes for a NucleScript source file
    Explain {
        /// NucleScript source file to explain
        source: String,
    },

    /// Format a NucleScript source file in its one canonical style
    Fmt {
        /// NucleScript source file to format, or '-' to read from stdin
        /// (stdin mode always prints to stdout; --check/--write don't apply)
        source: String,
        /// Exit non-zero if the file isn't already canonically formatted,
        /// without changing it -- for CI
        #[arg(long)]
        check: bool,
        /// Rewrite the file in place instead of printing to stdout
        #[arg(long)]
        write: bool,
    },

    /// Run `test "..." { ... }` blocks in a NucleScript source file
    Test {
        /// NucleScript source file whose test blocks to run
        source: String,
        /// Output in JSON format
        #[arg(long)]
        json: bool,
    },

    /// Run a NucleScript source file (.nsl). Its pools are in memory and gone
    /// when it ends, unless --pool-dir says where to keep them
    /// (NUCLEOS_POOL_DIR does not)
    Run {
        /// NucleScript source file to compile and execute
        source: String,
    },

    /// Generate Markdown documentation from a NucleScript source file's `///` doc comments
    Doc {
        /// NucleScript source file to document
        source: String,
        /// Write the generated Markdown to this file instead of stdout
        #[arg(long)]
        output: Option<String>,
        /// Replace the output file if it exists
        #[arg(long, requires = "output")]
        force: bool,
    },

    /// Scaffold a new NucleScript project directory
    New {
        /// Directory to create (must not already exist)
        name: String,
    },

    /// Compile a NucleScript source file into a no-hardware simulation plan
    Plan {
        /// NucleScript source file to compile
        source: String,
    },

    /// List released NucleScript packages bundled with this repository
    Packages,

    /// Manage NucleScript packages (install, verify)
    Package {
        #[command(subcommand)]
        action: PackageAction,
    },

    /// Manage laboratory DNA synthesis/sequencing hardware bridge
    Hardware {
        #[command(subcommand)]
        subcommand: HardwareSubcommand,
    },

    /// Check environment capabilities and package integrity
    Doctor,

    /// Run a natural language command via the agent
    ///
    /// It does what the whole sentence says, or nothing: store, retrieve,
    /// search for, delete or migrate one file, or show the pool's status, its
    /// files or the tools.
    Agent {
        /// Natural language command
        command: Vec<String>,
        /// Required to delete a file, because that removes every version
        #[arg(long)]
        confirm: bool,
    },

    /// Show available agent tools
    Tools,
}

#[derive(Subcommand, Debug, Clone)]
enum PackageAction {
    /// List every package known to packages/registry.json
    List,
    /// Install a package by name from packages/registry.json (e.g. @nuclescript/presets)
    Install {
        /// Package name (e.g. @nuclescript/presets) or import source (e.g. nuclescript/presets)
        name: String,
    },
    /// Verify a registered package's manifest and, if nucle.lock exists, its checksum
    Verify {
        /// Package name (e.g. @nuclescript/presets) or import source
        name: String,
    },
    /// Inspect a package manifest and its exports
    Inspect {
        /// Package name (e.g. @nuclescript/presets) or import source
        name: String,
    },
    /// Write/update nucle.lock with checksums for every package in the registry
    Lock,
}

#[derive(Subcommand, Debug, Clone)]
enum HardwareSubcommand {
    /// Show each vendor adapter's request/profile contract without loading credentials or contacting the vendor
    Capabilities {
        /// Optional vendor name: twist, idt, illumina, or nanopore
        provider: Option<String>,
    },
    /// Export batch requests from one or more NucleScript files to a JSON file
    Export {
        /// NucleScript file(s) to compile and extract requests from. Passing
        /// more than one submits every file's batch concurrently instead of
        /// one at a time.
        #[arg(required = true, num_args = 1..)]
        source: Vec<String>,
        /// Output path for the exported JSON batch file (used by the
        /// file-export provider). With multiple sources, each gets its own
        /// path (an index is inserted before the extension)
        #[arg(short, long, default_value = "batch.json")]
        output: String,
        /// Replace the output file if it exists
        #[arg(long)]
        force: bool,
        /// Provider: file-export (default), mock, mock-delayed, twist, idt,
        /// illumina, or nanopore. Vendor providers require --config and
        /// persist resumable state to --job-file.
        #[arg(short, long, default_value = "file-export")]
        provider: String,
        /// Vendor configuration JSON. Required for Twist, IDT, Illumina,
        /// and Nanopore. Secrets come from environment variables named in it.
        #[arg(long)]
        config: Option<String>,
        /// Append-only resumable job file written for vendor submissions.
        /// Refuses to overwrite an existing file.
        #[arg(long, default_value = "hardware-job.jsonl")]
        job_file: String,
        /// Required whenever the batch contains a Synthesis, Sequencing, or
        /// Destructive request — acknowledges the operator reviewed a
        /// cost-bearing or destructive submission before it proceeds.
        #[arg(long)]
        confirm: bool,
        /// Simulated hardware latency in milliseconds, only used by
        /// '--provider mock-delayed'.
        #[arg(long, default_value_t = 500)]
        simulated_delay_ms: u64,
        #[command(flatten)]
        pool: order_cli::PoolArgs,
    },
    /// Write the strands a program stores as an oligo-pool order sheet for
    /// Twist (.fasta or .csv) or IDT (.csv to paste into its Excel
    /// template), checked against the vendor's limits. Orders nothing.
    Order {
        /// NucleScript file to run; the files it leaves stored are ordered
        source: String,
        /// Vendor: twist or idt
        #[arg(long)]
        vendor: String,
        /// Sheet to write; the extension picks the format
        #[arg(short, long)]
        out: String,
        /// Replace the output file if it exists
        #[arg(long)]
        force: bool,
        #[command(flatten)]
        pool: order_cli::PoolArgs,
    },
    /// Poll vendor jobs previously submitted by `hardware export`.
    Status {
        /// Append-only job file produced by a vendor export.
        job_file: String,
        /// The same vendor configuration used for submission.
        #[arg(long)]
        config: String,
    },
}

#[derive(Subcommand, Debug, Clone)]
enum BootstrapAction {
    /// Write the strands of every file's current version, with a header that
    /// lists them, as FASTA
    Export {
        /// Output FASTA path
        out: String,
        /// Replace the output file if it exists
        #[arg(long)]
        force: bool,
        /// Write older versions too, and list them in the header
        #[arg(long)]
        all_versions: bool,
    },
    /// Recover the file table from a FASTA or one-sequence-per-line dump
    Inspect {
        /// Strand dump to read
        file: String,
        /// Primer pair the strands were flanked with (FORWARD,REVERSE), to
        /// strip before reading the header
        #[arg(long)]
        flank: Option<String>,
    },
}

#[derive(Subcommand, Debug, Clone)]
enum BlockAction {
    /// Create a new persistent block-device image
    Create {
        image: String,
        /// Backend: synthesis-array or rewritable-nanopore
        #[arg(long)]
        backend: String,
        #[arg(long, default_value_t = 4096)]
        block_size: usize,
        #[arg(long, default_value_t = 1024)]
        capacity_blocks: u64,
        #[arg(long)]
        parity: Option<usize>,
        #[arg(long)]
        coverage: Option<u32>,
        /// Override the illustrative simulated operation latency
        #[arg(long)]
        latency_ms: Option<u64>,
        /// Override synthesis-array parallelism (ignored by rewritable-nanopore)
        #[arg(long)]
        array_parallelism: Option<usize>,
        /// Replace an existing image
        #[arg(long)]
        force: bool,
    },
    /// Show a persisted device's geometry and occupancy
    Info { image: String },
    /// Write exactly one block from a file
    Write { image: String, lba: u64, file: String },
    /// Read exactly one block into a file
    Read {
        image: String,
        lba: u64,
        #[arg(short, long)]
        output: String,
        /// Replace the output file if it exists
        #[arg(long)]
        force: bool,
    },
}

fn main() {
    // A debug build's clap command tree needs more stack than the 1 MB
    // Windows gives the main thread (every subcommand overflowed there once
    // `cost` grew its carbon options), so the CLI runs on a thread with room
    // to spare. A panic still exits with Rust's usual 101.
    let worker = std::thread::Builder::new()
        .name("nucle-cli".into())
        .stack_size(16 * 1024 * 1024)
        .spawn(run)
        .expect("failed to start the nucle-cli thread");
    if worker.join().is_err() {
        failure::answer("nucle stopped at an error of its own, which it gives on standard error");
        std::process::exit(101);
    }
}

fn run() {
    let cli = Cli::try_parse().unwrap_or_else(|refused| {
        // Help and the version come this way too, and are no failure.
        failure::answers_in_json(refused.use_stderr() && std::env::args().any(|arg| arg == "--json"));
        failure::answer(refused.render().to_string().trim());
        refused.exit()
    });
    failure::answers_in_json(cli.json);
    let tenant = resolve_tenant(cli.tenant.as_deref());
    let pool_dir = resolve_pool_dir(cli.pool_dir.as_deref(), tenant.as_deref()).unwrap_or_else(|e| {
        fail!("Invalid --tenant/NUCLEOS_TENANT value: {e}");
    });
    let passphrase = resolve_passphrase(cli.pool_key.as_deref());
    KEY_BY_FLAG.store(cli.pool_key.is_some(), std::sync::atomic::Ordering::Relaxed);
    let wait = std::time::Duration::from_secs(cli.wait);
    let pool = PoolAt { dir: &pool_dir, passphrase: passphrase.as_deref(), only_encrypted: cli.pool_key.is_some(), max_files: MAX_FILES, wait };

    // The one a program runs on. `NUCLEOS_POOL_DIR` does not count for that.
    let named = cli.pool_dir.is_some().then_some(&pool);

    match cli.command {
        Commands::Encode { file, output, force } => cmd_encode(&file, output.as_deref().map(|path| OutputFile::new(path, force)), cli.json),
        Commands::Decode { file, output, size } => {
            // The documented round trip ends on the file it started from.
            cmd_decode(&file, output.as_deref().map(|path| OutputFile::new(path, true)), size, cli.json)
        }
        Commands::Store { file, redundancy, codec, channel, coverage, copies, max_failure } => {
            let channel = channel.map(|profile| parity_cli::Channel { profile, coverage, copies, max_failure });
            cmd_store(&file, redundancy, &codec, channel.as_ref(), &pool, cli.json)
        }
        Commands::Retrieve { name, version, output, force } => {
            let to = output.as_deref().map(|path| OutputFile::new(path, force));
            cmd_retrieve(&name, version, to, &pool, cli.json)
        }
        Commands::History { name } => cmd_history(&name, &pool_dir, passphrase.as_deref(), cli.json),
        Commands::Rename { old_name, new_name } => {
            cmd_rename(&old_name, &new_name, &pool, cli.json)
        }
        Commands::Delete { name, confirm } => cmd_delete(&name, confirm, &pool, cli.json),
        Commands::Migrate { name, redundancy, codec, channel, coverage, copies, max_failure } => {
            let channel = channel.map(|profile| parity_cli::Channel { profile, coverage, copies, max_failure });
            cmd_migrate(&name, redundancy, codec.as_deref(), channel.as_ref(), &pool, cli.json)
        }
        Commands::ExtendFountain { name, droplets } => cmd_extend_fountain(&name, droplets, &pool, cli.json),
        Commands::Search { query, top_k } => cmd_search(&query, top_k, &pool_dir, passphrase.as_deref(), cli.json),
        Commands::Pool => cmd_pool(&pool_dir, passphrase.as_deref(), cli.json),
        Commands::List { prefix } => cmd_list(prefix.as_deref().unwrap_or(""), &pool_dir, passphrase.as_deref(), cli.json),
        Commands::Capacity { max_nucleotides, unlimited } => cmd_capacity(max_nucleotides, unlimited, &pool, cli.json),
        Commands::Audit { tail } => {
            check_the_key(&pool_dir, passphrase.as_deref());
            must_be_there(&pool_dir).unwrap_or_else(|why| fail!("{why}"));
            cmd_audit(tail, &pool_dir, passphrase.as_deref(), cli.json)
        }
        Commands::ConfirmUsers { add, remove } => {
            check_the_key(&pool_dir, passphrase.as_deref());
            // The list can be made before the first file is stored.
            if add.is_none() && !nucle_vfs::confirm_policy::is_configured(&pool_dir) {
                must_be_there(&pool_dir).unwrap_or_else(|why| fail!("{why}"));
            }
            cmd_confirm_users(add, remove, &pool_dir, cli.json)
        }
        Commands::EncryptPool { finish } => cmd_encrypt_pool(&pool, finish, cli.json),
        Commands::DecryptPool => cmd_decrypt_pool(&pool, cli.json),
        Commands::Scan { prefix } => cmd_scan(prefix.as_deref().unwrap_or(""), &pool, cli.json),
        Commands::Serve { port, bind } => {
            check_the_key(&pool_dir, passphrase.as_deref());
            if let Err(why) = must_be_there(&pool_dir) {
                eprintln!("Warning: {why}. It is served once it is there.");
            }
            cmd_serve(&bind, port, &pool_dir, passphrase.as_deref(), cli.json)
        }
        Commands::Tenants => cmd_tenants(&resolve_base_pool_dir(cli.pool_dir.as_deref()), cli.json),
        Commands::Block { action } => cmd_block(action, cli.json),
        Commands::Bootstrap { action } => match action {
            BootstrapAction::Export { out, force, all_versions } => bootstrap_cli::cmd_export(&out, force, all_versions, &pool_dir, passphrase.as_deref(), cli.json),
            BootstrapAction::Inspect { file, flank } => bootstrap_cli::cmd_inspect(&file, flank.as_deref(), cli.json),
        },
        Commands::Simulate { file, profile, coverage, copies, years, celsius, medium } => {
            cmd_simulate(&file, &profile, coverage, copies, years.map(|y| (y, celsius, medium)), cli.json)
        }
        Commands::Cost {
            file,
            codec,
            redundancy,
            synthesis_usd_per_nt,
            sequencing_usd_per_gbase,
            coverage,
            copies,
            sequencer,
            chemistry,
            synthesis_kg_co2e_per_nt,
        } => cost_cli::cmd_cost(
            cost_cli::CostArgs {
                file,
                codec,
                redundancy,
                synthesis_usd_per_nt,
                sequencing_usd_per_gbase,
                read_coverage: coverage,
                copies,
                sequencer,
                chemistry,
                synthesis_kg_co2e_per_nt,
            },
            cli.json,
        ),
        Commands::Parity { file, codec, profile, coverage, copies, max_failure } => parity_cli::cmd_parity(
            parity_cli::ParityArgs { file, codec, profile, coverage, copies, max_failure },
            cli.json,
        ),
        Commands::Reads { centers, clusters, limit, blind } => reads_cli::cmd_reads(&centers, &clusters, limit, blind, cli.json),
        Commands::Restore { reads, out, force, flank } => restore_cli::cmd_restore(&reads, &out, force, flank.as_deref(), cli.json),
        Commands::ShelfLife { medium, celsius, length, data, parity, copies, target, stored } => shelf_life_cli::cmd_shelf_life(
            shelf_life_cli::ShelfLifeArgs { medium, celsius, length, data, parity, copies, target_percent: target, stored },
            &pool_dir,
            passphrase.as_deref(),
            cli.json,
        ),
        Commands::Bench { file, profile } => cmd_bench(file.as_deref(), &profile, cli.json),
        Commands::Benchmark { file, profile, redundancy, copies } => cmd_benchmark(file.as_deref(), &profile, redundancy, &copies, cli.json),
        Commands::Stress { size } => cmd_stress(size, cli.json),
        Commands::Pipeline { files, size, profile, coverage, copies, redundancy } => {
            cmd_pipeline(files, size, &profile, coverage, copies, redundancy, cli.json)
        }
        Commands::Check { source, json } => cmd_check(&source, cli.json || json),
        Commands::Explain { source } => cmd_explain(&source, cli.json),
        Commands::Fmt { source, check, write } => cmd_fmt(&source, check, write, cli.json),
        Commands::Test { source, json } => cmd_test(&source, cli.json || json),
        Commands::Run { source } => cmd_run(&source, named, cli.json),
        Commands::Doc { source, output, force } => cmd_doc(&source, output.as_deref().map(|path| OutputFile::new(path, force)), cli.json),
        Commands::New { name } => cmd_new(&name, cli.json),
        Commands::Plan { source } => cmd_plan(&source, named, cli.json),
        Commands::Packages => cmd_packages(cli.json),
        Commands::Package { action } => cmd_package(action, cli.json),
        Commands::Hardware { subcommand } => cmd_hardware(subcommand, &pool_dir, named, passphrase.as_deref(), cli.json),
        Commands::Doctor => cmd_doctor(cli.json),
        Commands::Agent { command, confirm } => agent_cli::cmd_agent(&command, confirm, &pool, cli.json),
        Commands::Tools => cmd_help(cli.json),
    }
}

// ---------------------------------------------------------------------------
// Command implementations
// ---------------------------------------------------------------------------

/// Prints what a command made: `value` with the text itself as `content`, or
/// with the file it was written to as `output`.
fn print_made(mut value: serde_json::Value, content: &str, output: Option<OutputFile>) {
    match output {
        Some(out) => value["output"] = out.path.display().to_string().into(),
        None => value["content"] = content.into(),
    }
    failure::print(&value);
}

fn cmd_encode(file: &str, output: Option<OutputFile>, json: bool) {
    let failed = |why: String| -> ! {
        fail!("Encoding failed: {why}");
    };
    if let Some(out) = output {
        out.check().unwrap_or_else(|e| failed(e));
    }
    let data = match nucle_vfs::input::read(file) {
        Ok(d) => d,
        Err(e) => {
            fail!("Error reading '{}': {}", file, e);
        }
    };

    let (result, strand_count) = strand_file::write(file, &data).unwrap_or_else(|e| failed(e.to_string()));

    if let Some(out) = output {
        out.write(result.as_bytes()).unwrap_or_else(|e| failed(e));
    }
    match output {
        _ if json => print_made(serde_json::json!({"file": file, "bytes": data.len(), "strands": strand_count}), &result, output),
        Some(out) => println!("✓ Encoded {} → {} ({} strands)", file, out.path.display(), strand_count),
        None => print!("{}", result),
    }
}

fn cmd_decode(file: &str, output: Option<OutputFile>, size: usize, json: bool) {
    let failed = |why: String| -> ! {
        fail!("Decoding failed: {why}");
    };
    if let Some(out) = output {
        out.check().unwrap_or_else(|e| failed(e));
    }
    let content = match nucle_vfs::input::read_to_string(file) {
        Ok(c) => c,
        Err(e) => {
            fail!("Error reading '{}': {}", file, e);
        }
    };

    match strand_file::read(&content) {
        Ok(strand_file::Decoded { data, verified, notes }) => {
            for note in notes {
                eprintln!("Warning: {}", note);
            }
            if data.len() != size && verified {
                // The checksum has settled what the file is.
                eprintln!("Warning: --size says {} bytes, and the file is {}", size, data.len());
            } else if data.len() != size {
                // Here the size is the only thing the result can be held to.
                fail!(
                    "Decoding failed: the strands hold {} bytes and --size says {}. This file carries no checksum, so its size is all \
                     there is to check it by; pass --size {} if that is what it should be",
                    data.len(),
                    size,
                    data.len()
                );
            }
            if let Some(out) = output {
                out.write(&data).unwrap_or_else(|e| failed(e));
            }
            if json {
                let (is_text, content) = text_or_hex(&data);
                print_made(serde_json::json!({"file": file, "bytes": data.len(), "verified": verified, "is_text": is_text}), &content, output);
            } else if let Some(out) = output {
                let done = if verified { "✓ Decoded" } else { "Decoded, not checked: this list has no checksum." };
                println!("{done} {} → {} ({} bytes)", file, out.path.display(), data.len());
            } else {
                // Try printing as UTF-8, fall back to hex
                match String::from_utf8(data.clone()) {
                    Ok(text) => print!("{}", text),
                    Err(_) => {
                        for byte in &data {
                            print!("{:02x}", byte);
                        }
                        println!();
                    }
                }
            }
        }
        Err(e) => failed(e.to_string()),
    }
}

const DEFAULT_POOL_DIR: &str = ".nucleos";

/// Resolves the *base* pool directory, in priority order: an explicit
/// `--pool-dir` flag, then `NUCLEOS_POOL_DIR`, then a project-local
/// `.nucleos/` directory next to wherever the command runs (created on
/// first use, mirroring `.git/`). This is the untenanted root -- see
/// `resolve_pool_dir` for the tenant-aware path every command actually
/// uses, and `NucleOS::open`/`persist` for what gets written there.
fn resolve_base_pool_dir(explicit: Option<&str>) -> std::path::PathBuf {
    if let Some(path) = explicit {
        return std::path::PathBuf::from(path);
    }
    if let Ok(path) = std::env::var("NUCLEOS_POOL_DIR") {
        return std::path::PathBuf::from(path);
    }
    std::path::PathBuf::from(DEFAULT_POOL_DIR)
}

/// Resolves the pool directory a command actually operates against:
/// `resolve_base_pool_dir`, with `tenants/<tenant>` appended when a
/// tenant is given. `None` (the default) is byte-for-byte today's
/// pre-tenancy behavior -- every existing pool keeps working exactly as
/// before, unchanged, for anyone who never passes `--tenant`. Each
/// tenant's subdirectory is a wholly independent pool (its own
/// `state.json`/`audit.log`/`key.json`/`config.json`) -- real isolation
/// via separate storage, not row-level filtering over one shared pool,
/// so there's nothing for a filtering bug to leak across tenants with.
/// A name that is another spelling of a tenant's is an error (see [`tenant`]).
fn resolve_pool_dir(explicit: Option<&str>, tenant: Option<&str>) -> Result<std::path::PathBuf, String> {
    let base = resolve_base_pool_dir(explicit);
    match tenant {
        Some(name) => tenant::folder(&base, name),
        None => Ok(base),
    }
}

/// Resolves the tenant to scope every command to, in priority order: an
/// explicit `--tenant` flag, then `NUCLEOS_TENANT`. `None` (the default)
/// means today's single-tenant behavior.
fn resolve_tenant(explicit: Option<&str>) -> Option<String> {
    explicit.map(|s| s.to_string()).or_else(|| std::env::var("NUCLEOS_TENANT").ok())
}

/// Resolves the passphrase for an encrypted pool, in priority order: an
/// explicit `--pool-key` flag, then `NUCLEOS_POOL_PASSPHRASE`. `None` if
/// neither is set -- fine for an unencrypted pool, an error (from
/// `NucleOS::open`'s own clear message) for an encrypted one.
fn resolve_passphrase(explicit: Option<&str>) -> Option<String> {
    explicit.map(|s| s.to_string()).or_else(|| std::env::var("NUCLEOS_POOL_PASSPHRASE").ok())
}

/// Opens the pool at `pool_dir`, exiting with a clear error if it can't be
/// read -- shared by every command that touches the real, durable pool.
/// `passphrase` unlocks an encrypted pool (see `nucle encrypt-pool`); a
/// passphrase given for a pool that isn't actually encrypted is a no-op,
/// an error if it came with `--pool-key` (see [`check_the_key_is_for`]).
fn open_pool(pool_dir: &std::path::Path, passphrase: Option<&str>) -> NucleOS {
    try_open_pool(pool_dir, passphrase).unwrap_or_else(|why| {
        fail!("{why}");
    })
}

/// The same for a command that has more to say of a failure.
fn try_open_pool(pool_dir: &std::path::Path, passphrase: Option<&str>) -> Result<NucleOS, String> {
    check_the_key_is_for(pool_dir, passphrase)?;
    must_be_there(pool_dir)?;
    let result = match passphrase {
        Some(p) => NucleOS::open_encrypted(pool_dir, MAX_FILES, p),
        None => NucleOS::open(pool_dir, MAX_FILES),
    };
    match result.and_then(|os| tenant::confirm().map(|()| os)) {
        // It was, a moment ago.
        Ok(os) if passphrase.is_some() && !os.is_encrypted() && KEY_BY_FLAG.load(std::sync::atomic::Ordering::Relaxed) => Err(not_encrypted(pool_dir).err().unwrap_or_default()),
        Ok(os) => {
            if let Some(notice) = os.recovery_notice() {
                failure::warn(notice);
            }
            Ok(os)
        }
        Err(e) => Err(format!("Failed to open pool at '{}': {}", pool_dir.display(), e)),
    }
}

/// Refuses a place with no pool in it, as a mistyped `--pool-dir` is, to a
/// command that only looks at one or changes what is in it. None is made there.
fn must_be_there(pool_dir: &std::path::Path) -> Result<(), String> {
    let there = nucle_vfs::pool_files::is_there(pool_dir);
    there.then_some(()).ok_or_else(|| format!("there is no pool at '{}'. --pool-dir says where the pool is, and `nucle store` makes one", pool_dir.display()))
}

/// Files a pool is opened for; it grows when they are used up.
const MAX_FILES: usize = 100;

/// Whether the key for this command came from `--pool-key`.
static KEY_BY_FLAG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Refuses a pool that is not encrypted and is given a key, before anything of
/// it is read or written. Someone may have put it in the place of one that is:
/// it would be read as the owner's, and what is stored from then on would go to
/// the disk in plain text. The variable can be there for other pools, so with
/// that it is a warning. A command that changes the pool goes by what it is when
/// it has the lock (`nucle_vfs::update`).
fn check_the_key_is_for(pool_dir: &std::path::Path, passphrase: Option<&str>) -> Result<(), String> {
    if passphrase.is_none() || nucle_vfs::crypto::is_encrypted(pool_dir) || nucle_vfs::crypto::key_is_gone(pool_dir).is_some() {
        return Ok(());
    }
    not_encrypted(pool_dir)
}

const REPLACED: &str = "If it should be, someone or something has replaced it: look for its state.json and key.json in a backup, and store nothing here";

/// What to do about a pool that is given a key and is not encrypted.
fn not_encrypted(pool_dir: &std::path::Path) -> Result<(), String> {
    if KEY_BY_FLAG.load(std::sync::atomic::Ordering::Relaxed) {
        return Err(format!(
            "the pool at '{}' is not encrypted, and --pool-key is for one that is. {REPLACED}. If not, leave out --pool-key, or run `nucle encrypt-pool` with it first",
            pool_dir.display()
        ));
    }
    eprintln!("Warning: NUCLEOS_POOL_PASSPHRASE is set, and the pool at '{}' is not encrypted. {REPLACED}.", pool_dir.display());
    Ok(())
}

/// [`change_pool`] for a command that changes what a pool already has.
fn change_what_is_there<T>(pool: &PoolAt, failed: &str, nothing: &str, change: impl FnOnce(&mut NucleOS) -> Result<T, String>) -> T {
    check_the_key(pool.dir, pool.passphrase);
    must_be_there(pool.dir).unwrap_or_else(|why| fail!("{failed}: {why}"));
    change_pool(pool, failed, nothing, change)
}

/// [`check_the_key_is_for`] for a command that exits when it fails.
fn check_the_key(pool_dir: &std::path::Path, passphrase: Option<&str>) {
    check_the_key_is_for(pool_dir, passphrase).unwrap_or_else(|why| {
        fail!("{why}");
    });
}

/// The name that the pool has a file under which is called `given` here. What
/// else could be meant is mentioned.
fn stored_as(os: &NucleOS, given: &str) -> String {
    noted(pool_name::named(&os.catalog, given))
}

/// The same for a command that changes the file or deletes it.
fn stored_to_change(os: &NucleOS, given: &str) -> Result<String, String> {
    pool_name::to_change(os, given).map(noted)
}

fn noted(found: pool_name::Found) -> String {
    if let Some(note) = found.note() {
        eprintln!("Note: {note}.");
    }
    found.name
}

/// Opens the pool, changes it and saves it, while no other process can (see
/// `nucle_vfs::update`). If any of that fails it prints why, and that
/// `nothing` was done, and exits: `failed` is what the message starts with.
fn change_pool<T>(pool: &PoolAt, failed: &str, nothing: &str, change: impl FnOnce(&mut NucleOS) -> Result<T, String>) -> T {
    change_pool_if(pool, failed, nothing, |os| change(os).map(|value| (value, true)))
}

/// The same for a command that may change nothing, and says so.
fn change_pool_if<T>(pool: &PoolAt, failed: &str, nothing: &str, change: impl FnOnce(&mut NucleOS) -> Result<(T, bool), String>) -> T {
    try_change_pool_if(pool, failed, nothing, change).unwrap_or_else(|why| {
        fail!("{why}");
    })
}

/// The same for a command that has more to say of a failure.
fn try_change_pool_if<T>(pool: &PoolAt, failed: &str, nothing: &str, change: impl FnOnce(&mut NucleOS) -> Result<(T, bool), String>) -> Result<T, String> {
    let change = |os: &mut NucleOS| {
        tenant::confirm()?;
        change(os)
    };
    let why = match nucle_vfs::update::update_if(*pool, change) {
        Ok(done) => {
            if let Some(notice) = [done.recovery_notice, done.not_logged].into_iter().flatten().reduce(|a, b| format!("{a} {b}")) {
                failure::warn(&notice);
            }
            if pool.passphrase.is_some() && !done.encrypted {
                not_encrypted(pool.dir)?;
            }
            for path in done.may_hold_deleted {
                eprintln!("Note: '{}' is from before this command, and can still hold the strands of what was deleted. Remove it if you do not need it to get other files back.", path.display());
            }
            return Ok(done.value);
        }
        Err(UpdateError::Open(e)) => format!("Failed to open pool at '{}': {}", pool.dir.display(), e),
        Err(UpdateError::NotEncrypted) => not_encrypted(pool.dir).err().unwrap_or_default(),
        Err(UpdateError::Refused(e)) => format!("{failed}: {e}"),
        Err(UpdateError::Busy(waited)) => format!(
            "{failed}: another process kept the pool for the {} seconds this command waited, so {nothing}. Run it again, or let it wait longer with --wait",
            waited.as_secs()
        ),
        Err(UpdateError::Changed(name)) => format!(
            "{failed}: another process changed '{name}' while this command waited for the pool, so {nothing}. Look at the file with `nucle history`, and \
             run the command again if it is still what you want"
        ),
        Err(UpdateError::NotSaved(e)) => format!("{failed}: the pool could not be saved, so {nothing}: {e}"),
    };
    Err(why)
}

/// Saves what reading files found out about them, for `history` and `pool` to
/// show. The files have been read by now, so failing to is no more than a note.
fn record_reads(pool: &PoolAt, mut os: NucleOS) {
    let reads = os.take_reads();
    if reads.is_empty() {
        return;
    }
    let at = PoolAt { wait: pool.wait.min(std::time::Duration::from_secs(5)), ..*pool };
    // A save would put the older copy that was opened in the place of a damaged
    // state for good, and the next command would not know of it.
    if os.state_is_damaged() {
        return;
    }
    let recorded = nucle_vfs::update::update_if(at, |os| {
        os.record_reads(&reads);
        Ok(((), !os.state_is_damaged()))
    });
    let why = match recorded {
        Ok(_) => return,
        Err(UpdateError::Busy(_)) => "another process is changing it".to_string(),
        Err(UpdateError::NotEncrypted) => "it is not encrypted any more".to_string(),
        Err(UpdateError::Open(e) | UpdateError::Refused(e) | UpdateError::NotSaved(e)) => e,
        Err(UpdateError::Changed(name)) => format!("another process changed '{name}'"),
    };
    eprintln!("Note: the recovery manifest of this read was not saved in the pool: {why}");
}

fn cmd_store(
    file: &str,
    redundancy: Option<usize>,
    codec: &str,
    channel: Option<&parity_cli::Channel>,
    pool: &PoolAt,
    json: bool,
) {
    let data = match nucle_vfs::input::read(file) {
        Ok(d) => d,
        Err(e) => {
            fail!("Error reading '{}': {}", file, e);
        }
    };

    let codec_kind = match nucle_vfs::syscall::CodecKind::from_codec_name(codec) {
        Some(kind) => kind,
        None => {
            fail!(
                "Store failed: unknown codec '{codec}'; expected {}",
                nucle_vfs::syscall::CODECS
            );
        }
    };

    let plan = channel.map(|channel| channel.plan(&data, codec_kind, codec, redundancy));
    let redundancy = redundancy.or(plan.as_ref().map(|plan| plan.parity())).unwrap_or(2);
    let droplets = plan.as_ref().and_then(|plan| plan.droplets()).unwrap_or(0);

    let (result, status, outside) = change_pool(pool, "Store failed", "nothing was stored", |os| {
        let filename = noted(pool_name::for_store(&os.catalog, file));
        let result = os.dna_write_of_droplets(&filename, &data, redundancy, codec_kind, droplets)?;
        Ok((result, os.dna_stat(), os.strands_outside_practice(&filename)))
    });
    note_strands_outside_practice(&result.filename, &outside);
    if json {
        let mut value = serde_json::to_value(&result).unwrap();
        if let Some(plan) = plan {
            value["parity_plan"] = serde_json::to_value(plan).unwrap();
        }
        failure::print(&value);
    } else {
        if let (Some(plan), Some(channel)) = (plan, channel) {
            println!("{}", channel.describe(&plan));
        }
        println!("✓ {}", result);
        println!("\n{}", status);
    }
}

/// Why what the pool gives for `name` is not what was stored last under it, if
/// that is so or can be (see [`NucleOS::may_be_older`]).
fn older(os: &NucleOS, name: &str) -> Option<String> {
    os.may_be_older(name).then(|| {
        if os.catalog.contains_name(name) {
            format!("'{name}' is older than what was stored last under that name, or can be: that was lost with a damaged state of the pool. To settle it, store it again")
        } else {
            "it can have been stored by the audit log, and was then lost with a damaged state of the pool, unless its deletion could not be logged".to_string()
        }
    })
}

/// The answer that a pool has no such file.
fn not_found(os: &NucleOS, name: &str) -> String {
    format!("file '{name}' not found{}", older(os, name).map_or_else(String::new, |why| format!(": {why}")))
}

fn cmd_retrieve(name: &str, version: Option<u32>, to: Option<OutputFile>, pool: &PoolAt, json: bool) {
    let failed = |why: String| -> ! {
        fail!("Retrieve failed: {why}");
    };
    if let Some(to) = to {
        to.check().unwrap_or_else(|e| failed(e));
    }
    let mut os = open_pool(pool.dir, pool.passphrase);
    let name = &stored_as(&os, name);
    let older = older(&os, name).filter(|_| version.is_none());
    let answer = |value: serde_json::Value| failure::print(&match &older {
        Some(why) => failure::with_failure(value, why),
        None => value,
    });
    let result = match version {
        Some(version) => os.dna_read_version(name, version),
        None => os.dna_read(name),
    };
    match result {
        Ok(data) => {
            let selected_version = version.or_else(|| os.catalog.get_by_name(name).map(|f| f.version));
            let manifest_opt = selected_version
                .and_then(|version| os.catalog.get_version(name, version))
                .and_then(|f| f.manifest.as_ref())
                .and_then(|m| m.recovery_manifest.clone());
            if let Some(to) = to {
                to.write(&data).unwrap_or_else(|e| failed(format!("'{name}' was read, but {e}")));
            }
            if let (true, Some(OutputFile { path, .. })) = (json, to) {
                let json_val = serde_json::json!({
                    "filename": name,
                    "version": selected_version,
                    "size": data.len(),
                    "output": path.display().to_string(),
                    "recovery_manifest": manifest_opt
                });
                answer(json_val);
            } else if json {
                let (is_text, content) = text_or_hex(&data);
                let json_val = serde_json::json!({
                    "filename": name,
                    "version": selected_version,
                    "size": data.len(),
                    "is_text": is_text,
                    "content": content,
                    "recovery_manifest": manifest_opt
                });
                answer(json_val);
            } else {
                match to {
                    Some(OutputFile { path, .. }) => println!("✓ Wrote '{}' ({} bytes) to '{}'", name, data.len(), path.display()),
                    None => print_retrieved(&data),
                }
                if let Some(manifest) = manifest_opt {
                    eprintln!("\n--- Recovery Manifest ---");
                    eprintln!("Observed Error Rate: {:.4}%", manifest.observed_error_rate * 100.0);
                    eprintln!("Consensus Method:    {}", manifest.consensus_method);
                    eprintln!("Sequencing Profile:  {}", manifest.sequencing_profile);
                    if let Some(how) = &manifest.reads_sorted_by {
                        eprintln!("Reads Sorted By:     {how}");
                    }
                    eprintln!("Recovered Strands:   {}", manifest.recovered_strands);
                    eprintln!("ECC Success:         {}", manifest.ecc_success);
                    if manifest.observed_errors.strands > 0 {
                        eprintln!("Positions w/ errors: {} of {}", manifest.observed_errors.strands_with_errors, manifest.observed_errors.strands);
                    }
                }
            }
            record_reads(pool, os);
            // The bytes are there for whoever wants them, but they are not the
            // file's.
            if let Some(why) = older {
                eprintln!("Retrieve failed: {why}");
                std::process::exit(1);
            }
        }
        // The log has that it was asked for.
        Err(_) if !os.catalog.contains_name(name) => failed(not_found(&os, name)),
        Err(e) => failed(e),
    }
}

/// Puts a file's bytes on standard output: exactly them into a pipe or a
/// file, and as text on a terminal, where bytes that are not text would not
/// arrive as what they are.
fn text_or_hex(data: &[u8]) -> (bool, String) {
    match std::str::from_utf8(data) {
        Ok(text) => (true, text.to_string()),
        Err(_) => (false, data.iter().map(|byte| format!("{byte:02x}")).collect()),
    }
}

fn print_retrieved(data: &[u8]) {
    use std::io::{IsTerminal, Write};
    let mut stdout = std::io::stdout();
    if stdout.is_terminal() {
        match std::str::from_utf8(data) {
            Ok(text) => println!("{}", text),
            Err(_) => {
                fail!("Retrieve failed: the file is {} bytes that are not text; use --output FILE to write them to a file", data.len());
            }
        }
    } else if let Err(e) = stdout.write_all(data).and_then(|()| stdout.flush()) {
        fail!("Retrieve failed: could not write the file to standard output: {}", e);
    }
}

fn cmd_history(name: &str, pool_dir: &std::path::Path, passphrase: Option<&str>, json: bool) {
    let os = open_pool(pool_dir, passphrase);
    let name = &stored_as(&os, name);
    let versions = os.dna_history(name);
    if versions.is_empty() {
        fail!("History failed: {}", not_found(&os, name));
    }

    if json {
        failure::print(&versions);
    } else {
        println!("Version history for '{}':", name);
        for version in &versions {
            let current = if version.is_current { " (current)" } else { "" };
            println!(
                "  v{}{}: {} B, {:.2}× redundancy, codec={}, archive={}",
                version.version,
                current,
                version.size,
                version.redundancy,
                version.codec,
                version.file_id
            );
        }
    }
}

fn cmd_rename(old_name: &str, new_name: &str, pool: &PoolAt, json: bool) {
    let result = change_what_is_there(pool, "Rename failed", "nothing was renamed", |os| {
        let old_name = stored_to_change(os, old_name)?;
        let new_name = pool_name::for_rename(&os.catalog, &old_name, new_name)?;
        os.dna_rename(&old_name, &new_name)
    });
    if json {
        failure::print(&result);
    } else {
        println!(
            "Renamed '{}' to '{}' ({} version(s))",
            result.old_name, result.new_name, result.versions_moved
        );
    }
}

fn cmd_delete(name: &str, confirm: bool, pool: &PoolAt, json: bool) {
    if !confirm {
        fail!(
            "Delete refused: this removes '{}' and every stored version, and there is no way back; rerun with --confirm",
            name
        );
    }

    let result = change_what_is_there(pool, "Delete failed", "nothing was deleted", |os| {
        let name = stored_to_change(os, name)?;
        os.dna_delete(&name)
    });
    if json {
        failure::print(&result);
    } else if result.versions_removed == 0 {
        println!("✓ Nothing was left of '{}', and now it counts as deleted", result.filename);
    } else {
        println!(
            "✓ Deleted '{}' ({} strands across {} version(s))",
            result.filename, result.strands_removed, result.versions_removed
        );
    }
}

/// Says so if a file that was to be in strands a vendor can make has some that
/// could not be.
fn note_strands_outside_practice(name: &str, strands: &[String]) {
    if !strands.is_empty() {
        eprintln!(
            "Note: {} strand(s) of '{name}' are outside 40-60% GC or have a base more than 4 times in a row in every way to write them, and are in the nearest: {}. `nucle hardware order` holds each to the vendor's own limits.",
            strands.len(),
            strands.join(", ")
        );
    }
}

/// The plan for a stored file through a channel, from its own bytes and under
/// the codec it will be written with, and the id of the version it is for. The
/// pool is only read.
fn plan_migration(name: &str, redundancy: Option<usize>, codec: Option<&str>, channel: &parity_cli::Channel, pool: &PoolAt) -> Result<(String, parity_cli::Plan), String> {
    let mut os = try_open_pool(pool.dir, pool.passphrase)?;
    let name = pool_name::to_change(&os, name)?.name;
    let file = os.catalog.get_by_name(&name).cloned().ok_or_else(|| format!("file '{name}' not found"))?;
    let kind = |codec: &str| nucle_vfs::syscall::CodecKind::from_codec_name(codec).ok_or_else(|| format!("unknown codec '{codec}'; expected {}", nucle_vfs::syscall::CODECS));
    let codec = codec.unwrap_or(&file.codec);
    let data = os.dna_read(&name)?;
    drop(os);
    let plan = channel.plan(&data, kind(codec)?, codec, redundancy);
    if let Some(droplets) = plan.droplets().filter(|&droplets| kind(&file.codec) == kind("fountain") && droplets < file.data_strand_count) {
        eprintln!("Note: the plan for this channel writes {droplets} droplets, fewer than the {} that '{name}' has.", file.data_strand_count);
    }
    Ok((file.file_id, plan))
}

fn cmd_migrate(
    name: &str,
    redundancy: Option<usize>,
    codec: Option<&str>,
    channel: Option<&parity_cli::Channel>,
    pool: &PoolAt,
    json: bool,
) {
    // Planning takes seconds to minutes, and other commands can have the pool
    // meanwhile.
    let planned = channel.map(|channel| plan_migration(name, redundancy, codec, channel, pool).unwrap_or_else(|why| fail!("Migration failed: {}", why)));
    let (planned_for, plan) = planned.unzip();
    let (name, manifest, outside) = change_what_is_there(pool, "Migration failed", "nothing was migrated", |os| {
        let name = stored_to_change(os, name)?;
        if planned_for.as_ref().is_some_and(|planned_for| os.catalog.get_by_name(&name).is_none_or(|file| file.file_id != *planned_for)) {
            return Err(format!("another command changed '{name}' while this one planned for it. Run it again"));
        }
        let redundancy = redundancy.or(plan.as_ref().map(|plan| plan.parity()));
        let droplets = plan.as_ref().and_then(|plan| plan.droplets());
        let manifest = nucle_vfs::migrate::migrate_object_of_droplets(os, &name, redundancy, codec, droplets)?;
        let outside = os.strands_outside_practice(&name);
        Ok((name, manifest, outside))
    });
    note_strands_outside_practice(&name, &outside);
    if json {
        let mut value = serde_json::to_value(&manifest).unwrap();
        if let Some(plan) = plan {
            value["parity_plan"] = serde_json::to_value(plan).unwrap();
        }
        failure::print(&value);
    } else {
        if let (Some(plan), Some(channel)) = (plan, channel) {
            println!("{}", channel.describe(&plan));
        }
        println!("✓ Migrated file '{}' successfully.", name);
        println!("New Archive ID: {}", manifest.archive_id);
        println!("New Redundancy: {} parity strands", manifest.redundancy);
        println!("Codec:          {}", manifest.codec);
        println!("Profile:        {}", manifest.profile);
    }
}

fn cmd_extend_fountain(name: &str, droplets: usize, pool: &PoolAt, json: bool) {
    let result = change_what_is_there(pool, "Fountain extension failed", "nothing was added", |os| {
        let name = stored_to_change(os, name)?;
        os.dna_extend_fountain(&name, droplets)
    });
    if json {
        failure::print(&result);
    } else {
        println!(
            "Extended '{}' to version {} with {} Fountain droplets.",
            result.filename, result.version, result.data_strand_count
        );
    }
}

fn cmd_search(query: &str, top_k: usize, pool_dir: &std::path::Path, passphrase: Option<&str>, json: bool) {
    let os = open_pool(pool_dir, passphrase);
    let results = os.dna_search(query, top_k);
    if json {
        failure::print(&results);
    } else {
        if results.is_empty() {
            println!("No matching files found.");
        } else {
            println!("Search results for '{}':", query);
            for (i, r) in results.iter().enumerate() {
                println!("  {}. {}", i + 1, r);
            }
        }
    }
}

fn cmd_pool(pool_dir: &std::path::Path, passphrase: Option<&str>, json: bool) {
    let os = open_pool(pool_dir, passphrase);
    let status = os.dna_stat();
    if json {
        failure::print(&status);
    } else {
        println!("{}", status);
    }
}

fn cmd_list(prefix: &str, pool_dir: &std::path::Path, passphrase: Option<&str>, json: bool) {
    let os = open_pool(pool_dir, passphrase);
    let named: std::collections::HashSet<String> = pool_name::under(&os.catalog, prefix).into_iter().collect();
    let files: Vec<_> = os.dna_list("").into_iter().filter(|file| named.contains(&file.filename)).collect();
    if json {
        failure::print(&files);
    } else if files.is_empty() {
        if prefix.is_empty() {
            println!("No files stored.");
        } else {
            println!("No files under '{}'.", prefix);
        }
    } else {
        for f in &files {
            println!(
                "  {} ({} B, {}d+{}p strands, {:.1}×)",
                f.filename, f.size, f.data_strands, f.parity_strands, f.redundancy
            );
        }
    }
}

fn cmd_capacity(max_nucleotides: Option<usize>, unlimited: bool, pool: &PoolAt, json: bool) {
    // Any explicit setting request (either --unlimited or a value)
    // persists the new configuration; omitting both just reports status.
    let status = |os: &NucleOS| (os.dna_stat().total_nucleotides, os.max_nucleotides());
    let (used, limit) = if unlimited || max_nucleotides.is_some() {
        change_pool(pool, "Setting the capacity failed", "the limit was not changed", |os| {
            os.set_max_nucleotides(if unlimited { None } else { max_nucleotides });
            Ok(status(os))
        })
    } else {
        status(&open_pool(pool.dir, pool.passphrase))
    };
    if json {
        let json_val = serde_json::json!({
            "max_nucleotides": limit,
            "used_nucleotides": used,
        });
        failure::print(&json_val);
    } else {
        match limit {
            Some(max) => println!("Capacity: {} / {} nucleotides used", used, max),
            None => println!("Capacity: {} nucleotides used (unlimited)", used),
        }
    }
}

fn cmd_audit(tail: Option<usize>, pool_dir: &std::path::Path, passphrase: Option<&str>, json: bool) {
    // Whether the pool still has what the log says, unless it takes a key that is
    // not given to look.
    if passphrase.is_some() || !nucle_vfs::crypto::is_encrypted(pool_dir) {
        if let Err(why) = try_open_pool(pool_dir, passphrase) {
            failure::warn(&why);
        }
    }
    let events = match nucle_vfs::audit::read_events(pool_dir) {
        Ok(events) => events,
        Err(e) => {
            fail!("Failed to read audit log at '{}': {}", pool_dir.display(), e);
        }
    };

    let shown: Vec<_> = match tail {
        Some(n) => {
            let start = events.len().saturating_sub(n);
            events[start..].to_vec()
        }
        None => events,
    };

    if json {
        failure::print(&shown);
    } else if shown.is_empty() {
        println!("No audit events recorded yet.");
    } else {
        for e in &shown {
            let status = if e.success { "OK" } else { "FAILED" };
            let archive = e.archive_id.as_deref().unwrap_or("-");
            println!(
                "  [{}] {:<6} {:<8} {} ({}) -- {}",
                e.timestamp, status, e.operation, e.filename, archive, e.detail
            );
        }
    }
}

fn cmd_confirm_users(add: Option<String>, remove: Option<String>, pool_dir: &std::path::Path, json: bool) {
    let policy = if add.is_some() || remove.is_some() {
        nucle_vfs::confirm_policy::change(pool_dir, |policy| {
            if let Some(user) = add.filter(|user| !policy.allowed_users.contains(user)) {
                policy.allowed_users.push(user);
            }
            policy.allowed_users.retain(|user| Some(user) != remove.as_ref());
        })
    } else {
        nucle_vfs::confirm_policy::load(pool_dir)
    };
    let policy = policy.unwrap_or_else(|e| {
        fail!("Failed to read or change the pool config at '{}': {e}", pool_dir.display());
    });

    if json {
        failure::print(&policy);
    } else if policy.allowed_users.is_empty() {
        println!("No confirm-allowlist configured -- any OS user may pass --confirm.");
    } else {
        println!("Confirm-allowlist: {}", policy.allowed_users.join(", "));
    }
}

fn cmd_encrypt_pool(pool: &PoolAt, finish: bool, json: bool) {
    let Some(passphrase) = pool.passphrase else {
        fail!("Encrypting a pool requires a passphrase: pass --pool-key <passphrase> or set NUCLEOS_POOL_PASSPHRASE.");
    };

    // Opened with no passphrase: if the pool is already encrypted, this
    // fails with open()'s own clear "is encrypted" error, which is
    // exactly the right refusal here too.
    let files = if finish {
        NucleOS::finish_encryption(pool.dir, MAX_FILES, passphrase).unwrap_or_else(|e| {
            fail!("Failed to encrypt pool: {e}");
        })
    } else {
        change_pool(&PoolAt { passphrase: None, only_encrypted: false, ..*pool }, "Failed to encrypt pool", "it was not encrypted", |os| {
            os.enable_encryption(pool.dir, passphrase)?;
            Ok(os.catalog.len())
        })
    };
    note_damaged_state(pool.dir, "It is encrypted with the pool's key now, and `nucle decrypt-pool` gives it back as it was");
    if json {
        failure::print_line(serde_json::json!({"status": "encrypted", "files": files}));
    } else {
        println!("✓ Pool at '{}' is now encrypted at rest, with {files} file(s) in it.", pool.dir.display());
    }
}

/// Says that a damaged state of the pool is still there, and in which form.
fn note_damaged_state(pool_dir: &std::path::Path, form: &str) {
    let kept = nucle_durable::damaged_path(&pool_dir.join(nucle_vfs::syscall::STATE_FILE_NAME));
    if kept.exists() {
        eprintln!("Note: '{}', a damaged state of the pool, is kept, since it can be all that is left of a file. {form}. Remove it if you do not need it.", kept.display());
    }
}

fn cmd_decrypt_pool(pool: &PoolAt, json: bool) {
    if pool.passphrase.is_none() {
        fail!("Decrypting a pool requires its current passphrase: pass --pool-key <passphrase> or set NUCLEOS_POOL_PASSPHRASE.");
    }

    change_what_is_there(pool, "Failed to decrypt pool", "it was not decrypted", |os| os.disable_encryption(pool.dir));
    note_damaged_state(pool.dir, "It is in plain text again, unless it was damaged when it was encrypted");
    if json {
        failure::print_line(serde_json::json!({"status": "decrypted"}));
    } else {
        println!("✓ Pool at '{}' is no longer encrypted.", pool.dir.display());
    }
}

fn cmd_scan(prefix: &str, pool: &PoolAt, json: bool) {
    let mut os = open_pool(pool.dir, pool.passphrase);
    let names = pool_name::under(&os.catalog, prefix);
    let report = os.dna_scan_files(&names);
    let mut wrong = Vec::new();
    if report.corrupted > 0 {
        wrong.push(format!("{} of {} files cannot be read", report.corrupted, report.total_files));
    }
    if os.state_is_damaged() {
        wrong.push(format!("the state of the pool at '{}' is damaged", pool.dir.display()));
    }
    let lost: Vec<String> = os.files_lost().into_iter().filter(|name| pool_name::usual(name).starts_with(&pool_name::usual(prefix))).map(|name| format!("'{name}'")).collect();
    if !lost.is_empty() {
        wrong.push(format!("stored by the audit log, and not there any more: {}", lost.join(", ")));
    }
    let old = names.iter().filter(|name| os.may_be_older(name)).count();
    if old > 0 {
        wrong.push(format!("{old} of {} files are older than what was stored last under their names, or can be", report.total_files));
    }
    let wrong = wrong.join("; ");
    if json {
        let value = serde_json::to_value(&report).unwrap();
        failure::print(&if wrong.is_empty() { value } else { failure::with_failure(value, &wrong) });
    } else {
        print!("{}", report);
    }

    // A scan reads every file, and records what it found out about each one
    // as a retrieve does.
    record_reads(pool, os);

    if !wrong.is_empty() {
        eprintln!("Scan: {wrong}.");
        std::process::exit(1);
    }
}

fn cmd_serve(bind: &str, port: u16, pool_dir: &std::path::Path, passphrase: Option<&str>, json: bool) {
    let addr = format!("{}:{}", bind, port);
    let server = match tiny_http::Server::http(&addr) {
        Ok(s) => s,
        Err(e) => {
            fail!("Failed to start metrics server on '{}': {}", addr, e);
        }
    };
    if json {
        failure::print_line(serde_json::json!({"serving": format!("http://{addr}/metrics"), "pool_dir": pool_dir.display().to_string()}));
    } else {
        println!("Serving Prometheus metrics at http://{}/metrics (pool: '{}')", addr, pool_dir.display());
        println!("Press Ctrl+C to stop.");
    }

    for request in server.incoming_requests() {
        let response = metrics_response(request.method(), request.url(), pool_dir, passphrase);
        let _ = request.respond(response);
    }
}

/// Builds the response for one request -- a pure function, independent
/// of the server loop itself, so it can be exercised directly in tests
/// without actually binding a socket.
fn metrics_response(
    method: &tiny_http::Method,
    url: &str,
    pool_dir: &std::path::Path,
    passphrase: Option<&str>,
) -> tiny_http::Response<std::io::Cursor<Vec<u8>>> {
    if *method != tiny_http::Method::Get {
        return tiny_http::Response::from_string("Method Not Allowed\n").with_status_code(405);
    }
    match url {
        "/metrics" => {
            // Re-opened fresh on every single scrape, deliberately --
            // other processes (real nucle store/retrieve/etc. CLI
            // invocations) are mutating pool_dir concurrently while this
            // server runs, so a cached snapshot from startup would go
            // stale immediately. Errors (a locked/corrupted pool, a
            // wrong passphrase) surface as one failed scrape, not a
            // crashed exporter -- the whole point of a long-running
            // process is that one bad read shouldn't take it down.
            let opened = match passphrase {
                Some(p) => nucle_vfs::syscall::NucleOS::open_encrypted(pool_dir, 100, p),
                None => nucle_vfs::syscall::NucleOS::open(pool_dir, 100),
            };
            let by_flag = KEY_BY_FLAG.load(std::sync::atomic::Ordering::Relaxed);
            let meant = |os: NucleOS| if by_flag && !os.is_encrypted() { Err(not_encrypted(pool_dir).err().unwrap_or_default()) } else { Ok(os) };
            match opened.and_then(meant).and_then(|os| nucle_vfs::metrics::collect(&os, pool_dir)) {
                Ok(m) => {
                    let header = tiny_http::Header::from_bytes(
                        &b"Content-Type"[..],
                        &b"text/plain; version=0.0.4; charset=utf-8"[..],
                    ).unwrap();
                    tiny_http::Response::from_string(m.to_prometheus_text()).with_header(header)
                }
                Err(e) => tiny_http::Response::from_string(format!("scrape failed: {}\n", e)).with_status_code(500),
            }
        }
        "/" => tiny_http::Response::from_string("NucleOS metrics exporter -- see /metrics\n"),
        _ => tiny_http::Response::from_string("Not Found\n").with_status_code(404),
    }
}

/// Lists tenant names under `base_pool_dir/tenants/` -- the *untenanted*
/// base directory, not whatever `--tenant` resolved to, since this
/// command's whole job is enumerating tenants rather than operating
/// inside one. A `tenants/` directory that doesn't exist yet just means
/// zero tenants so far, not an error.
fn cmd_tenants(base_pool_dir: &std::path::Path, json: bool) {
    let names = tenant::names(base_pool_dir).unwrap_or_else(|e| {
        fail!("{e}");
    });

    if json {
        failure::print(&names);
    } else if names.is_empty() {
        println!("No tenants found under '{}'.", base_pool_dir.join("tenants").display());
    } else {
        for name in &names {
            println!("  {}", name);
        }
    }
}

fn block_failure(message: impl std::fmt::Display) -> ! {
    fail!("Block-device operation failed: {}", message);
}

fn cmd_block(action: BlockAction, json: bool) {
    use nucle_blockdev::{ImageDevice, RewritableNanoporeBlockDevice, RewritableNanoporeConfig};
    use nucle_blockdev::{SynthesisArrayBlockDevice, SynthesisArrayConfig};

    let warn = |device: &dyn ImageDevice| {
        if let Some(notice) = device.recovery_notice() {
            failure::warn(notice);
        }
    };

    match action {
        BlockAction::Create {
            image,
            backend,
            block_size,
            capacity_blocks,
            parity,
            coverage,
            latency_ms,
            array_parallelism,
            force,
        } => {
            let path = std::path::Path::new(&image);
            if block_size == 0 || capacity_blocks == 0 {
                block_failure("block-size and capacity-blocks must both be greater than zero");
            }
            nucle_blockdev::check_dimensions(capacity_blocks, coverage.unwrap_or(1)).unwrap_or_else(|e| block_failure(e));

            let device: Box<dyn ImageDevice> = match backend.as_str() {
                "synthesis-array" => {
                    let mut config = SynthesisArrayConfig::new(block_size, capacity_blocks);
                    if let Some(parity) = parity { config.parity_strands_per_block = parity; }
                    if let Some(coverage) = coverage { config.coverage_depth = coverage.max(1); }
                    if let Some(ms) = latency_ms { config.write_latency = std::time::Duration::from_millis(ms); }
                    if let Some(parallelism) = array_parallelism {
                        if parallelism == 0 { block_failure("array-parallelism must be greater than zero"); }
                        config.array_parallelism = parallelism;
                    }
                    Box::new(SynthesisArrayBlockDevice::new(config))
                }
                "rewritable-nanopore" => {
                    if array_parallelism.is_some() {
                        block_failure("array-parallelism only applies to the synthesis-array backend");
                    }
                    let mut config = RewritableNanoporeConfig::new(block_size, capacity_blocks);
                    if let Some(parity) = parity { config.parity_strands_per_block = parity; }
                    if let Some(coverage) = coverage { config.coverage_depth = coverage.max(1); }
                    if let Some(ms) = latency_ms { config.op_latency = std::time::Duration::from_millis(ms); }
                    Box::new(RewritableNanoporeBlockDevice::new(config))
                }
                other => block_failure(format!(
                    "unknown backend '{}'; expected synthesis-array or rewritable-nanopore",
                    other
                )),
            };
            device.create(path, force).unwrap_or_else(|e| {
                let hint = if e.contains("already exists") { "; use --force to replace it" } else { "" };
                block_failure(format!("{e}{hint}"))
            });

            if json {
                println!("{}", serde_json::json!({
                    "status": "created",
                    "image": image,
                    "backend": backend,
                    "block_size": block_size,
                    "capacity_blocks": capacity_blocks,
                }));
            } else {
                println!(
                    "✓ Created {} block-device image '{}' ({} blocks × {} B)",
                    backend, image, capacity_blocks, block_size
                );
            }
        }
        BlockAction::Info { image } => {
            let path = std::path::Path::new(&image);
            let backend = nucle_blockdev::image_backend(path).unwrap_or_else(|e| block_failure(e));
            let device = nucle_blockdev::open_image(path).unwrap_or_else(|e| block_failure(e));
            warn(device.as_ref());
            let (block_size, capacity_blocks, rewritable, written_blocks) =
                (device.block_size(), device.capacity_blocks(), device.is_rewritable(), device.written_blocks());
            if json {
                failure::print(&serde_json::json!({
                    "image": image,
                    "backend": backend,
                    "block_size": block_size,
                    "capacity_blocks": capacity_blocks,
                    "capacity_bytes": block_size as u128 * capacity_blocks as u128,
                    "written_blocks": written_blocks,
                    "rewritable": rewritable,
                    "channel": nucle_blockdev::CHANNEL.name(),
                }));
            } else {
                println!("Image:          {}", image);
                println!("Backend:        {}", backend);
                println!("Block size:     {} bytes", block_size);
                println!("Capacity:       {} blocks", capacity_blocks);
                println!("Written blocks: {}", written_blocks);
                println!("Rewritable:     {}", if rewritable { "yes" } else { "no" });
                println!("Channel:        {}, the older one: blocks come back more often than from real pools", nucle_blockdev::CHANNEL.name());
            }
        }
        BlockAction::Write { image, lba, file } => {
            let path = std::path::Path::new(&image);
            let data = nucle_vfs::input::read(&file).unwrap_or_else(|e| block_failure(format!("failed to read '{}': {e}", file)));
            nucle_blockdev::update_image(path, |device| {
                warn(device);
                device.write_block(lba, &data).map_err(|e| e.to_string())
            })
            .unwrap_or_else(|e| block_failure(e));
            if json {
                failure::print_line(serde_json::json!({"status": "written", "image": image, "lba": lba, "bytes": data.len()}));
            } else {
                println!("✓ Wrote {} bytes to block {} in '{}'", data.len(), lba, image);
            }
        }
        BlockAction::Read { image, lba, output, force } => {
            let path = std::path::Path::new(&image);
            let to = OutputFile::new(&output, force);
            to.check().unwrap_or_else(|e| block_failure(e));
            let ((read, verified, may_be_old), not_saved) = nucle_blockdev::read_image(path, |device| {
                warn(device);
                (device.read_block(lba), device.is_verified(lba), device.may_be_old(lba))
            })
            .unwrap_or_else(|e| block_failure(e));
            if let Some(why) = not_saved {
                eprintln!("Note: that the block was read is not saved in the image, so the next read draws the same noise: {why}");
            }
            let data = read.unwrap_or_else(|e| block_failure(e));
            if !verified {
                eprintln!(
                    "Warning: block {lba} has no checksum, because an older release wrote or saved it, so these bytes cannot be verified; writing \
                     the block again gives it one"
                );
            }
            to.write(&data).unwrap_or_else(|e| block_failure(e));
            // Its checksum says that this was written once, and not that it was
            // the last.
            let why = may_be_old.then(|| format!("block {lba} may be older than what was last written to it, since an older copy of the image was opened after damage. Its bytes are in '{output}'"));
            if json {
                let value = serde_json::json!({"status": "read", "image": image, "lba": lba, "bytes": data.len(), "output": output, "verified": verified && !may_be_old, "may_be_old": may_be_old});
                failure::print_line(match &why {
                    Some(why) => failure::with_failure(value, why),
                    None => value,
                });
            } else if !may_be_old {
                println!("✓ Read {} bytes from block {} into '{}'", data.len(), lba, output);
            }
            if let Some(why) = why {
                eprintln!("Block-device operation failed: {why}");
                std::process::exit(1);
            }
        }
    }
}

fn cmd_simulate(file: &str, profile: &str, coverage: usize, copies: f64, storage: Option<(f64, f64, String)>, json: bool) {
    let data = match nucle_vfs::input::read(file) {
        Ok(d) => d,
        Err(e) => {
            fail!("Error reading '{}': {}", file, e);
        }
    };

    let codec = TernaryCodec::new(TernaryConfig::no_overlap());
    let encoded = match codec.encode(&data) {
        Ok(e) => e,
        Err(e) => {
            fail!("Encoding failed: {}", e);
        }
    };

    let hw_profile = parse_hw_profile(profile);

    let mut config = SimulationConfig::realistic(hw_profile, coverage as u32, 42).with_copies(at_least_some(copies));
    if let Some((years, celsius, medium_name)) = &storage {
        let Some(medium) = nucle_synth::decay::StorageMedium::parse(medium_name) else {
            fail!("Unknown storage medium '{}'. Use: encapsulated, bone, silica", medium_name);
        };
        config = config.with_storage(medium, *celsius, *years);
    }

    let engine = NoiseEngine::new(config);
    let result = engine.simulate(&encoded);

    if json {
        let mut json_val = serde_json::json!({
            "profile": profile,
            "channel": result.config.channel.name(),
            "coverage": coverage,
            "copies": copies,
            "input_strands": encoded.strand_count(),
            "strands_read": result.strands_read,
            "output_strands": result.output_strand_count,
            "error_rate": result.avg_error_rate(),
            "survival_rate": result.survival_rate()
        });
        if let Some((years, celsius, medium)) = &storage {
            json_val["storage"] = serde_json::json!({
                "years": years, "celsius": celsius, "medium": medium, "decayed_molecules": result.decayed_count
            });
        }
        failure::print(&json_val);
    } else {
        println!("╔══════════════════════════════════════╗");
        println!("║     Synthesis Simulation Results     ║");
        println!("╠══════════════════════════════════════╣");
        println!("║ Profile:    {:>24} ║", profile);
        println!("║ Coverage:   {:>24}×║", coverage);
        println!("║ Copies:     {:>13} per strand ║", copies);
        println!("║ Input:      {:>20} strands ║", encoded.strand_count());
        println!("║ Output:     {:>22} reads ║", result.output_strand_count);
        println!("║ Error rate: {:>23.4}% ║", result.avg_error_rate() * 100.0);
        println!("║ Read:       {:>14.1}% of strands ║", result.survival_rate() * 100.0);
        if let Some((years, celsius, medium)) = &storage {
            println!("║ Stored:     {:>13} y @ {:>5.1}°C ║", years, celsius);
            println!("║ Medium:     {:>24} ║", medium);
            println!("║ Decayed:    {:>18} molecules ║", result.decayed_count);
        }
        println!("╚══════════════════════════════════════╝");
    }
}

/// `--copies` as given; exits if it is not a positive number.
fn at_least_some(copies: f64) -> f64 {
    if !(copies > 0.0 && copies.is_finite()) {
        fail!("--copies must be more than 0");
    }
    copies
}

/// The profile a command was given, with a note on standard error where its
/// figures need one. Shared across bench/simulate/pipeline commands.
fn parse_hw_profile(profile: &str) -> HardwareProfile {
    let parsed = match profile.to_lowercase().as_str() {
        "illumina" => HardwareProfile::Illumina,
        "nanopore" => HardwareProfile::OxfordNanopore,
        "nanopore-sup" => HardwareProfile::OxfordNanoporeSup,
        "twist" => HardwareProfile::TwistBioscience,
        "idt" => HardwareProfile::Idt,
        "column-synthesis" => HardwareProfile::ColumnSynthesis,
        "pristine" => HardwareProfile::Pristine,
        "array-hifi" => HardwareProfile::ArrayHighFidelity,
        "array-lofi" => HardwareProfile::ArrayLowFidelity,
        _ => {
            fail!("Unknown profile: {}. Use: illumina, nanopore, nanopore-sup, twist, idt, column-synthesis, pristine, array-hifi, array-lofi", profile);
        }
    };
    if let Some(caveat) = parsed.caveat() {
        eprintln!("Note: the profile '{profile}' is {caveat}.");
    }
    parsed
}

/// Estimated synthesis cost per nucleotide (USD) for a hardware profile.
/// A lookup, not a simulation output — cost isn't derivable from the noise
/// model, but the function is profile-aware so callers stay centralized.
fn profile_cost_per_base(profile: HardwareProfile) -> f64 {
    match profile {
        HardwareProfile::TwistBioscience => 0.00015,
        HardwareProfile::Illumina => 0.0001,
        HardwareProfile::OxfordNanopore | HardwareProfile::OxfordNanoporeSup => 0.00005,
        HardwareProfile::Idt => 0.00012,
        HardwareProfile::ColumnSynthesis => 0.00008,
        HardwareProfile::Pristine => 0.00001,
        // Array oligo pools: chip synthesis, priced like Twist.
        HardwareProfile::ArrayHighFidelity | HardwareProfile::ArrayLowFidelity => 0.00015,
    }
}

/// Reads per strand in [`estimate_recovery_probability`].
const BENCH_READS: u32 = 10;

/// How often a codec's strands bring a file back without parity, from
/// [`BENCH_READS`] reads per strand, voted, of `copies` molecules of each:
/// each trial runs the channel, the vote and the codec's decoder.
fn estimate_recovery_probability(codec: &dyn DnaCodec, data: &[u8], profile: HardwareProfile, copies: f64, trials: u64) -> f64 {
    if profile == HardwareProfile::Pristine {
        return 1.0;
    }
    let Ok(encoded) = codec.encode(data) else {
        return 0.0;
    };
    let lengths: Vec<usize> = encoded.strands.iter().map(nucle_codec::base::DnaStrand::len).collect();
    let mut successes = 0u64;
    for t in 0..trials {
        let sim_result = NoiseEngine::new(SimulationConfig::realistic(profile, BENCH_READS, 9000 + t).with_copies(copies)).simulate(&encoded);
        let mut groups = vec![Vec::new(); encoded.strands.len()];
        for read in sim_result.pool.strands {
            groups[read.source].push(read.sequence);
        }
        let voted = nucle_ecc::pipeline::vote_groups_of_lengths(&groups, &lengths);
        let strands = voted.into_iter().flatten().map(|v| v.sequence).collect();
        // As a read decodes them, which finds the wrong ones among droplets.
        if codec.decode_right(&nucle_codec::base::StrandCollection::from_strands(strands, data.len()), false, &|back| back == data).is_some() {
            successes += 1;
        }
    }
    successes as f64 / trials as f64
}

/// Fill in the `recovery_probability`/`estimated_cost_usd` fields that
/// `nucle_codec::benchmark::benchmark_codec` intentionally leaves `None`
/// (it can't depend on `nucle_synth`). This is the one place with access
/// to codec + synth + ecc together, so it does the real computation.
fn enrich_benchmark_result(result: &mut BenchmarkResult, codec: &dyn DnaCodec, data: &[u8], profile: HardwareProfile) {
    result.recovery_probability = Some(estimate_recovery_probability(codec, data, profile, nucle_synth::molecules::DEFAULT_COPIES, 20));
    result.recovery_probability_at_10_copies = Some(estimate_recovery_probability(codec, data, profile, 10.0, 20));
    result.estimated_cost_usd = Some(result.total_nucleotides as f64 * profile_cost_per_base(profile));
}

fn cmd_bench(file: Option<&str>, profile: &str, json: bool) {
    let data = if let Some(f) = file {
        match nucle_vfs::input::read(f) {
            Ok(d) => d,
            Err(e) => {
                fail!("Error reading '{}': {}", f, e);
            }
        }
    } else {
        b"The quick brown fox jumps over the lazy dog. \
          NucleOS benchmarks all available DNA codecs.".to_vec()
    };

    let hw_profile = parse_hw_profile(profile);

    let codecs: Vec<Box<dyn DnaCodec>> = vec![
        Box::new(TernaryCodec::new(TernaryConfig::no_overlap())),
        Box::new(TernaryCodec::new(TernaryConfig::default())),
        Box::new(YinYangCodec::new(YinYangConfig::default())),
        Box::new(nucle_codec::screened::ScreenedYinYang::default()),
        Box::new(FountainCodec::new(FountainConfig::default())),
        Box::new(FountainCodec::new(FountainConfig {
            overhead: 1.50,
            ..FountainConfig::unscreened()
        })),
    ];

    let mut results = Vec::new();
    for codec in &codecs {
        if let Ok(mut result) = benchmark_codec(codec.as_ref(), &data) {
            enrich_benchmark_result(&mut result, codec.as_ref(), &data, hw_profile);
            results.push(result);
        }
    }
    let report = ComparisonReport::new(results);

    if json {
        failure::print(&report);
    } else {
        println!("Benchmarking codecs on {} bytes of data (profile: {})...", data.len(), profile);
        println!("Recovery is without parity, from {BENCH_READS} reads per strand of {} copies of each.\n", nucle_synth::molecules::DEFAULT_COPIES);
        println!("{}", report);
    }
}

/// How often a file may be lost through the channel `nucle benchmark` and
/// `nucle pipeline` plan parity for, as for `nucle store --channel`.
const PLANNED_LOSS: f64 = 0.001;

/// What `nucle benchmark` runs on when it is given no file: the fixtures of
/// `docs/examples`, built in, so that they are the same files wherever it
/// runs.
const BENCHMARK_FILES: [(&str, &[u8]); 4] = [
    ("small_text.txt", include_bytes!("../../docs/examples/fixtures/small_text.txt")),
    ("archive.bin", include_bytes!("../../docs/examples/fixtures/archive.bin")),
    ("sample.fasta", include_bytes!("../../docs/examples/fixtures/sample.fasta")),
    ("image.png", include_bytes!("../../docs/examples/fixtures/image.png")),
];

fn cmd_benchmark(file: Option<&str>, profile: &str, redundancy: Option<usize>, copies: &[f64], json: bool) {
    let hw_profile = parse_hw_profile(profile);

    let files_to_bench: Vec<(String, Vec<u8>)> = if let Some(f) = file {
        match nucle_vfs::input::read(f) {
            Ok(d) => vec![(f.to_string(), d)],
            Err(e) => {
                fail!("Error reading '{}': {}", f, e);
            }
        }
    } else {
        BENCHMARK_FILES.iter().map(|(name, data)| (name.to_string(), data.to_vec())).collect()
    };

    /// Reads per strand.
    const COVERAGE: u32 = 10;
    let mut results = Vec::new();
    // A pristine channel has no molecules to count.
    let copies: Vec<f64> = if hw_profile == HardwareProfile::Pristine { copies[..1].to_vec() } else { copies.iter().map(|&c| at_least_some(c)).collect() };
    let runs = files_to_bench.iter().flat_map(|(name, data)| copies.iter().map(move |&copies| (name, data, copies)));

    for (name, data, copies) in runs {
        let noise_cfg = SimulationConfig::realistic(hw_profile, COVERAGE, 42).with_copies(copies);

        let mut os = NucleOS::new(10);
        if hw_profile != HardwareProfile::Pristine {
            os = os.with_noise(noise_cfg);
        }
        let filename = std::path::Path::new(name)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(name);

        let parity = redundancy.map_or_else(|| os.plan_parity(data, CodecKind::Ternary, PLANNED_LOSS).map(|plan| plan.parity), Ok);
        let (per_stripe, write_result) = match parity.and_then(|parity| Ok((parity, os.dna_write(filename, data, parity)?))) {
            Ok(written) => written,
            Err(e) => {
                eprintln!("Benchmark store failed for '{}': {}", filename, e);
                continue;
            }
        };

        let codec = TernaryCodec::new(TernaryConfig::no_overlap());
        let encoded = codec.encode(data).unwrap();
        let engine = NoiseEngine::new(os.noise_config.clone());
        let sim_res = engine.simulate(&encoded);
        let observed_error_rate = sim_res.avg_error_rate();

        let read_result = os.dna_read(filename);
        let recovery_ok = match read_result {
            Ok(ref recovered) => recovered == data,
            Err(_) => false,
        };

        // Real codec-level metrics (GC distribution, homopolymer violations,
        // density) instead of re-deriving them ad hoc — reuses the same
        // benchmark_codec() the `bench` command uses, avoiding duplicate logic.
        let codec_bench = benchmark_codec(&codec, data).ok();
        // Parity strands are as long as data strands, and are made too.
        let of_data: usize = encoded.strands.iter().map(nucle_codec::base::DnaStrand::len).sum();
        let total_nt = of_data as f64 * write_result.total_strand_count as f64 / write_result.data_strand_count.max(1) as f64;
        let estimated_cost = total_nt * profile_cost_per_base(hw_profile);

        results.push(serde_json::json!({
            "file": filename,
            "size_bytes": data.len(),
            "strands": write_result.total_strand_count,
            "parity_strands": write_result.parity_strand_count,
            "parity": per_stripe,
            "parity_planned": redundancy.is_none(),
            "coverage": COVERAGE,
            "copies": copies,
            "observed_error_rate": observed_error_rate,
            "recovery_ok": recovery_ok,
            "estimated_cost_usd": estimated_cost,
            "avg_gc_content": codec_bench.as_ref().map(|b| b.avg_gc_content),
            "gc_distribution": codec_bench.as_ref().map(|b| b.gc_distribution.clone()),
            "max_homopolymer": codec_bench.as_ref().map(|b| b.max_homopolymer),
            "homopolymer_violation_count": codec_bench.as_ref().map(|b| b.homopolymer_violation_count),
        }));
    }

    if json {
        failure::print(&results);
    } else {
        println!("Reads per strand: {COVERAGE}. Copies: molecules of each strand taken from the tube, on average.");
        match redundancy {
            None => println!("Parity: Reed-Solomon strands per stripe, planned so that a file is lost at most once in {:.0} times.", 1.0 / PLANNED_LOSS),
            Some(_) => println!("Parity: Reed-Solomon strands per stripe, as given; without -r it is planned for the reads."),
        }
        println!("╔═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╗");
        println!("║                                        NucleOS Full-Pipeline Benchmark                                              ║");
        println!("╠═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╣");
        println!("║ {:<18} │ {:>7} │ {:>7} │ {:>6} │ {:>7} │ {:>10} │ {:>7} │ {:>9} │ {:>6} │ {:>6} ║",
            "File", "Size(B)", "Strands", "Parity", "Copies", "Error Rate", "Recover", "Cost(USD)", "GC%", "HpolV");
        println!("╟────────────────────┼─────────┼─────────┼────────┼─────────┼────────────┼─────────┼───────────┼────────┼────────╢");
        for r in &results {
            println!("║ {:<18} │ {:>7} │ {:>7} │ {:>6} │ {:>7} │ {:>9.2}% │ {:>7} │ ${:>8.4} │ {:>5.1}% │ {:>6} ║",
                r["file"].as_str().unwrap(),
                r["size_bytes"].as_u64().unwrap(),
                r["strands"].as_u64().unwrap(),
                r["parity"].as_u64().unwrap(),
                r["copies"].as_f64().unwrap(),
                r["observed_error_rate"].as_f64().unwrap() * 100.0,
                if r["recovery_ok"].as_bool().unwrap() { "PASS" } else { "FAIL" },
                r["estimated_cost_usd"].as_f64().unwrap(),
                r["avg_gc_content"].as_f64().unwrap_or(0.0) * 100.0,
                r["homopolymer_violation_count"].as_u64().unwrap_or(0),
            );
        }
        println!("╚═════════════════════════════════════════════════════════════════════════════════════════════════════════════════════╝");
    }
}

/// Warn (never hard-fail) if any package a `.nsl` source file imports has
/// drifted from what `nucle.lock` recorded. Best-effort: if the source
/// can't be read/parsed, or there's no lock file, this silently does
/// nothing — the real compile step reports the actual error either way.
fn warn_on_lock_mismatch(source_path: &str) {
    let Some(lock) = load_lock_file() else {
        return;
    };
    let Ok(content) = nucle_vfs::input::read_to_string(source_path) else {
        return;
    };
    let Ok(tokens) = nucle_lang::Lexer::new(&content).tokenize() else {
        return;
    };
    let Ok(program) = nucle_lang::Parser::new(tokens).parse_program() else {
        return;
    };

    let mut checked = std::collections::HashSet::new();
    for decl in &program.declarations {
        let nucle_lang::Declaration::Import(import) = decl else {
            continue;
        };
        if !checked.insert(import.source.clone()) {
            continue;
        }
        let Some(locked) = lock.find(&import.source) else {
            continue;
        };
        let Some(manifest_json) = nucle_lang::package::find_package_manifest_json(&import.source) else {
            continue;
        };
        let sources = nucle_lang::package::checksum_sources(&import.source);
        let actual = nucle_lang::lockfile::compute_checksum(manifest_json, &sources);
        if actual != locked.checksum {
            eprintln!(
                "Warning: package '{}' has drifted from {} (locked={}, actual={}). Run 'nucle package lock' to refresh.",
                import.source, nucle_lang::lockfile::LOCK_FILE_NAME, locked.checksum, actual
            );
        }
    }
}

fn cmd_check(source: &str, json: bool) {
    warn_on_lock_mismatch(source);
    let report = match nucle_lang::check_source_file(source) {
        Ok(report) => report,
        Err(e) => {
            if json {
                let err_report = serde_json::json!({
                    "ok": false,
                    "language": nucle_lang::LANGUAGE_VERSION,
                    "diagnostics": [{
                        "level": "error",
                        "message": e.to_string(),
                    }],
                    "error": { "message": e.to_string(), "line": null },
                });
                failure::print(&err_report);
            } else {
                eprintln!("NucleScript check failed: {}", e);
            }
            std::process::exit(1);
        }
    };

    if json {
        let mut value = serde_json::to_value(&report).unwrap();
        value["language"] = nucle_lang::LANGUAGE_VERSION.into();
        failure::print(&value);
    } else {
        let source_text = nucle_vfs::input::read_to_string(source).unwrap_or_default();
        for diagnostic in &report.diagnostics {
            println!("{}", nucle_lang::diagnostics::render_snippet(source, &source_text, diagnostic));
        }
        if report.ok {
            match report.diagnostics.len() {
                0 => println!("Check status: OK (no errors or warnings)"),
                1 => println!("Check status: OK (1 warning)"),
                n => println!("Check status: OK ({n} warnings)"),
            }
        }
    }

    if !report.ok {
        std::process::exit(1);
    }
}

fn cmd_explain(source: &str, json: bool) {
    let source_content = match nucle_vfs::input::read_to_string(source) {
        Ok(content) => content,
        Err(e) if json => did_not_compile(source, &nucle_lang::CompileError::Io { path: source.to_string(), source: e }, true),
        Err(e) => {
            fail!("Error reading file '{}': {}", source, e);
        }
    };

    let tokens = match nucle_lang::lexer::Lexer::new(&source_content).tokenize() {
        Ok(t) => t,
        Err(e) if json => did_not_compile(source, &e.into(), true),
        Err(e) => {
            fail!("Lex error: {}", e);
        }
    };

    let program = match nucle_lang::parser::Parser::new(tokens).parse_program() {
        Ok(p) => p,
        Err(e) if json => did_not_compile(source, &e.into(), true),
        Err(e) => {
            fail!("Parse error: {}", e);
        }
    };

    let summary = nucle_lang::effects::explained(&program);
    let mir_program = nucle_lang::middle::lower_program(&program);
    let notes = mir_program.notes;

    if json {
        let declarations: Vec<serde_json::Value> = summary
            .declarations
            .iter()
            .map(|decl| {
                let mut value = serde_json::to_value(decl).unwrap();
                value["effects"] = decl.effects.kinds().map(|effect| effect.to_string()).collect::<Vec<_>>().into();
                value
            })
            .collect();
        // Effects are worked out for a program that `check` refuses too, but
        // the value says that it does.
        let diagnostics = diagnostics_of(source);
        let ok = diagnostics.iter().all(|d| d.level != nucle_lang::DiagnosticLevel::Error);
        let value = serde_json::json!({
            "ok": ok,
            "language": nucle_lang::LANGUAGE_VERSION,
            "diagnostics": diagnostics,
            "notes": notes,
            "declarations": declarations,
        });
        failure::print(&value);
        if !ok {
            std::process::exit(1);
        }
        return;
    }

    let explanation = nucle_lang::diagnostics::generate_explanation(&notes, &summary);
    println!("{}", explanation);
}

fn cmd_fmt(source: &str, check: bool, write: bool, json: bool) {
    // `-` reads the buffer to format from stdin instead of a file --
    // what the VS Code extension's format-on-save provider uses, since
    // it must format the in-memory (possibly unsaved) document content,
    // not whatever is currently on disk. There is no file to write back
    // to in that mode.
    let is_stdin = source == "-";
    if is_stdin && write {
        fail!("--write cannot be used when formatting stdin ('-'): there is no file to write to");
    }

    let source_content = if is_stdin {
        let mut buffer = String::new();
        if let Err(e) = std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer) {
            fail!("Error reading stdin: {}", e);
        }
        buffer
    } else {
        match nucle_vfs::input::read_to_string(source) {
            Ok(content) => content,
            Err(e) if json => did_not_compile(source, &nucle_lang::CompileError::Io { path: source.to_string(), source: e }, true),
            Err(e) => {
                fail!("Error reading file '{}': {}", source, e);
            }
        }
    };

    let formatted = match nucle_lang::format_source(&source_content) {
        Ok(formatted) => formatted,
        // The text may have come from stdin, so it is looked at again as text.
        Err(e) if json => {
            let compiled = nucle_lang::Lexer::new(&source_content).tokenize().map_err(nucle_lang::CompileError::Lex);
            let parsed = compiled.and_then(|tokens| nucle_lang::Parser::new(tokens).parse_program().map_err(nucle_lang::CompileError::Parse));
            did_not_compile(source, &parsed.err().unwrap_or_else(|| nucle_lang::CompileError::Execution(e.to_string())), true)
        }
        Err(e) => {
            fail!("Format failed: {}", e);
        }
    };

    if json {
        let already = formatted == source_content;
        let formatted_now = already || write;
        let mut value = serde_json::json!({"ok": !check || formatted_now, "language": nucle_lang::LANGUAGE_VERSION, "file": source, "formatted": formatted_now});
        if write {
            if !already {
                if let Err(e) = nucle_durable::replace(source.as_ref(), formatted.as_bytes()) {
                    fail!("Error writing file '{source}': {e}");
                }
            }
            value["written"] = (!already).into();
        } else if !check {
            value["content"] = formatted.into();
        }
        failure::print(&value);
        if check && !formatted_now {
            std::process::exit(1);
        }
        return;
    }

    if is_stdin {
        print!("{}", formatted);
        return;
    }

    if check {
        if formatted == source_content {
            println!("{} is already formatted", source);
        } else {
            fail!("{} is not formatted; run `nucle fmt --write {}` to fix", source, source);
        }
        return;
    }

    if write {
        if formatted == source_content {
            println!("{} is already formatted", source);
        } else if let Err(e) = nucle_durable::replace(source.as_ref(), formatted.as_bytes()) {
            fail!("Error writing file '{}': {}", source, e);
        } else {
            println!("Formatted {}", source);
        }
        return;
    }

    print!("{}", formatted);
}

fn cmd_test(source: &str, json: bool) {
    // As `compile_errors`, where those of the checker are.
    let wrong = |error: nucle_lang::CompileError| -> ! {
        let mut errors = serde_json::to_value(diagnostics_of(source)).unwrap();
        if errors.as_array().is_some_and(|errors| errors.is_empty()) {
            errors = serde_json::json!([{ "level": "error", "message": error.to_string() }]);
        }
        let value = serde_json::json!({ "ok": false, "language": nucle_lang::LANGUAGE_VERSION, "compile_errors": errors, "results": [] });
        failure::print(&value);
        std::process::exit(1);
    };
    let source_content = match nucle_vfs::input::read_to_string(source) {
        Ok(content) => content,
        Err(e) if json => wrong(nucle_lang::CompileError::Io { path: source.to_string(), source: e }),
        Err(e) => {
            fail!("Error reading file '{}': {}", source, e);
        }
    };

    let tokens = match nucle_lang::Lexer::new(&source_content).tokenize() {
        Ok(t) => t,
        Err(e) if json => wrong(e.into()),
        Err(e) => {
            fail!("Lex error: {}", e);
        }
    };
    let program = match nucle_lang::Parser::new(tokens).parse_program() {
        Ok(p) => p,
        Err(e) if json => wrong(e.into()),
        Err(e) => {
            fail!("Parse error: {}", e);
        }
    };

    let base_dir = std::path::Path::new(source).parent().unwrap_or_else(|| std::path::Path::new("."));
    let report = nucle_lang::run_tests(&program, base_dir);

    if json {
        let json_report = serde_json::json!({
            "ok": report.all_passed(),
            "language": nucle_lang::LANGUAGE_VERSION,
            "compile_errors": report.compile_errors,
            "results": report.results.iter().map(|r| serde_json::json!({
                "name": r.name,
                "passed": r.passed,
                "failures": r.failures.iter().map(|f| serde_json::json!({
                    "message": f.message,
                    "line": f.span.line,
                    "column": f.span.column,
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        });
        failure::print(&json_report);
        if !report.all_passed() {
            std::process::exit(1);
        }
        return;
    }

    if !report.compile_errors.is_empty() {
        for diagnostic in &report.compile_errors {
            println!("{}", nucle_lang::diagnostics::render_snippet(source, &source_content, diagnostic));
        }
        std::process::exit(1);
    }

    if report.results.is_empty() {
        println!("no test blocks found in {}", source);
        return;
    }

    for result in &report.results {
        if result.passed {
            println!("test {} ... ok", result.name);
        } else {
            println!("test {} ... FAILED", result.name);
        }
    }

    let failed: Vec<_> = report.results.iter().filter(|r| !r.passed).collect();
    if !failed.is_empty() {
        println!("\nfailures:");
        for result in &failed {
            println!("\n---- {} ----", result.name);
            for failure in &result.failures {
                println!("{}:{}: {}", source, failure.span.line, failure.message);
            }
        }
    }

    println!(
        "\ntest result: {}. {} passed; {} failed",
        if failed.is_empty() { "ok" } else { "FAILED" },
        report.results.len() - failed.len(),
        failed.len()
    );

    if !failed.is_empty() {
        std::process::exit(1);
    }
}

/// Runs a program on `pool` and saves that as one change, or in memory.
fn cmd_run(source: &str, pool: Option<&PoolAt>, json: bool) {
    warn_on_lock_mismatch(source);
    let run = nucle_lang::load_source_file(source).unwrap_or_else(|e| did_not_compile(source, &e, json));
    // The line of the statement that failed, which is all a message lacks.
    let failed_at = std::cell::Cell::new(None);
    let run = |os: &mut NucleOS| {
        run(os).map_err(|e| {
            let message = if let nucle_lang::CompileError::Execution(message) = e { message } else { e.to_string() };
            failed_at.set(nucle_lang::take_run_trace().failed_at.map(|span| span.line));
            message
        })
    };
    let at_line = |message: &str| failed_at.get().map_or_else(|| message.to_string(), |line| format!("line {line}: {message}"));
    let stop = |message: &str, text: String| -> ! {
        if json {
            let value = serde_json::json!({
                "ok": false,
                "language": nucle_lang::LANGUAGE_VERSION,
                "diagnostics": diagnostics_of(source),
                "error": { "message": message, "line": failed_at.get() },
                "pool_dir": pool.map(|pool| pool.dir),
                "saved": false,
            });
            failure::print(&value);
        } else {
            eprintln!("{text}");
        }
        std::process::exit(1);
    };
    let Some(pool) = pool else {
        let mut os = NucleOS::new(MAX_FILES);
        let report = run(&mut os).unwrap_or_else(|e| stop(&e, format!("NucleScript failed: {}", at_line(&e))));
        if json {
            return print_run(&report, None, os.catalog.len());
        }
        println!("{report}");
        if !os.catalog.is_empty() {
            println!(
                "The pools of this run were in memory only, and the {} file(s) in them are gone. `nucle --pool-dir DIR run {source}` keeps them{}.",
                os.catalog.len(),
                if std::env::var_os("NUCLEOS_POOL_DIR").is_some() { "; NUCLEOS_POOL_DIR is set, and does not count for `run`" } else { "" }
            );
        }
        return;
    };
    let failure = std::cell::RefCell::new(None);
    let report = try_change_pool_if(pool, "NucleScript failed", "nothing the program did was saved", |os| {
        run(os)
            .map(|report| {
                let changed = report.changed;
                (report, changed)
            })
            .map_err(|e| {
                let text = format!("{}\nNothing the program did was saved: the pool at '{}' is as it was before the run.", at_line(&e), pool.dir.display());
                *failure.borrow_mut() = Some(e);
                text
            })
    })
    .unwrap_or_else(|text| {
        let message = failure.take().unwrap_or_else(|| text.clone());
        stop(&message, text)
    });
    if json {
        return print_run(&report, Some(pool.dir), 0);
    }
    println!("{report}");
    if report.changed {
        println!("What this run did is saved in the pool at '{}'.", pool.dir.display());
    } else {
        println!("This run changed nothing in the pool at '{}'.", pool.dir.display());
    }
}

/// A run that finished, for `--json`. `lost` files were in memory only.
fn print_run(report: &nucle_lang::ExecutionReport, pool_dir: Option<&std::path::Path>, lost: usize) {
    let value = serde_json::json!({
        "ok": true,
        "language": nucle_lang::LANGUAGE_VERSION,
        "diagnostics": report.type_report.diagnostics,
        "steps": report.steps,
        "simulated": report.simulated,
        "pool": report.pool_status,
        "pool_dir": pool_dir,
        "saved": pool_dir.is_some() && report.changed,
        "files_in_memory_only": lost,
    });
    failure::print(&value);
}

/// What `nucle check` says of a source file.
fn diagnostics_of(source: &str) -> Vec<nucle_lang::Diagnostic> {
    nucle_lang::check_source_file(source).map_or_else(|_| Vec::new(), |report| report.diagnostics)
}

/// Says why `source` cannot be run, planned or explained, and exits.
fn did_not_compile(source: &str, error: &nucle_lang::CompileError, json: bool) -> ! {
    if json {
        let message = match error {
            // They are the diagnostics.
            nucle_lang::CompileError::Type(_) => "type check failed".to_string(),
            _ => error.to_string(),
        };
        let value = serde_json::json!({
            "ok": false,
            "language": nucle_lang::LANGUAGE_VERSION,
            "diagnostics": diagnostics_of(source),
            "error": { "message": message, "line": null },
        });
        failure::print(&value);
    } else {
        eprintln!("NucleScript failed: {error}");
    }
    std::process::exit(1);
}

fn cmd_doc(source: &str, output: Option<OutputFile>, json: bool) {
    let source_content = match nucle_vfs::input::read_to_string(source) {
        Ok(content) => content,
        Err(e) if json => did_not_compile(source, &nucle_lang::CompileError::Io { path: source.to_string(), source: e }, true),
        Err(e) => {
            fail!("Error reading file '{}': {}", source, e);
        }
    };
    let tokens = match nucle_lang::Lexer::new(&source_content).tokenize() {
        Ok(t) => t,
        Err(e) if json => did_not_compile(source, &nucle_lang::CompileError::Lex(e), true),
        Err(e) => {
            fail!("Lex error: {}", e);
        }
    };
    let program = match nucle_lang::Parser::new(tokens).parse_program() {
        Ok(p) => p,
        Err(e) if json => did_not_compile(source, &nucle_lang::CompileError::Parse(e), true),
        Err(e) => {
            fail!("Parse error: {}", e);
        }
    };

    let docs = nucle_lang::generate_docs(&program);
    if let Some(out) = output {
        if let Err(e) = out.write(docs.as_bytes()) {
            fail!("Writing the documentation failed: {}", e);
        }
    }
    match output {
        _ if json => print_made(serde_json::json!({"ok": true, "language": nucle_lang::LANGUAGE_VERSION, "file": source}), &docs, output),
        Some(out) => println!("Wrote documentation to {}", out.path.display()),
        None => print!("{}", docs),
    }
}

/// Scaffolds a minimal, immediately-runnable NucleScript project --
/// `main.nsl` deliberately needs no external sample file (no `store` of a
/// real path), so `nucle check`/`nucle run` succeed against it completely
/// unmodified, matching `cargo new`/`npm init`'s "it just works" bar.
fn cmd_new(name: &str, json: bool) {
    let dir = std::path::Path::new(name);
    if dir.exists() {
        fail!("Error: '{}' already exists", name);
    }
    if let Err(e) = fs::create_dir_all(dir) {
        fail!("Error creating directory '{}': {}", name, e);
    }

    let project_name = dir.file_name().and_then(|n| n.to_str()).unwrap_or(name);

    let main_nsl = r#"/// Entry point for this NucleScript project.
pool archive: DnaPool {
    codec: Ternary,
    redundancy: 3x,
    profile: Illumina
}

let noisy: Pool<Illumina, 0.35%> = simulate archive under Illumina
let recovered: Pool<Recovered> = consensus_vote(noisy, coverage: 10x)
"#;

    let readme = format!(
        r#"# {project_name}

A NucleScript project, scaffolded by `nucle new`.

## Getting started

```bash
nucle check main.nsl          # compile-only validation, no hardware/execution
nucle run main.nsl            # compile and execute
nucle test main.nsl           # run any `test {{ ... }}` blocks
nucle fmt main.nsl --write    # format in place
nucle doc main.nsl            # generate Markdown docs from `///` comments
```

`nucle.lock` records checksums for any packages you install with `nucle
package install <name>` -- see the main NucleOS repository's
`docs/packages.md` for the bundled `@nuclescript/*` presets.
"#
    );

    let lock = nucle_lang::lockfile::LockFile::default().to_json().unwrap_or_else(|_| "{}".to_string());

    let files = [
        (dir.join("main.nsl"), main_nsl.to_string()),
        (dir.join("README.md"), readme),
        (dir.join(nucle_lang::lockfile::LOCK_FILE_NAME), lock),
    ];
    for (path, content) in &files {
        if let Err(e) = fs::write(path, content) {
            fail!("Error writing '{}': {}", path.display(), e);
        }
    }

    if json {
        let files: Vec<String> = files.iter().map(|(path, _)| path.display().to_string()).collect();
        failure::print(&serde_json::json!({"project": project_name, "directory": dir.display().to_string(), "files": files}));
        return;
    }

    println!("Created NucleScript project '{}' in ./{}", project_name, dir.display());
    println!("\nNext steps:");
    println!("  cd {}", dir.display());
    println!("  nucle run main.nsl");
}

/// The pool that a program is to run on, to try what it does there: nothing of
/// that is saved. None if `run` would keep nothing, or would make a new pool.
fn kept_pool(pool: Option<&PoolAt>) -> Result<Option<NucleOS>, String> {
    let Some(pool) = pool else { return Ok(None) };
    check_the_key_is_for(pool.dir, pool.passphrase)?;
    if !nucle_vfs::pool_files::is_there(pool.dir) {
        return Ok(None);
    }
    try_open_pool(pool.dir, pool.passphrase).map(|os| Some(os.apart()))
}

fn cmd_plan(source: &str, pool: Option<&PoolAt>, json: bool) {
    let text = match nucle_vfs::input::read_to_string(source) {
        Ok(text) => text,
        Err(e) if json => did_not_compile(source, &nucle_lang::CompileError::Io { path: source.to_string(), source: e }, true),
        Err(e) => {
            fail!("Error reading '{}': {}", source, e);
        }
    };
    let kept = kept_pool(pool).unwrap_or_else(|why| fail!("{why}"));
    let held: Option<Vec<String>> = kept.map(|os| os.catalog.list().iter().map(|file| file.filename.clone()).collect());
    let plan = nucle_lang::compile_for_simulation_on(&text, std::path::Path::new(source).parent(), held.as_deref()).unwrap_or_else(|e| did_not_compile(source, &e, json));
    if !json {
        println!("{plan}");
        return;
    }
    let steps: Vec<serde_json::Value> = plan
        .steps
        .iter()
        .map(|step| {
            let mut value = serde_json::to_value(step.operation()).unwrap();
            // What the step hangs on, in the words of the text form.
            value["when"] = step.conditions().iter().map(|when| when.to_string()).collect::<Vec<_>>().into();
            value
        })
        .collect();
    let value = serde_json::json!({
        "ok": true,
        "language": nucle_lang::LANGUAGE_VERSION,
        "diagnostics": plan.type_report.diagnostics,
        "notes": plan.optimiser_notes,
        "steps": steps,
        "pool_dir": pool.filter(|_| held.is_some()).map(|pool| pool.dir),
    });
    failure::print(&value);
}

fn cmd_packages(json: bool) {
    let manifest = nucle_lang::package::presets_manifest();
    if json {
        failure::print(&[&manifest]);
        return;
    }
    println!("NucleScript packages\n");
    println!("{} {} ({})", manifest.name, manifest.version, manifest.import_source);
    println!("{}", manifest.description);
    println!("\nExports:");
    for export in manifest.exports {
        println!("  - {} [{}] {}", export.name, export.kind, export.description);
    }
}
fn load_lock_file() -> Option<nucle_lang::lockfile::LockFile> {
    let content = fs::read_to_string(nucle_lang::lockfile::LOCK_FILE_NAME).ok()?;
    match nucle_lang::lockfile::LockFile::from_json(&content) {
        Ok(lock) => Some(lock),
        Err(e) => {
            eprintln!("Warning: {} is not valid JSON: {}", nucle_lang::lockfile::LOCK_FILE_NAME, e);
            None
        }
    }
}

fn cmd_package(action: PackageAction, json: bool) {
    match action {
        PackageAction::List => {
            let index = nucle_lang::package::registry_index();
            if json {
                failure::print(&index);
            } else {
                println!("Packages in {}:\n", nucle_lang::package::REGISTRY_INDEX_PATH);
                for entry in &index.packages {
                    println!("  {} {} ({})", entry.name, entry.version, entry.import);
                    println!("    {}", entry.description);
                }
            }
        }
        PackageAction::Install { name } => {
            let Some(manifest) = nucle_lang::package::find_package(&name) else {
                fail!("Package '{}' not found in {}.", name, nucle_lang::package::REGISTRY_INDEX_PATH);
            };
            let resolved_name = manifest.name.clone();
            nucle_lang::package::register_package(manifest);

            if json {
                let json_val = serde_json::json!({
                    "status": "Installed",
                    "package": resolved_name
                });
                failure::print(&json_val);
            } else {
                println!("✓ Installed package '{}' successfully.", resolved_name);
            }
        }
        PackageAction::Verify { name } => {
            let Some(manifest) = nucle_lang::package::find_package(&name) else {
                fail!("Package '{}' not found in {}.", name, nucle_lang::package::REGISTRY_INDEX_PATH);
            };

            let mut errors = nucle_lang::package::validate_manifest(&manifest);

            let checksum_status = match (load_lock_file(), nucle_lang::package::find_package_manifest_json(&name)) {
                (Some(lock), Some(manifest_json)) => match lock.find(&manifest.import_source) {
                    Some(locked) => {
                        let sources = nucle_lang::package::checksum_sources(&name);
                        let actual = nucle_lang::lockfile::compute_checksum(manifest_json, &sources);
                        if actual == locked.checksum {
                            "match".to_string()
                        } else {
                            errors.push(format!(
                                "checksum mismatch against {}: locked={}, actual={}",
                                nucle_lang::lockfile::LOCK_FILE_NAME, locked.checksum, actual
                            ));
                            "mismatch".to_string()
                        }
                    }
                    None => format!("not present in {}", nucle_lang::lockfile::LOCK_FILE_NAME),
                },
                _ => format!("no {} found — run 'nucle package lock' to create one", nucle_lang::lockfile::LOCK_FILE_NAME),
            };

            let verified = errors.is_empty();

            if json {
                let json_val = serde_json::json!({
                    "verified": verified,
                    "errors": errors,
                    "package": manifest.name,
                    "checksum_status": checksum_status,
                });
                let json_val = if verified { json_val } else { failure::with_failure(json_val, &errors.join("; ")) };
                failure::print(&json_val);
            } else {
                println!("Checksum: {}", checksum_status);
                if verified {
                    println!("✓ Package '{}' verified successfully.", manifest.name);
                } else {
                    println!("✗ Package verification failed for '{}':", manifest.name);
                    for e in &errors {
                        println!("  - {}", e);
                    }
                }
            }
            if !verified {
                std::process::exit(1);
            }
        }
        PackageAction::Inspect { name } => {
            let Some(manifest) = nucle_lang::package::find_package(&name) else {
                fail!("Package '{}' not found in {}.", name, nucle_lang::package::REGISTRY_INDEX_PATH);
            };
            let errors = nucle_lang::package::validate_manifest(&manifest);
            if json {
                let json_val = serde_json::json!({
                    "manifest": manifest,
                    "validation_errors": errors,
                    "valid": errors.is_empty()
                });
                failure::print(&json_val);
            } else {
                if !errors.is_empty() {
                    println!("⚠ Manifest validation errors found for '{}':", manifest.name);
                    for e in &errors {
                        println!("  - {}", e);
                    }
                    println!();
                }
                println!("Package:      {}", manifest.name);
                println!("Version:      {}", manifest.version);
                println!("Import:       {}", manifest.import_source);
                println!("License:      {}", manifest.license);
                println!("Description:  {}", manifest.description);
                println!("Repository:   {}", manifest.repository.url);
                println!("\nExports:");
                for export in &manifest.exports {
                    println!("  - {} [{}] {}", export.name, export.kind, export.description);
                }
            }
        }
        PackageAction::Lock => {
            let mut lock = load_lock_file().unwrap_or_default();
            let index = nucle_lang::package::registry_index();
            for entry in &index.packages {
                let (Some(manifest), Some(manifest_json)) = (
                    nucle_lang::package::find_package(&entry.name),
                    nucle_lang::package::find_package_manifest_json(&entry.name),
                ) else {
                    continue;
                };
                let sources = nucle_lang::package::checksum_sources(&entry.name);
                lock.upsert(nucle_lang::lockfile::generate(&manifest, manifest_json, &sources));
            }
            let content = lock.to_json().unwrap();
            if let Err(e) = nucle_durable::replace(nucle_lang::lockfile::LOCK_FILE_NAME.as_ref(), content.as_bytes()) {
                fail!("Failed to write {}: {}", nucle_lang::lockfile::LOCK_FILE_NAME, e);
            }
            if json {
                println!("{}", content);
            } else {
                println!("✓ Wrote {} with {} package(s).", nucle_lang::lockfile::LOCK_FILE_NAME, lock.packages.len());
            }
        }
    }
}

/// What an export does, beside the sources it is of.
struct ExportTo<'a> {
    /// Gives one source's requests, with the strands of those for synthesis.
    compile: &'a dyn Fn(&str) -> Result<Compiled, String>,
    /// Where a file-export provider writes. With several sources, each gets
    /// its own path (an index before the extension).
    output: &'a str,
    force: bool,
    provider: &'a str,
    confirm: bool,
    /// Latency of `mock-delayed` only.
    simulated_delay_ms: u64,
    pool_dir: &'a std::path::Path,
    json: bool,
}

/// One source's hardware requests, with the strands of those for synthesis.
struct Compiled {
    requests: Vec<nucle_lang::hardware::HardwareRequest>,
    strands: export_strands::Strands,
}

/// Compiles one NucleScript source file down to its hardware requests —
/// shared by both the single- and multi-source export paths so the
/// compile/collect sequence (in particular, the typecheck confirm-gate: a
/// program missing `confirm hardware`/`confirm physical_key` in source must
/// never reach the export step) can't silently diverge between them. What
/// the batch leaves out goes to stderr.
fn compile_source(source: &str, kept: Option<&PoolAt>, pool: &order_cli::PoolArgs, passphrase: Option<&str>) -> Result<Compiled, String> {
    let content = nucle_vfs::input::read_to_string(source).map_err(|e| format!("Error reading source file '{}': {}", source, e))?;
    let base_dir = std::path::Path::new(source).parent().unwrap_or_else(|| std::path::Path::new("."));
    let mut plan = nucle_lang::compile_in(&content, Some(base_dir)).map_err(|e| format!("NucleScript {}", e))?;
    let batch = nucle_lang::hardware::requests_of_program_on(&mut plan, base_dir, kept_pool(kept)?)?;
    let mut requests = batch.requests;
    let strands = export_strands::add_strands(&mut requests, source, || kept_pool(kept), pool, passphrase)?;
    let mut notes = batch.notes;
    notes.extend(strands.notes.iter().filter(|note| !notes.contains(note)).cloned().collect::<Vec<_>>());
    for note in &notes {
        eprintln!("Note: {}: {}", source, note);
    }
    Ok(Compiled { requests, strands })
}

/// Says that a batch names what to make without holding the strands. A
/// vendor is not sent such a batch; one for a person to act on is written.
fn note_missing_strands(source: &str, strands: &export_strands::Strands) {
    if let Some(why) = &strands.missing {
        eprintln!("Note: {source}: the batch names what to synthesize and does not hold all of the strands: {why}");
    }
}

/// Inserts `_<index>` before a path's extension, so multiple concurrent
/// file-export submissions in one invocation never race on the same path
/// (e.g. `batch.json` -> `batch_1.json`, `batch_2.json`, ...).
fn indexed_output_path(base: &str, index: usize) -> String {
    let path = std::path::Path::new(base);
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("batch");
    let ext = path.extension().and_then(|s| s.to_str());
    let file_name = match ext {
        Some(ext) => format!("{}_{}.{}", stem, index, ext),
        None => format!("{}_{}", stem, index),
    };
    match path.parent().filter(|p| !p.as_os_str().is_empty()) {
        Some(parent) => parent.join(file_name).to_string_lossy().into_owned(),
        None => file_name,
    }
}

/// Whether the batches can be written to these paths, before the first is.
fn check_outputs<'a>(provider: &str, paths: impl IntoIterator<Item = &'a str>, force: bool) {
    for path in paths.into_iter().filter(|_| provider == "file-export") {
        OutputFile::new(path, force).check().unwrap_or_else(|e| fail!("Export failed: {e}"));
    }
}

fn cmd_hardware(subcommand: HardwareSubcommand, pool_dir: &std::path::Path, named: Option<&PoolAt>, passphrase: Option<&str>, json: bool) {
    match subcommand {
        HardwareSubcommand::Capabilities { provider } => cmd_hardware_capabilities(provider.as_deref(), json),
        HardwareSubcommand::Order { source, vendor, out, force, pool } => {
            order_cli::cmd_order(order_cli::OrderArgs { source, vendor, out, force, pool }, named, passphrase, json)
        }
        HardwareSubcommand::Export {
            source,
            output,
            force,
            provider,
            config,
            job_file,
            confirm,
            simulated_delay_ms,
            pool,
        } => {
            let compile = |source: &str| compile_source(source, named, &pool, passphrase);
            let to = ExportTo { compile: &compile, output: &output, force, provider: &provider, confirm, simulated_delay_ms, pool_dir, json };
            if let Err(error) = validate_cli_provider(&provider) {
                fail!("{}", error);
            }
            if hardware_cli::is_vendor_provider(&provider) {
                let Some(config) = config else {
                    fail!("provider '{}' requires --config <vendor-config.json>", provider);
                };
                export_vendor(&source, std::path::Path::new(&config), std::path::Path::new(&job_file), to);
            } else if config.is_some() {
                fail!("--config is only valid with twist, idt, illumina, or nanopore");
            } else if source.len() == 1 {
                export_single(&source[0], to);
            } else {
                export_multiple(&source, to);
            }
        }
        HardwareSubcommand::Status { job_file, config } => vendor_status(
            std::path::Path::new(&job_file),
            std::path::Path::new(&config),
            json,
        ),
    }
}

fn cmd_hardware_capabilities(provider: Option<&str>, json: bool) {
    let capabilities: Vec<_> = nucle_hardware::VENDOR_CAPABILITIES
        .iter()
        .filter(|capabilities| provider.is_none_or(|name| capabilities.name == name))
        .collect();
    if capabilities.is_empty() {
        fail!("unknown vendor '{}'; expected twist, idt, illumina, or nanopore", provider.unwrap_or_default());
    }

    if json {
        let values: Vec<_> = capabilities.iter().map(|capabilities| serde_json::json!({
            "provider": capabilities.name,
            "request_types": capabilities.request_kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>(),
            "profiles": capabilities.profiles,
            "resumable": capabilities.resumable,
            "networked": capabilities.networked,
            "live_discovery": false,
        })).collect();
        if values.len() == 1 {
            failure::print(&values[0]);
        } else {
            failure::print(&values);
        }
        return;
    }

    for capabilities in capabilities {
        println!("{}", capabilities.name);
        println!("  Request types: {}", capabilities.request_kinds.iter().map(|kind| kind.as_str()).collect::<Vec<_>>().join(", "));
        println!("  Profiles: {}", capabilities.profiles.join(", "));
        println!("  Resumable: {}", if capabilities.resumable { "yes" } else { "no" });
        println!("  Live discovery: no (static adapter contract)");
    }
}

fn validate_cli_provider(provider: &str) -> Result<(), String> {
    match provider {
        "file-export" | "mock" | "mock-delayed" | "twist" | "idt" | "illumina" | "nanopore" => Ok(()),
        other => Err(format!(
            "provider '{}' is not available through the CLI; expected file-export, mock, mock-delayed, twist, idt, illumina, or nanopore.",
            other
        )),
    }
}

fn export_vendor(sources: &[String], config_path: &std::path::Path, job_file: &std::path::Path, to: ExportTo) {
    let ExportTo { compile, provider: provider_name, confirm, pool_dir, json, .. } = to;
    let mut submissions = Vec::new();
    for source in sources {
        let Compiled { requests, strands } = match compile(source) {
            Ok(compiled) => compiled,
            Err(error) => {
                fail!("Failed to compile '{}': {}", source, error);
            }
        };
        submissions.push(PendingSource {
            source: source.clone(),
            output_path: String::new(),
            requests,
            strands,
        });
    }

    let any_effectful = submissions
        .iter()
        .any(|submission| nucle_hardware::count_effectful(&submission.requests) > 0);
    if any_effectful && !confirm {
        fail!("Refusing to submit: vendor batch contains cost-bearing/destructive requests without --confirm.");
    }
    if any_effectful && confirm {
        if let Err(error) = nucle_vfs::confirm_policy::check(pool_dir) {
            fail!("Refusing to submit: {}", error);
        }
    }

    let provider = match hardware_cli::load_vendor_config(config_path, provider_name) {
        Ok(provider) => provider,
        Err(error) => {
            fail!("Vendor configuration error: {}", error);
        }
    };
    for submission in &submissions {
        if let Err(error) = provider.validate_batch(&submission.requests) {
            let missing = submission.strands.missing.as_ref().map_or_else(String::new, |why| format!("\n  {why}"));
            fail!("Refusing to submit '{}': {}{missing}", submission.source, error);
        }
    }
    if let Err(error) = hardware_cli::check_order_format(config_path) {
        fail!("Refusing to submit: {}", error);
    }
    let mut job_writer = match hardware_cli::JobWriter::create(job_file, provider_name) {
        Ok(writer) => writer,
        Err(error) => {
            fail!("{}", error);
        }
    };

    let mut submitted = Vec::new();
    for submission in &submissions {
        let handle = nucle_hardware::submit_with_confirmation_async(provider.provider(), &submission.requests, confirm);
        let accepted = match handle {
            Ok(handle) => handle.resume_token().ok_or_else(|| match handle.status() {
                nucle_hardware::JobStatus::Unknown(why) => ("Unknown", format!("It is not known whether '{}' was submitted: {why}", submission.source)),
                nucle_hardware::JobStatus::Failed(why) => ("Failed", format!("Vendor submission failed for '{}': {why}", submission.source)),
                other => ("Failed", format!("Vendor submission failed for '{}': provider returned non-resumable status {other:?}", submission.source)),
            }),
            Err(error) => Err(("Failed", format!("Refusing to submit '{}': {}", submission.source, error))),
        };
        let resume_token = match accepted {
            Ok(token) => token,
            Err((status, error)) => {
                let why = if submitted.is_empty() {
                    job_writer.discard();
                    error
                } else {
                    format!("{error}\nThe jobs accepted before it are in '{}': {}", job_file.display(), submitted.len())
                };
                eprintln!("{why}");
                if json {
                    failure::print(&failure::with_failure(serde_json::json!({ "source": submission.source, "provider": provider_name, "status": status }), &why));
                }
                std::process::exit(1);
            }
        };
        let entry = hardware_cli::JobEntry {
            source: submission.source.clone(),
            resume_token,
            requests_count: submission.requests.len(),
            effectful_requests_confirmed: nucle_hardware::count_effectful(&submission.requests) > 0,
            oligos: (submission.strands.oligos > 0).then_some(submission.strands.oligos),
            strands_sha256: export_strands::sha256(&submission.requests),
        };
        if let Err(error) = job_writer.append(&entry) {
            fail!(
                "CRITICAL: '{}' was accepted by provider '{}' but its resume token could not be persisted: {}",
                submission.source, provider_name, error
            );
        }
        submitted.push(entry);
    }

    if json {
        let jobs: Vec<_> = submitted
            .iter()
            .map(|entry| {
                serde_json::json!({
                    "source": entry.source,
                    "status": "Submitted",
                    "provider": provider_name,
                    "job_file": job_file,
                    "requests_count": entry.requests_count,
                    "effectful_requests_confirmed": entry.effectful_requests_confirmed,
                    "oligos": entry.oligos,
                    "strands_sha256": entry.strands_sha256,
                    "primers": submissions.iter().find(|s| s.source == entry.source).map(|s| s.strands.primers_json()),
                })
            })
            .collect();
        if jobs.len() == 1 {
            failure::print(&jobs[0]);
        } else {
            failure::print(&jobs);
        }
    } else {
        for submission in &submissions {
            submission.strands.print();
        }
        for entry in &submitted {
            println!(
                "✓ [{}] Submitted to {}; resume with: nucle hardware status {} --config {}",
                entry.source,
                provider_name,
                job_file.display(),
                config_path.display()
            );
        }
    }
}

fn vendor_status(job_file: &std::path::Path, config_path: &std::path::Path, json: bool) {
    let hardware_cli::JobFile { provider: provider_name, entries, cut_short } = match hardware_cli::load_job_file(job_file) {
        Ok(contents) => contents,
        Err(error) => {
            fail!("{}", error);
        }
    };
    if let Some(cut_short) = cut_short {
        eprintln!("Warning: {}", cut_short);
    }
    let provider = match hardware_cli::load_vendor_config(config_path, &provider_name) {
        Ok(provider) => provider,
        Err(error) => {
            fail!("Vendor configuration error: {}", error);
        }
    };

    let mut statuses = Vec::new();
    for entry in entries {
        let status = match provider.resume(&entry.resume_token) {
            Ok(handle) => handle.status(),
            Err(error) => nucle_hardware::JobStatus::Unknown(error),
        };
        statuses.push((entry, status));
    }
    // One that is not known is not one that failed, but no answer either.
    let wrong = statuses.iter().filter_map(|(entry, status)| match status {
        nucle_hardware::JobStatus::Failed(why) => Some(format!("{}: {why}", entry.source)),
        nucle_hardware::JobStatus::Unknown(why) => Some(format!("{}: the state of the job is not known, and it is what it was: {why}", entry.source)),
        _ => None,
    });
    let wrong: Vec<String> = wrong.collect();

    if json {
        let values: Vec<_> = statuses
            .iter()
            .map(|(entry, status)| {
                let (state, message) = match status {
                    nucle_hardware::JobStatus::Pending => ("Pending", None),
                    nucle_hardware::JobStatus::Running => ("Running", None),
                    nucle_hardware::JobStatus::RunningAs(message) => ("Running", Some(message.as_str())),
                    nucle_hardware::JobStatus::Complete(message) => ("Complete", Some(message.as_str())),
                    nucle_hardware::JobStatus::Failed(message) => ("Failed", Some(message.as_str())),
                    nucle_hardware::JobStatus::Unknown(message) => ("Unknown", Some(message.as_str())),
                };
                serde_json::json!({
                    "source": entry.source,
                    "provider": provider_name,
                    "status": state,
                    "message": message,
                    "requests_count": entry.requests_count,
                    "effectful_requests_confirmed": entry.effectful_requests_confirmed,
                })
            })
            .collect();
        let value = if values.len() == 1 { values[0].clone() } else { values.into() };
        let value = if wrong.is_empty() { value } else { failure::with_failure(value, &wrong.join("; ")) };
        failure::print(&value);
    } else {
        for (entry, status) in &statuses {
            match status {
                nucle_hardware::JobStatus::Pending => println!("… [{}] Pending", entry.source),
                nucle_hardware::JobStatus::Running => println!("… [{}] Running", entry.source),
                nucle_hardware::JobStatus::RunningAs(message) => println!("… [{}] Not finished, as far as can be told. {}", entry.source, message),
                nucle_hardware::JobStatus::Complete(message) => println!("✓ [{}] {}", entry.source, message),
                nucle_hardware::JobStatus::Failed(message) => eprintln!("✗ [{}] {}", entry.source, message),
                nucle_hardware::JobStatus::Unknown(message) => {
                    eprintln!("? [{}] The state of the job is not known, and it is what it was: {message}. Ask again later; do not order again for that", entry.source);
                }
            }
        }
    }
    if !wrong.is_empty() {
        std::process::exit(1);
    }
}

/// The original, single-file export path — unchanged output shape (a flat
/// JSON object on success) so no existing consumer of `nucle hardware
/// export <file>` breaks.
fn export_single(source: &str, to: ExportTo) {
    let ExportTo { compile, output, force, provider, confirm, simulated_delay_ms, pool_dir, json } = to;
    let Compiled { requests, strands } = match compile(source) {
        Ok(compiled) => compiled,
        Err(e) => {
            fail!("{}", e);
        }
    };
    check_outputs(provider, [output], force);
    note_missing_strands(source, &strands);
    let effectful_count = nucle_hardware::count_effectful(&requests);
    let delay = std::time::Duration::from_millis(simulated_delay_ms);

    // An additional, pool-scoped gate on top of nucle_hardware::confirm's
    // own bare bool check: if this pool has a confirm-allowlist configured
    // (nucle confirm-users --add), the invoking OS user must be on it, or
    // this refuses before the provider ever sees the batch -- same as
    // nucle_hardware::confirm's own "refuse before submission" shape, just
    // one layer earlier. A no-op for every pool that hasn't configured one.
    if effectful_count > 0 && confirm {
        if let Err(e) = nucle_vfs::confirm_policy::check(pool_dir) {
            fail!("Refusing to submit: {}", e);
        }
    }

    // The confirmation gate itself lives in nucle_hardware::confirm, not
    // here, so every consumer of Provider gets the same safety check — not
    // just this CLI command.
    let (used_provider, result): (&str, Result<String, String>) = match provider {
        "mock" => ("mock", nucle_hardware::submit_with_confirmation(&nucle_hardware::MockProvider, &requests, confirm)),
        "mock-delayed" => (
            "mock-delayed",
            nucle_hardware::submit_with_confirmation(&nucle_hardware::DelayedMockProvider::new(delay), &requests, confirm),
        ),
        "file-export" => {
            let p = nucle_hardware::FileExportProvider::new(output.into());
            ("file-export", nucle_hardware::submit_with_confirmation(&p, &requests, confirm))
        }
        _ => unreachable!("provider is validated before export"),
    };

    match result {
        Ok(msg) => {
            if json {
                let json_val = serde_json::json!({
                    "status": "Success",
                    "provider": used_provider,
                    // The others write none.
                    "exported_file": (used_provider == "file-export").then_some(output),
                    "requests_count": requests.len(),
                    "effectful_requests_confirmed": effectful_count > 0,
                    "oligos": strands.oligos,
                    "primers": strands.primers_json(),
                });
                failure::print(&json_val);
            } else {
                strands.print();
                println!("✓ {}", msg);
            }
        }
        Err(e) => {
            fail!("Export failed: {}", e);
        }
    }
}

/// One compiled source's hardware requests plus the resolved output path
/// (already index-suffixed) it'll be exported to.
struct PendingSource {
    source: String,
    output_path: String,
    requests: Vec<nucle_lang::hardware::HardwareRequest>,
    strands: export_strands::Strands,
}

/// The new concurrent path for 2+ sources in one invocation: compiles every
/// source, refuses the whole command upfront if any needs `--confirm` (so no
/// job ever starts if the command is going to be rejected), then submits all
/// batches back-to-back — each `submit()` call returns immediately, so N
/// submissions never block on each other, even against `mock-delayed`'s real
/// background-thread latency — and finally waits on all of them and reports
/// per-source success/failure.
fn export_multiple(sources: &[String], to: ExportTo) {
    let ExportTo { compile, output, force, provider, confirm, simulated_delay_ms, pool_dir, json } = to;
    let mut submissions = Vec::new();
    for (i, src) in sources.iter().enumerate() {
        let Compiled { requests, strands } = match compile(src) {
            Ok(compiled) => compiled,
            Err(e) => {
                fail!("Failed to compile '{}': {}", src, e);
            }
        };
        note_missing_strands(src, &strands);
        submissions.push(PendingSource {
            source: src.clone(),
            output_path: indexed_output_path(output, i + 1),
            requests,
            strands,
        });
    }

    check_outputs(provider, submissions.iter().map(|sub| sub.output_path.as_str()), force);

    let mut any_effectful = false;
    for sub in &submissions {
        let effectful = nucle_hardware::count_effectful(&sub.requests);
        if effectful > 0 {
            any_effectful = true;
            if !confirm {
                fail!(
                    "Refusing to submit: '{}' contains {} cost-bearing/destructive request(s) without confirmation.",
                    sub.source, effectful
                );
            }
        }
    }

    // Same pool-scoped OS-user allowlist as export_single, checked once
    // for the whole batch of sources rather than per-source (it's the
    // same invoking user and the same pool_dir for all of them).
    if any_effectful && confirm {
        if let Err(e) = nucle_vfs::confirm_policy::check(pool_dir) {
            fail!("Refusing to submit: {}", e);
        }
    }

    let delay = std::time::Duration::from_millis(simulated_delay_ms);
    let mut pending: Vec<(&PendingSource, &str, Box<dyn JobHandle>)> = Vec::new();

    for sub in &submissions {
        let (used_provider, handle_result): (&str, Result<Box<dyn JobHandle>, String>) = match provider {
            "mock" => (
                "mock",
                nucle_hardware::submit_with_confirmation_async(&nucle_hardware::MockProvider, &sub.requests, confirm),
            ),
            "mock-delayed" => (
                "mock-delayed",
                nucle_hardware::submit_with_confirmation_async(
                    &nucle_hardware::DelayedMockProvider::new(delay),
                    &sub.requests,
                    confirm,
                ),
            ),
            "file-export" => {
                let p = nucle_hardware::FileExportProvider::new((&sub.output_path).into());
                ("file-export", nucle_hardware::submit_with_confirmation_async(&p, &sub.requests, confirm))
            }
            _ => unreachable!("provider is validated before export"),
        };

        match handle_result {
            Ok(handle) => pending.push((sub, used_provider, handle)),
            Err(e) => {
                fail!("Export failed for '{}': {}", sub.source, e);
            }
        }
    }

    let mut any_failed = false;
    let mut results: Vec<(&PendingSource, &str, Result<String, String>)> = Vec::new();
    for (sub, used_provider, handle) in pending {
        let outcome = handle.wait();
        if outcome.is_err() {
            any_failed = true;
        }
        results.push((sub, used_provider, outcome));
    }

    if json {
        let arr: Vec<_> = results
            .iter()
            .map(|(sub, used_provider, res)| match res {
                Ok(msg) => serde_json::json!({
                    "source": sub.source,
                    "status": "Success",
                    "provider": used_provider,
                    "message": msg,
                    "exported_file": (*used_provider == "file-export").then_some(&sub.output_path),
                    "requests_count": sub.requests.len(),
                    "effectful_requests_confirmed": nucle_hardware::count_effectful(&sub.requests) > 0,
                    "oligos": sub.strands.oligos,
                    "primers": sub.strands.primers_json(),
                }),
                Err(e) => serde_json::json!({
                    "source": sub.source,
                    "status": "Failed",
                    "provider": used_provider,
                    "error": e,
                }),
            })
            .collect();
        let failed: Vec<String> = results.iter().filter_map(|(sub, _, res)| Some(format!("{}: {}", sub.source, res.as_ref().err()?))).collect();
        let value = if failed.is_empty() { arr.into() } else { failure::with_failure(arr.into(), &failed.join("; ")) };
        failure::print(&value);
    } else {
        for (sub, _used_provider, res) in &results {
            match res {
                Ok(msg) => println!("✓ [{}] {}", sub.source, msg),
                Err(e) => eprintln!("✗ [{}] Export failed: {}", sub.source, e),
            }
        }
    }

    if any_failed {
        std::process::exit(1);
    }
}

/// One named pass/warn/fail check in the doctor report. `detail` carries
/// context (missing files, parse errors, etc.) — empty when the check passed
/// clean. `skipped` marks a check that couldn't run at all (e.g. a directory
/// doesn't exist from this cwd) so it degrades gracefully instead of
/// pretending to have verified something it didn't.
struct DoctorCheck {
    name: &'static str,
    ok: bool,
    skipped: bool,
    detail: Vec<String>,
}

/// Every crate whose `Cargo.toml` should inherit `version.workspace = true`
/// rather than a hardcoded override — this is the actual mechanism keeping
/// workspace crate versions consistent, so checking it is a real signal, not
/// a tautological runtime comparison of already-guaranteed-equal values.
const WORKSPACE_CRATE_MANIFESTS: &[&str] = &[
    "nucle_codec/Cargo.toml",
    "nucle_synth/Cargo.toml",
    "nucle_ecc/Cargo.toml",
    "nucle_index/Cargo.toml",
    "nucle_vfs/Cargo.toml",
    "nucle_agent/Cargo.toml",
    "nucle_lang/Cargo.toml",
    "nucle_hardware/Cargo.toml",
    "nucle_cli/Cargo.toml",
    "nucle_blockdev/Cargo.toml",
    "nucle_playground/Cargo.toml",
    "nucle_demo_core/Cargo.toml",
    "nucle_wasm/Cargo.toml",
    "nucle_lsp/Cargo.toml",
];

fn check_pinned_environment() -> DoctorCheck {
    if !std::path::Path::new("Cargo.toml").exists() {
        return DoctorCheck {
            name: "Pinned source environment",
            ok: true,
            skipped: true,
            detail: vec![],
        };
    }

    let mut detail = Vec::new();
    match fs::read_to_string("rust-toolchain.toml") {
        Ok(toolchain) if toolchain.contains("channel = \"1.96.1\"") => {}
        Ok(_) => detail.push("rust-toolchain.toml does not pin Rust 1.96.1".to_string()),
        Err(error) => detail.push(format!("rust-toolchain.toml: {}", error)),
    }
    if !std::path::Path::new("Cargo.lock").is_file() {
        detail.push("Cargo.lock is missing".to_string());
    }

    DoctorCheck {
        name: "Pinned source environment",
        ok: detail.is_empty(),
        skipped: false,
        detail,
    }
}

fn check_workspace_versions() -> DoctorCheck {
    let mut detail = Vec::new();
    let mut found_any = false;
    for path in WORKSPACE_CRATE_MANIFESTS {
        match nucle_vfs::input::read_to_string(path) {
            Ok(content) => {
                found_any = true;
                if !content.contains("version.workspace = true") {
                    detail.push(format!("{} does not inherit version.workspace = true", path));
                }
            }
            Err(_) => detail.push(format!("{} not found (skipped)", path)),
        }
    }
    DoctorCheck {
        name: "Workspace crate versions",
        ok: detail.is_empty(),
        skipped: !found_any,
        detail,
    }
}

fn check_package_manifest() -> DoctorCheck {
    let manifest = nucle_lang::package::presets_manifest();
    let errors = nucle_lang::package::validate_manifest(&manifest);
    DoctorCheck {
        name: "Presets package manifest",
        ok: errors.is_empty(),
        skipped: false,
        detail: errors,
    }
}

fn check_fixtures() -> DoctorCheck {
    let fixtures = [
        "docs/examples/fixtures/small_text.txt",
        "docs/examples/fixtures/archive.bin",
        "docs/examples/fixtures/sample.fasta",
        "docs/examples/fixtures/image.png",
        "docs/examples/fixtures/project_tree",
    ];
    let missing: Vec<String> = fixtures.iter()
        .filter(|f| !std::path::Path::new(f).exists())
        .map(|f| f.to_string())
        .collect();
    DoctorCheck {
        name: "Standard fixtures present",
        ok: missing.is_empty(),
        skipped: false,
        detail: missing,
    }
}

/// Actually lexes and parses every `.nsl` file directly under docs/examples/
/// (not a mere existence check) — a syntax error here means an example that
/// ships with the repo is broken. Programs under docs/examples/failures/ are
/// intentionally excluded from this: they're supposed to fail *type checking*,
/// but must still be syntactically valid, so a separate check below covers them.
fn check_examples_parse() -> DoctorCheck {
    let dir = std::path::Path::new("docs/examples");
    let Ok(entries) = fs::read_dir(dir) else {
        return DoctorCheck { name: "Example programs parse", ok: true, skipped: true, detail: vec![] };
    };
    let mut detail = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("nsl") {
            continue;
        }
        let Ok(source) = fs::read_to_string(&path) else { continue };
        let result = nucle_lang::Lexer::new(&source).tokenize()
            .map_err(|e| e.to_string())
            .and_then(|tokens| nucle_lang::Parser::new(tokens).parse_program().map_err(|e| e.to_string()));
        if let Err(e) = result {
            detail.push(format!("{}: {}", path.display(), e));
        }
    }
    DoctorCheck { name: "Example programs parse", ok: detail.is_empty(), skipped: false, detail }
}

/// docs/examples/failures/ programs are supposed to fail *type checking* by
/// design, but must still be syntactically valid NucleScript — this checks
/// exactly that, separately from check_examples_parse()'s exclusion of them.
fn check_failure_examples_parse() -> DoctorCheck {
    let dir = std::path::Path::new("docs/examples/failures");
    let Ok(entries) = fs::read_dir(dir) else {
        return DoctorCheck { name: "Failure-mode examples parse", ok: true, skipped: true, detail: vec![] };
    };
    let mut detail = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("nsl") {
            continue;
        }
        let Ok(source) = fs::read_to_string(&path) else { continue };
        let result = nucle_lang::Lexer::new(&source).tokenize()
            .map_err(|e| e.to_string())
            .and_then(|tokens| nucle_lang::Parser::new(tokens).parse_program().map_err(|e| e.to_string()));
        if let Err(e) = result {
            detail.push(format!("{}: {}", path.display(), e));
        }
    }
    DoctorCheck { name: "Failure-mode examples parse", ok: detail.is_empty(), skipped: false, detail }
}

/// Runs a real dna_write → dna_read roundtrip against a scratch, in-memory
/// NucleOS instance -- deliberately not the real pool directory (NucleOS::
/// new, not open), so a doctor run never touches or pollutes real stored
/// data with its throwaway probe file.
fn check_vfs_roundtrip() -> DoctorCheck {
    let mut os = NucleOS::new(4);
    let probe = b"nucle doctor VFS roundtrip probe";
    let detail = match os.dna_write("__doctor_probe__.tmp", probe, 1) {
        Ok(_) => match os.dna_read("__doctor_probe__.tmp") {
            Ok(recovered) if recovered == probe => vec![],
            Ok(_) => vec!["roundtrip data mismatch".to_string()],
            Err(e) => vec![format!("read failed: {}", e)],
        },
        Err(e) => vec![format!("write failed: {}", e)],
    };
    DoctorCheck { name: "VFS write/read roundtrip", ok: detail.is_empty(), skipped: false, detail }
}

fn cmd_doctor(json: bool) {
    let profiles = HardwareProfile::all().iter().map(|p| p.name().to_string()).collect::<Vec<_>>();

    let checks = vec![
        check_pinned_environment(),
        check_workspace_versions(),
        check_package_manifest(),
        check_fixtures(),
        check_examples_parse(),
        check_failure_examples_parse(),
        check_vfs_roundtrip(),
    ];

    let overall_status = if checks.iter().all(|c| c.ok || c.skipped) {
        "Healthy"
    } else {
        "Degraded"
    };

    if json {
        let checks_json: Vec<_> = checks.iter().map(|c| serde_json::json!({
            "name": c.name,
            "ok": c.ok,
            "skipped": c.skipped,
            "detail": c.detail,
        })).collect();
        let json_val = serde_json::json!({
            "synthesis_profiles": profiles,
            "checks": checks_json,
            "status": overall_status
        });
        failure::print(&json_val);
    } else {
        println!("# NucleOS Diagnostics Report");
        println!("\n## Environment Capabilities");
        println!("- **Synthesis Profiles Available**: {:?}", profiles);

        println!("\n## Checks");
        for c in &checks {
            let mark = if c.skipped { "⚠ SKIPPED" } else if c.ok { "✓ PASS" } else { "✗ FAILED" };
            println!("- **{}**: {}", c.name, mark);
            for line in &c.detail {
                println!("    - {}", line);
            }
        }

        println!("\n## Overall Status");
        println!("- **System Health**: **{}**", overall_status);
    }
}

fn cmd_help(json: bool) {
    if json {
        let commands: Vec<_> = <Cli as clap::CommandFactory>::command()
            .get_subcommands()
            .map(|command| serde_json::json!({"name": command.get_name(), "about": command.get_about().map(ToString::to_string)}))
            .collect();
        let tools: Vec<_> = tools::ToolName::ALL
            .iter()
            .map(|tool| {
                let params: Vec<_> = tool.params().iter().map(|p| serde_json::json!({"name": p.name, "description": p.description, "required": p.required})).collect();
                serde_json::json!({"name": tool.as_str(), "description": tool.description(), "params": params})
            })
            .collect();
        failure::print(&serde_json::json!({"commands": commands, "agent_tools": tools}));
        return;
    }
    println!("NucleOS — DNA Storage Engine v0.1.0\n");
    println!("Commands:");
    println!("  nucle encode <file> [-o output]           Encode a file to DNA strands");
    println!("  nucle decode <file> [-o output] -s <size> Decode DNA strands to binary");
    println!("  nucle store <file> [-r parity] [--channel p] Store a file in DNA pool");
    println!("  nucle retrieve <name>                     Retrieve a file from DNA pool");
    println!("  nucle migrate <name> [-r parity] [--channel p] Migrate a file to new storage params");
    println!("  nucle search <query> [-k top_k]           Search for files");
    println!("  nucle pool                                Show pool status");
    println!("  nucle list [prefix]                       List stored files, optionally by name prefix");
    println!("  nucle capacity [max] [--unlimited]        Show or set the pool's capacity limit");
    println!("  nucle audit [--tail N]                     Show the pool's audit log");
    println!("  nucle confirm-users [--add|--remove USER]  Show or edit who may pass --confirm for hardware export");
    println!("  nucle encrypt-pool                        Enable encryption at rest (needs --pool-key)");
    println!("  nucle decrypt-pool                        Disable encryption at rest (needs --pool-key)");
    println!("  nucle scan [prefix]                       Proactively scan for silent corruption");
    println!("  nucle serve [--port N] [--bind ADDR]      Serve Prometheus metrics at /metrics");
    println!("  nucle tenants                              List tenants with existing data");
    println!("  (global) --tenant <name>                  Scope any command to an isolated tenant pool");
    println!("  nucle simulate <file> -p <profile>        Simulate synthesis noise (--years/--celsius ages it)");
    println!("  nucle shelf-life [--medium m] [--celsius]  How long an archive stays readable in storage");
    println!("  nucle reads <centers> <clusters> [--blind] Score decoding on real sequencing reads");
    println!("  nucle cost <file> [-c codec] [-r parity]   Cost, density and mass of storing a file");
    println!("  nucle parity <file> [-c codec] [-p prof]  Parity a file needs to survive a channel");
    println!("  nucle bootstrap export|inspect <fasta>     Self-describing header strands for a pool");
    println!("  nucle bench [file]                        Benchmark all codecs");
    println!("  nucle benchmark [file] [-p profile]       Full-pipeline benchmark");
    println!("  nucle stress [-s size]                    Stress test all codecs");
    println!("  nucle pipeline [-f N] [-s size] [-p prof]  Full-pipeline stress test");
    println!("  nucle run <source.nsl>                    Run NucleScript source file");
    println!("  nucle plan <source.nsl>                   Show no-hardware NucleScript plan");
    println!("  nucle packages                            List released NucleScript packages");
    println!("  nucle package install <manifest_path>     Install a package from manifest");
    println!("  nucle package verify <manifest_path>      Verify package manifest integrity");
    println!("  nucle hardware export <src.nsl> [-o out]  Export batch requests to a JSON file");
    println!("  nucle doctor                              Check environment and presets integrity");
    println!("  nucle agent <command>                     Natural language agent");
    println!("\n{}", tools::tools_help());
}

fn cmd_stress(size: usize, json: bool) {
    // -----------------------------------------------------------------------
    // Data distributions
    // -----------------------------------------------------------------------
    let pangram = "The quick brown fox jumps over the lazy dog. ";
    let text_data: Vec<u8> = pangram.bytes().cycle().take(size).collect();

    let mut rng = StdRng::seed_from_u64(42);
    let random_data: Vec<u8> = (0..size).map(|_| rng.random()).collect();

    let distributions: Vec<(&str, Vec<u8>)> = vec![
        ("all-zero",     vec![0u8; size]),
        ("all-0xFF",     vec![0xFFu8; size]),
        ("sequential",   (0..size).map(|i| i as u8).collect()),
        ("random",       random_data),
        ("text",         text_data),
        ("low-entropy",  vec![0xAAu8; size]),
    ];

    // -----------------------------------------------------------------------
    // Codecs
    // -----------------------------------------------------------------------
    let codecs: Vec<(&str, Box<dyn DnaCodec>)> = vec![
        ("ternary", Box::new(TernaryCodec::new(TernaryConfig::no_overlap()))),
        ("yin-yang", Box::new(nucle_codec::yinyang::YinYangCodec::new(
            nucle_codec::yinyang::YinYangConfig::default(),
        ))),
        ("yin-yang-screened", Box::new(nucle_codec::screened::ScreenedYinYang::default())),
        ("fountain-raw", Box::new(FountainCodec::new(FountainConfig::unscreened()))),
        (
            "fountain-screened",
            Box::new(FountainCodec::new(FountainConfig {
                max_screening_attempts: 100,
                ..FountainConfig::default()
            })),
        ),
    ];

    let num_codecs = codecs.len();
    let num_dists = distributions.len();

    if !json {
        println!(
            "NucleOS Codec Stress Test — {} bytes × {} distributions × {} codecs\n",
            size, num_dists, num_codecs
        );

        // -----------------------------------------------------------------------
        // Table header
        // -----------------------------------------------------------------------
        println!("╔═══════════════════╤══════════════╤═════╤═════╤════════╤═══════╤══════╤══════╗");
        println!("║ Codec             │ Distribution │ Enc │ R/T │ bits/nt│  GC%  │ Hpol │ Viol ║");
        println!("╟───────────────────┼──────────────┼─────┼─────┼────────┼───────┼──────┼──────╢");
    }

    let validator = ConstraintValidator::new(ConstraintConfig::default());

    let mut total_encode_failures = 0usize;
    let mut total_roundtrip_failures = 0usize;
    let mut total_violation_strands = 0usize;
    let mut violation_pairs = 0usize;
    let mut json_results = Vec::new();

    // -----------------------------------------------------------------------
    // Run every (codec, distribution) combination
    // -----------------------------------------------------------------------
    for (codec_name, codec) in &codecs {
        for (dist_name, data) in &distributions {
            let start = Instant::now();
            let encode_result = codec.encode(data);
            let _encode_us = start.elapsed().as_micros();

            match encode_result {
                Err(_) => {
                    total_encode_failures += 1;
                    if json {
                        json_results.push(serde_json::json!({
                            "codec": codec_name,
                            "distribution": dist_name,
                            "encode_ok": false,
                            "roundtrip_ok": false,
                            "bits_per_nt": null,
                            "gc_percent": null,
                            "max_homopolymer": null,
                            "violations": null
                        }));
                    } else {
                        println!(
                            "║ {:<17} │ {:<12} │  ✗  │  —  │      — │     — │    — │    — ║",
                            codec_name, dist_name
                        );
                    }
                }
                Ok(ref collection) => {
                    // Roundtrip
                    let roundtrip_ok = codec
                        .decode(collection)
                        .map(|decoded| decoded == *data)
                        .unwrap_or(false);
                    if !roundtrip_ok {
                        total_roundtrip_failures += 1;
                    }

                    // Metrics
                    let bpn = collection.bits_per_nucleotide();
                    let gc = collection.avg_gc_content() * 100.0;
                    let hpol = collection.max_homopolymer();

                    // Constraint violations
                    let mut strand_violations = 0usize;
                    for strand in &collection.strands {
                        let result = validator.validate(strand);
                        if !result.is_valid() {
                            strand_violations += 1;
                        }
                    }
                    if strand_violations > 0 {
                        total_violation_strands += strand_violations;
                        violation_pairs += 1;
                    }

                    if json {
                        json_results.push(serde_json::json!({
                            "codec": codec_name,
                            "distribution": dist_name,
                            "encode_ok": true,
                            "roundtrip_ok": roundtrip_ok,
                            "bits_per_nt": bpn,
                            "gc_percent": gc,
                            "max_homopolymer": hpol,
                            "violations": strand_violations
                        }));
                    } else {
                        println!(
                            "║ {:<17} │ {:<12} │  {}  │  {}  │ {:>6.3} │ {:>4.1}% │ {:>4} │ {:>4} ║",
                            codec_name,
                            dist_name,
                            if true { "✓" } else { "✗" },
                            if roundtrip_ok { "✓" } else { "✗" },
                            bpn,
                            gc,
                            hpol,
                            strand_violations,
                        );
                    }
                }
            }
        }
    }

    if json {
        let final_val = serde_json::json!({
            "results": json_results,
            "summary": {
                "codecs_tested": num_codecs,
                "distributions": num_dists,
                "total_encode_failures": total_encode_failures,
                "total_roundtrip_failures": total_roundtrip_failures,
                "total_constraint_violations": total_violation_strands,
                "violation_pairs": violation_pairs
            }
        });
        failure::print(&final_val);
    } else {
        // -----------------------------------------------------------------------
        // Footer
        // -----------------------------------------------------------------------
        println!("╚═══════════════════╧══════════════╧═════╧═════╧════════╧═══════╧══════╧══════╝");
        println!();
        println!("Summary:");
        println!("  Codecs tested: {}", num_codecs);
        println!("  Distributions: {}", num_dists);
        println!("  Total encode failures: {}", total_encode_failures);
        println!("  Total roundtrip failures: {}", total_roundtrip_failures);
        println!(
            "  Total constraint violations: {} strands across {} codec/distribution pairs",
            total_violation_strands, violation_pairs
        );
    }
}

fn cmd_pipeline(files: usize, size: usize, profile: &str, coverage: usize, copies: f64, given: Option<usize>, json: bool) {
    let copies = at_least_some(copies);
    let hw_profile = parse_hw_profile(profile);
    // One plan for all: they are of one size, and random.
    let redundancy = given.unwrap_or_else(|| {
        let mut rng = StdRng::seed_from_u64(41);
        let like_them: Vec<u8> = (0..size).map(|_| rng.random()).collect();
        let channel = SimulationConfig::realistic(hw_profile, coverage as u32, 41).with_copies(copies);
        match NucleOS::new(10).with_noise(channel).plan_parity(&like_them, CodecKind::Ternary, PLANNED_LOSS) {
            Ok(plan) => plan.parity,
            Err(e) => {
                fail!("Parity plan failed: {e}");
            }
        }
    });

    if !json {
        println!("╔══════════════════════════════════════════════════════════════╗");
        println!("║           NucleOS Full-Pipeline Stress Test                 ║");
        println!("╠══════════════════════════════════════════════════════════════╣");
        println!("║ Files:      {:>6}   Size: {:>6} B   Profile: {:>12} ║", files, size, profile);
        println!("║ Coverage:   {:>5}×   ECC parity: {:>3} strands, {:<7}     ║", coverage, redundancy, if given.is_some() { "given" } else { "planned" });
        println!("║ Copies:     {:>6} per strand                              ║", copies);
        println!("╚══════════════════════════════════════════════════════════════╝");
        println!();
    }

    let mut rng = StdRng::seed_from_u64(42);

    let mut recovered = 0usize;
    let mut failed = 0usize;
    let mut total_strands = 0usize;
    let mut total_nucleotides = 0usize;
    let mut total_bytes_stored = 0usize;
    let mut failure_details: Vec<(usize, String)> = Vec::new();
    let total_start = Instant::now();

    // Progress goes to stderr: a bar, or a line now and then for a file.
    let bar_width = 40;
    const SECONDS_BETWEEN_LINES: u64 = 15;
    let at_terminal = std::io::IsTerminal::is_terminal(&std::io::stderr());
    let mut told = 0;

    for i in 0..files {
        // Generate unique random data per file
        let data: Vec<u8> = (0..size).map(|_| rng.random()).collect();
        let filename = format!("stress_{:04}.bin", i);

        // Build a fresh NucleOS with noise enabled
        let noise_cfg = SimulationConfig::realistic(hw_profile, coverage as u32, 42 + i as u64).with_copies(copies);
        let mut os = NucleOS::new(10).with_noise(noise_cfg);

        // Write through full pipeline
        let write_ok = os.dna_write(&filename, &data, redundancy);

        match write_ok {
            Ok(_result) => {
                // Gather strand stats before read attempt
                let stats = os.dna_stat();
                total_strands += stats.total_strands;
                total_nucleotides += stats.total_nucleotides;
                total_bytes_stored += size;

                // Read back through full pipeline
                match os.dna_read(&filename) {
                    Ok(read_data) if read_data == data => {
                        recovered += 1;
                    }
                    Ok(_) => {
                        failed += 1;
                        failure_details.push((i, "data mismatch".into()));
                    }
                    Err(e) => {
                        failed += 1;
                        failure_details.push((i, e.to_string()));
                    }
                }
            }
            Err(e) => {
                failed += 1;
                failure_details.push((i, format!("write: {}", e)));
            }
        }

        // A file whose reads need more than their numbers to be sorted, or that
        // does not come back, takes many times as long as another.
        let done = i + 1;
        let spent = total_start.elapsed().as_secs();
        let so_far = format!("{done}/{files}, {recovered} back, {failed} lost, {spent} s, about {} s left", spent * (files - done) as u64 / done as u64);
        if at_terminal {
            let filled = done * bar_width / files;
            let bar: String = "█".repeat(filled) + &"░".repeat(bar_width - filled);
            eprint!("\r  [{bar}] {so_far}   ");
        } else if done == files || spent >= told + SECONDS_BETWEEN_LINES {
            told = spent;
            eprintln!("  {so_far}");
        }
    }
    if at_terminal {
        eprintln!(); // newline after progress bar
    }

    let elapsed = total_start.elapsed();
    let recovery_rate = if files > 0 { recovered as f64 / files as f64 * 100.0 } else { 0.0 };
    let throughput_bps = if elapsed.as_secs_f64() > 0.0 {
        total_bytes_stored as f64 / elapsed.as_secs_f64()
    } else {
        0.0
    };

    if json {
        let json_val = serde_json::json!({
            "files_tested": files,
            "recovered": recovered,
            "recovery_rate": recovery_rate,
            "failed": failed,
            "total_strands": total_strands,
            "total_nucleotides": total_nucleotides,
            "bytes_stored": total_bytes_stored,
            "elapsed_seconds": elapsed.as_secs_f64(),
            "throughput_bytes_per_sec": throughput_bps,
            "failures": failure_details.iter().map(|(idx, reason)| {
                serde_json::json!({
                    "file_index": idx,
                    "reason": reason
                })
            }).collect::<Vec<_>>()
        });
        let json_val = if failed > 0 { failure::with_failure(json_val, &format!("{failed} of {files} files were not recovered")) } else { json_val };
        failure::print(&json_val);
    } else {
        // Results
        println!();
        println!("╔══════════════════════════════════════════════════════════════╗");
        println!("║                    Results                                  ║");
        println!("╠══════════════════════════════════════════════════════════════╣");
        println!("║ Files tested:     {:>6}                                    ║", files);
        println!("║ Recovered:        {:>6}  ({:>5.1}%)                          ║", recovered, recovery_rate);
        println!("║ Failed:           {:>6}                                    ║", failed);
        println!("║ Total strands:    {:>6}                                    ║", total_strands);
        println!("║ Total nucleotides:{:>6}                                    ║", total_nucleotides);
        println!("║ Bytes stored:     {:>6}                                    ║", total_bytes_stored);
        println!("║ Elapsed:          {:>5.2}s                                   ║", elapsed.as_secs_f64());
        println!("║ Throughput:       {:>5.0} B/s                                ║", throughput_bps);
        println!("╚══════════════════════════════════════════════════════════════╝");

        if !failure_details.is_empty() {
            println!();
            println!("Failure details (first 10):");
            for (idx, reason) in failure_details.iter().take(10) {
                println!("  File {:>4}: {}", idx, reason);
            }
            if failure_details.len() > 10 {
                println!("  ... and {} more", failure_details.len() - 10);
            }
        }
    }

    // Exit with error code if any failures
    if failed > 0 {
        std::process::exit(1);
    }
}
