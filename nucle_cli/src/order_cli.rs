//! `nucle hardware order`: the strands of the files a program has stored
//! when it ends, written as an oligo-pool order sheet for Twist or IDT and
//! checked against the vendor's limits. Nothing is ordered; the sheet is
//! for a person to upload (see `nucle_hardware::order_sheet`).

use crate::bootstrap_cli::argument;
use crate::output_file::OutputFile;
use crate::tube::{Tube, PAIRS_KNOWN};
use nucle_codec::base::DnaStrand;
use nucle_hardware::order_sheet::{check, melting_celsius, oligo_name, render, Difficult, Flanks, Oligo, OrderCheck, Vendor, HAIRPIN_ARM, PRIMER_3P_SCREEN};
use nucle_index::primer::PrimerPair;
use nucle_lang::{Declaration, Effect};
use nucle_vfs::catalog::Catalog;
use nucle_vfs::file::DnaFile;
use nucle_vfs::header;
use nucle_vfs::restore::restore_from_reads;
use nucle_vfs::syscall::{CodecKind, NucleOS};
use nucle_vfs::update::PoolAt;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

pub struct OrderArgs {
    pub source: String,
    pub vendor: String,
    pub out: String,
    /// Whether to replace a sheet that is there.
    pub force: bool,
    pub pool: PoolArgs,
}

/// How the strands of an order go into its tube.
#[derive(clap::Args, Debug, Clone, Default)]
pub struct PoolArgs {
    /// Primer pair to add to both ends of every oligo, as FORWARD,REVERSE
    /// (5' to 3'), so the whole pool amplifies with one PCR
    #[arg(long)]
    pub flank: Option<String>,
    /// What the tube these strands go into already holds: an earlier
    /// order sheet or a pool directory. Repeat it for each. The order
    /// takes the primer pairs after the ones they use
    #[arg(long, value_name = "SHEET|POOL")]
    pub in_tube: Vec<String>,
    /// Number of the first primer pair to use, when the tube holds files
    /// no sheet or pool directory can name
    #[arg(long, value_name = "NUMBER")]
    pub first_primer: Option<usize>,
    /// Order although some oligos are past what the vendor says it can
    /// make well (GC content, runs of one base). Those oligos are named
    /// `..._over-limits`
    #[arg(long)]
    pub allow_difficult: bool,
}

pub fn cmd_order(args: OrderArgs, kept: Option<&PoolAt>, passphrase: Option<&str>, json: bool) {
    match order(&args, kept, passphrase) {
        Ok(order) => order.print(&args.out, json),
        Err(message) => {
            fail!("{message}");
        }
    }
}

/// A sheet that was written, and what there is to say about it.
struct Order {
    vendor: Vendor,
    made: Made,
    report: OrderCheck,
    notes: Vec<String>,
}

/// The oligos of one order, as they will be made.
pub struct Made {
    /// The archive header's, then each file's.
    pub oligos: Vec<Oligo>,
    pub files: Vec<OrderedFile>,
    /// The oligos' strands without outer primers, each with the number of
    /// its primer pair.
    pub strands: Vec<(Option<usize>, DnaStrand)>,
    flanks: Option<Flanks>,
}

/// A file of an order, with the primer pair its strands carry.
pub struct OrderedFile {
    pub name: String,
    pub bytes: usize,
    /// The codec of its strands, as the header names it.
    pub codec: String,
    /// The pair's number in the primer library.
    pub pair: usize,
    pub primers: PrimerPair,
    /// Its oligos among the order's.
    pub oligos: Range<usize>,
}

fn order(args: &OrderArgs, kept: Option<&PoolAt>, passphrase: Option<&str>) -> Result<Order, String> {
    let vendor = Vendor::parse(&args.vendor).ok_or_else(|| format!("unknown vendor '{}'; expected twist or idt", args.vendor))?;
    let format = vendor.format_for(&args.out)?;
    if args.pool.in_tube.iter().any(|path| same_file(path, &args.out)) {
        return Err(format!("'{}' says what the tube already holds; write the new sheet beside it, not over it", args.out));
    }
    let sheet = OutputFile::new(&args.out, args.force);
    sheet.check()?;
    let tube = Tube::read(&args.pool.in_tube, passphrase)?;
    let Stored { files, mut notes, besides } = files_left_stored(&args.source, crate::kept_pool(kept)?)?;
    notes.extend(besides);
    let mut named = HashSet::new();
    for file in &files {
        let pool = file.name.split('/').next().unwrap_or_default();
        if let Some(other) = Vendor::parse(&file.profile).filter(|&other| other != vendor && named.insert(pool)) {
            notes.push(format!("the program declares pool '{pool}' for {}, and its files are on this sheet for {}", other.name(), vendor.name()));
        }
    }
    let written = |e: String| format!("{e}\nNo sheet was written.");
    let mut made = make(&files, Some(vendor), &args.pool, &tube, &mut notes).map_err(written)?;
    let report = review(&mut made, vendor, args.pool.allow_difficult, &mut notes).map_err(written)?;
    sheet.write(render(format, &made.oligos).as_ref()).map_err(|e| format!("The sheet was not written: {e}"))?;
    Ok(Order { vendor, made, report, notes })
}

/// The oligos of an order for `files`, into a tube that holds `tube`, or why
/// they would not do there. What is worth knowing and stops nothing goes to
/// `notes`. `vendor` is who is to make them, if that is known;
/// [`review`] says whether it would.
pub fn make(files: &[StoredFile], vendor: Option<Vendor>, args: &PoolArgs, tube: &Tube, notes: &mut Vec<String>) -> Result<Made, String> {
    let flanks = args.flank.as_deref().map(Flanks::parse).transpose()?;
    let first = first_primer(args.first_primer, files.len(), tube, notes)?;
    // The header can be written in several ways; one the vendor can make.
    let fine = |strand: &DnaStrand| {
        let oligo = Oligo { name: String::new(), sequence: strand.to_string() };
        let made = flanks.as_ref().map_or(oligo.sequence.clone(), |f| f.wrap(&oligo).sequence);
        vendor.is_none_or(|vendor| vendor.difficulties(&made).is_empty())
    };
    let mut made = strands_of(files, first, tube, &fine, notes)?;
    notes.extend(stray_primer_sites(&made, tube));
    notes.extend(not_rebuilt(&made, tube)?);
    if let Some(flanks) = &flanks {
        let mut problems = flanks.problems();
        if problems.is_empty() {
            let (flanked, screen) = flanks.apply(&made.oligos);
            problems = screen;
            made.oligos = flanked;
        }
        if !problems.is_empty() {
            return Err(format!("these primers would not suit this order:\n  {}", problems.join("\n  ")));
        }
    }
    made.flanks = flanks;
    Ok(made)
}

/// Whether `vendor` would take the oligos and make them well, or why not. With
/// `allow_difficult` those it says it has trouble with are renamed to say so.
pub fn review(made: &mut Made, vendor: Vendor, allow_difficult: bool, notes: &mut Vec<String>) -> Result<OrderCheck, String> {
    let report = check(vendor, &made.oligos);
    if !report.problems.is_empty() {
        return Err(format!("{} would not take this order:\n  {}", vendor.name(), report.problems.join("\n  ")));
    }
    if !report.difficult.is_empty() {
        let past = format!("{} of {} oligos are past {}'s limits", report.difficult.len(), report.oligos, vendor.name());
        if !allow_difficult {
            return Err(format!("{past}:\n{}\n{}\nTo order these all the same, pass --allow-difficult.", listed(&report.difficult), how_to_avoid(&report.difficult, made)));
        }
        notes.push(format!("{past} and are named {OVER_LIMITS}:\n{}", listed(&report.difficult)));
        let over: HashSet<&str> = report.difficult.iter().map(|d| d.oligo.as_str()).collect();
        for oligo in made.oligos.iter_mut().filter(|o| over.contains(o.name.as_str())) {
            oligo.name.push_str(OVER_LIMITS);
        }
    }
    if !report.copies.is_empty() {
        notes.push(format!(
            "{} have the same sequence as an oligo before them, as the parity of a file that fits in one strand does (hedges and yin-yang number their strands); a vendor may make them as one, and then nothing makes up for losing it",
            named(&report.copies)
        ));
    }
    if !report.folding.is_empty() {
        notes.push(format!(
            "{} of {} oligos pair with themselves over {HAIRPIN_ARM} bases or more and may copy badly. That figure is NucleOS's own; both vendors name hairpins as a problem and give none: {}",
            report.folding.len(),
            report.oligos,
            named(&report.folding)
        ));
    }
    if !report.beyond_practice.is_empty() {
        notes.push(format!(
            "{} of {} oligos have 5 or more of one base in a row or a GC content outside 40-60%, which published DNA-storage pools avoided; expect fewer reads of them: {}",
            report.beyond_practice.len(),
            report.oligos,
            named(&report.beyond_practice)
        ));
    }
    Ok(report)
}

/// The archive header's strands are named this and their number.
const HEADER_NAME: &str = "header_";

/// What to change so that none of `difficult` is needed.
fn how_to_avoid(difficult: &[Difficult], made: &Made) -> String {
    let numbered = |name: &str, before: &str| name.rsplit_once(before).is_some_and(|(_, number)| !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit()));
    let is_header = |d: &&Difficult| d.oligo.starts_with(HEADER_NAME) && numbered(&d.oligo, HEADER_NAME);
    let (header, mut others): (Vec<&Difficult>, Vec<&Difficult>) = difficult.iter().partition(is_header);
    let mut advice = Vec::new();
    // Fountain screens its droplets. The parity over them has any bases.
    for file in made.files.iter().filter(|file| file.codec == "dna-fountain") {
        let parity: HashSet<&str> = made.oligos[file.oligos.clone()].iter().map(|oligo| oligo.name.as_str()).filter(|name| numbered(name, "_p")).collect();
        let before = others.len();
        others.retain(|d| !parity.contains(d.oligo.as_str()));
        if others.len() < before {
            let pool = file.name.split('/').next().unwrap_or_default();
            advice.push(format!(
                "The parity of {} is the cause: Fountain keeps its own strands within the limits and not the parity over them. Give `pool {pool}` in the program \
                 `codec: YinYang` and order again: then all of them are, whatever the file holds. If the file is in a pool directory already, `nucle migrate {} --codec \
                 yin-yang-screened` writes it there in strands that can be ordered. `nucle migrate {} --redundancy 0` leaves the parity out, which is of no use to a Fountain file once a \
                 droplet is lost.",
                file.name,
                argument(&file.name),
                argument(&file.name)
            ));
        }
    }
    if !others.is_empty() {
        advice.push("A pool with `codec: Hedges` avoids them in a file's strands, whatever the file holds.".to_string());
    }
    if !header.is_empty() {
        advice.push("The header's strands spell out the files' names and sizes, whatever the codec: another file name changes them.".to_string());
    }
    advice.join("\n")
}

/// Ends the name of an oligo ordered past its vendor's limits, so the sheet
/// itself records that someone chose to.
const OVER_LIMITS: &str = "_over-limits";

/// Difficult oligos listed one by one in a message; the rest are counted.
const MOST_LISTED: usize = 50;

fn listed(difficult: &[Difficult]) -> String {
    let mut lines: Vec<String> = difficult.iter().take(MOST_LISTED).map(|d| format!("  {}: {}", d.oligo, d.reasons.join("; "))).collect();
    if difficult.len() > MOST_LISTED {
        lines.push(format!("  and {} more", difficult.len() - MOST_LISTED));
    }
    lines.join("\n")
}

fn named(oligos: &[String]) -> String {
    let more = if oligos.len() > MOST_LISTED { format!(" and {} more", oligos.len() - MOST_LISTED) } else { String::new() };
    format!("{}{more}", oligos[..oligos.len().min(MOST_LISTED)].join(", "))
}

fn same_file(a: &str, b: &str) -> bool {
    matches!((std::fs::canonicalize(a), std::fs::canonicalize(b)), (Ok(a), Ok(b)) if a == b)
}

/// The number of the primer pair the first of `files` files gets: the one
/// asked for, or the first after all the tube holds. An error if any of the
/// files would get a pair that is taken.
fn first_primer(asked: Option<usize>, files: usize, tube: &Tube, notes: &mut Vec<String>) -> Result<usize, String> {
    let first = asked.unwrap_or_else(|| tube.first_free());
    if first.saturating_add(files) > PAIRS_KNOWN {
        return Err(format!("{files} file(s) from primer pair {first} on would pass pair {}, the last that can be found on a sheet again", PAIRS_KNOWN - 1));
    }
    for pair in first..first + files {
        if let Some(holder) = tube.holder_of_pair(pair) {
            return Err(format!(
                "primer pair P{pair:04} is taken by {holder}, so no PCR could tell its file from the new one; the first pair free is {}",
                tube.first_free()
            ));
        }
    }
    for (pair, a, b) in tube.shared_pairs() {
        notes.push(format!("{a} and {b} both use primer pair P{pair:04}: no PCR can tell those two files apart"));
    }
    for part in tube.parts.iter().filter(|part| part.is_sheet && part.pairs.len() > part.files.len()) {
        notes.push(format!(
            "{} holds strands under {} primer pairs, and its header lists {} files: the others are older versions, or from an order whose header is missing. In that case name that order's whole sheet too",
            part.label,
            part.pairs.len(),
            part.files.len()
        ));
    }
    for part in tube.parts.iter().filter(|part| part.unknown > 0) {
        notes.push(format!("{} strands of {} are under no primer pair of this library, so nothing is known of a clash with them", part.unknown, part.label));
    }
    if first > 0 && tube.parts.is_empty() {
        notes.push(
            "the tube's own header is not known: if it has as many strands as this sheet's, neither can be read from the mixture. Name the earlier sheet or pool with --in-tube to rule that out"
                .to_string(),
        );
    }
    Ok(first)
}

impl OrderedFile {
    pub fn primers_json(&self) -> serde_json::Value {
        serde_json::json!({
            "file": self.name,
            "codec": self.codec,
            "pair": self.primers.id,
            "forward": self.primers.forward.to_string(),
            "reverse": self.primers.reverse.to_string(),
        })
    }
}

impl std::fmt::Display for OrderedFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({} bytes, {}), primers {}: {} and {}", self.name, self.bytes, self.codec, self.primers.id, self.primers.forward, self.primers.reverse)
    }
}

impl Order {
    fn print(&self, out: &str, json: bool) {
        for note in &self.notes {
            eprintln!("Note: {note}");
        }
        let Order { vendor, made: Made { flanks, files, .. }, notes, report } = self;
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "vendor": vendor.name(),
                    "out": out,
                    "files": files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
                    "primers": files.iter().map(OrderedFile::primers_json).collect::<Vec<_>>(),
                    "over_limits": report.difficult.iter().map(|d| serde_json::json!({ "oligo": format!("{}{OVER_LIMITS}", d.oligo), "reasons": d.reasons })).collect::<Vec<_>>(),
                    "copies": report.copies,
                    "folding": report.folding,
                    "beyond_storage_practice": report.beyond_practice.len(),
                    "notes": notes,
                    "oligos": report.oligos,
                    "shortest": report.shortest,
                    "longest": report.longest,
                    "idt_scales": report.idt_scales,
                    "length_tier": vendor.length_tier(report.longest),
                    "flanks": flanks.as_ref().map(|f| serde_json::json!({
                        "forward": f.forward,
                        "reverse": f.reverse,
                        "forward_tm_celsius": melting_celsius(&f.forward),
                        "reverse_tm_celsius": melting_celsius(&f.reverse),
                    })),
                })
            );
            return;
        }
        println!("Wrote {} oligos ({}-{} nt) for {} to {}.", report.oligos, report.shortest, report.longest, vendor.name(), out);
        for file in files {
            println!("  {file}");
        }
        if let Some(f) = flanks {
            println!(
                "Every oligo starts with {} and ends with the reverse complement of {} (Tm {:.1} and {:.1} °C): one PCR with that pair amplifies the whole pool.",
                f.forward,
                f.reverse,
                melting_celsius(&f.forward),
                melting_celsius(&f.reverse)
            );
        }
        if let Some((shortest, longest)) = vendor.length_tier(report.longest) {
            println!("Twist prices the pool by its longest oligo, in the {shortest}-{longest} nt tier.");
        }
        if *vendor == Vendor::Idt {
            println!("IDT oPools scales that take a pool this size: {}.", report.idt_scales.join(", "));
            println!("IDT's oPools page takes Excel uploads: paste the Name and Sequence columns into its template.");
        }
        println!("Nothing was ordered.");
    }
}

/// One file to synthesize.
pub struct StoredFile {
    /// `<pool>/<name>`, as the program's pools hold it.
    pub name: String,
    /// The profile its pool is declared with.
    pub profile: String,
    bytes: Vec<u8>,
    codec: CodecKind,
    /// Reed-Solomon parity strands per stripe.
    parity: usize,
}

/// What a run of a program leaves to synthesize.
pub struct Stored {
    /// In the order the program stored them.
    pub files: Vec<StoredFile>,
    /// What the run did that leaves no file to order.
    pub notes: Vec<String>,
    /// What the program asks of a lab besides, which no sheet holds.
    pub besides: Vec<String>,
}

/// Runs the program at `path` as `nucle run` does, against pools in memory or on
/// `kept`, which was read and is not saved again, and gives back the files that it
/// stored for real and that are there when it ends. What `kept` has from before
/// has been made. However a file got
/// there (a statement, a `let`, a function, a closure, a loop, a pipeline)
/// and whatever happened to it afterwards, the pools have it or they do not.
pub fn files_left_stored(path: &str, kept: Option<NucleOS>) -> Result<Stored, String> {
    let source = nucle_vfs::input::read_to_string(path).map_err(|e| format!("Error reading source file '{path}': {e}"))?;
    let mut plan = nucle_lang::compile(&source).map_err(|e| e.to_string())?;
    let mut notes = Vec::new();
    let left_out = nucle_lang::hardware::without_reads(&mut plan.program);
    if left_out > 0 {
        notes.push(format!("{left_out} `decode reads` left out: there is nothing to sequence before the order"));
    }

    let base = Path::new(path).parent().unwrap_or_else(|| Path::new("."));
    let read = kept.is_some();
    let mut os = kept.unwrap_or_else(|| NucleOS::new(100));
    let versions = |os: &NucleOS| -> Vec<DnaFile> { os.catalog.list().into_iter().flat_map(|file| os.catalog.history(&file.filename).iter().chain([file])).cloned().collect() };
    let before: HashSet<String> = versions(&os).into_iter().map(|file| file.file_id).collect();
    let run = nucle_lang::execute_program(&mut os, &mut plan, base).map_err(|e| format!("the program stops before its end, so what it would store is not known: {e}"))?;
    notes.extend(run.steps.iter().filter(|step| step.starts_with('✗')).map(|step| format!("failed in the run: {}", step.trim_start_matches('✗').trim())));

    // A real store must be on the sheet, deleted, or named above.
    let trace = nucle_lang::take_run_trace();
    if !read {
        notes.extend(nucle_lang::hardware::loops_not_read(&trace));
    }
    let mut last_effect = std::collections::BTreeMap::new();
    let mut stored = std::collections::BTreeSet::new();
    for effect in trace.effects {
        if effect.effect == Effect::Synthesis {
            stored.insert(effect.target.clone());
        }
        last_effect.insert(effect.target, effect.effect);
    }
    let gone = stored.into_iter().filter(|file| last_effect.get(file) == Some(&Effect::Destructive));
    let mut besides: Vec<String> = gone.map(|file| format!("the program stores '{file}' and deletes it again, so it is not on the sheet")).collect();

    let mut current: Vec<&DnaFile> = os.catalog.list();
    // Primer pairs are handed out in order, so this is the order of storing.
    current.sort_by(|a, b| (a.primer_id.len(), &a.primer_id).cmp(&(b.primer_id.len(), &b.primer_id)));
    let mut wanted = Vec::new();
    for file in current {
        let Some(real) = newest_real_version(&os.catalog, file) else {
            if last_effect.get(&file.filename) == Some(&Effect::Synthesis) {
                return Err(format!("'{}' was stored through simulated noise, so its strands are not the ones to order", file.filename));
            }
            continue;
        };
        if before.contains(&real.file_id) {
            continue;
        }
        let versions = os.catalog.history(&file.filename).iter().chain([file]).filter(|v| is_real(v) && !before.contains(&v.file_id)).count();
        if versions > 1 {
            notes.push(format!("{} was stored {versions} times; only the last is on the sheet", file.filename));
        }
        wanted.push(real.clone());
    }
    let mut files = Vec::new();
    for file in wanted {
        let pool = file.filename.split('/').next().unwrap_or_default();
        let profile = plan.program.declarations.iter().find_map(|d| match d {
            Declaration::Pool(p) if p.name == pool => Some(p.profile.to_string()),
            _ => None,
        });
        files.push(StoredFile {
            profile: profile.ok_or_else(|| format!("'{}' was stored into a pool the program does not declare", file.filename))?,
            bytes: os.dna_read_version(&file.filename, file.version)?,
            codec: CodecKind::from_codec_name(&file.codec).ok_or_else(|| format!("'{}' is in a codec this version does not write: {}", file.filename, file.codec))?,
            parity: file.rs_parity_per_stripe,
            name: file.filename,
        });
    }
    if files.is_empty() {
        return Err("the program stores nothing to synthesize: no real file is left in its pools when it ends".to_string());
    }
    // A `synthesise` asks for what its pool holds, which is on the sheet if the
    // pool holds a file.
    let on_the_sheet = |pool: &str| files.iter().any(|file| file.name.split_once('/').is_some_and(|(of, _)| of == pool));
    for asked in trace.asked {
        let note = match asked.effect {
            Effect::Synthesis if on_the_sheet(&asked.pool) => continue,
            Effect::Synthesis => format!("the `synthesise` of '{}' on line {} is not on the sheet: the pool holds no file that the program stored when it ends", asked.pool, asked.line),
            _ => format!("the `sequence` of '{}' on line {} is left out: there is nothing to sequence before the order", asked.pool, asked.line),
        };
        if !besides.contains(&note) {
            besides.push(note);
        }
    }
    besides.extend(nucle_lang::hardware::of_tests(&plan.program).into_iter().map(|test| format!("{test} is not on the sheet")));
    Ok(Stored { files, notes, besides })
}

/// The newest version of `file` that is not a simulation's.
fn newest_real_version<'a>(catalog: &'a Catalog, file: &'a DnaFile) -> Option<&'a DnaFile> {
    Some(file).filter(|f| is_real(f)).or_else(|| catalog.history(&file.filename).iter().rev().find(|f| is_real(f)))
}

fn is_real(file: &DnaFile) -> bool {
    file.manifest.as_ref().is_none_or(|m| m.simulation_assumptions.is_none())
}

/// The archive header's strands, then each file's data and parity strands
/// with their primers. The files go into a pool of their own, from primer
/// pair number `first` on, so the sheet uses one pair per file however many
/// the program used up on others.
///
/// A pool that says Yin-Yang or ternary has strands that no vendor may make
/// well, so its files are written in the screened form of the codec here.
///
/// `fine` says whether the vendor can make a strand, once it is on the
/// sheet.
fn strands_of(files: &[StoredFile], first: usize, tube: &Tube, fine: &dyn Fn(&DnaStrand) -> bool, notes: &mut Vec<String>) -> Result<Made, String> {
    let mut os = NucleOS::new(first + files.len());
    os.skip_primers(first);
    for file in files {
        if let Some(holder) = tube.holder_of_file(&file.name) {
            return Err(format!("{holder} already holds a file called '{}'; reads of the tube could not say which is which, so store this one under another name or pool", file.name));
        }
        let codec = file.codec.to_order();
        if let Err(why) = os.dna_write_with_codec(&file.name, &file.bytes, file.parity, codec) {
            // Yin-Yang takes files a twentieth larger than its screened form.
            if codec == file.codec {
                return Err(why);
            }
            os.dna_write_with_codec(&file.name, &file.bytes, file.parity, file.codec)?;
            notes.push(format!("{} is on the sheet in the codec its pool has, whose strands can be hard to make: {why}", file.name));
        }
    }
    let header = header_strands(&os, tube, fine)?;
    let mut sheet = Made {
        oligos: header.iter().enumerate().map(|(i, s)| Oligo { name: format!("{HEADER_NAME}{i}"), sequence: s.to_string() }).collect(),
        strands: header.into_iter().map(|s| (None, s)).collect(),
        files: Vec::new(),
        flanks: None,
    };
    let labels = labels(files);
    for (file, label) in files.iter().zip(labels) {
        let lost = || format!("'{}' did not reach the sheet", file.name);
        let stored = os.catalog.get_by_name(&file.name).ok_or_else(lost)?;
        // One that did not suit a file was passed over.
        let pair = stored.primer_number().ok_or_else(lost)? as usize;
        if let Some(holder) = tube.holder_of_pair(pair) {
            return Err(format!("'{}' needs primer pair P{pair:04}, because one before it does not suit the file, and that is taken by {holder}. Order from pair {} on with --first-primer", file.name, tube.first_free()));
        }
        if pair >= PAIRS_KNOWN {
            return Err(format!("'{}' would get primer pair {pair}, and {} is the last that can be found on a sheet again", file.name, PAIRS_KNOWN - 1));
        }
        let start = sheet.oligos.len();
        for entry in os.pool.get_file_strands(&stored.file_id) {
            let kind = if entry.is_parity { "p" } else { "d" };
            sheet.oligos.push(Oligo { name: format!("{label}_{kind}{}", entry.strand_index), sequence: entry.strand.to_string() });
            sheet.strands.push((Some(pair), entry.strand.clone()));
        }
        sheet.files.push(OrderedFile { name: file.name.clone(), bytes: file.bytes.len(), codec: stored.codec.clone(), pair, primers: os.primers.get(&stored.primer_id).ok_or_else(lost)?.clone(), oligos: start..sheet.oligos.len() });
    }
    match share_primers(&sheet.files) {
        Some(clash) => Err(clash),
        None => Ok(sheet),
    }
}

/// What each file's oligos are named after: its own name in the characters
/// vendors take. Names that come out the same (`a b.txt` and `a_b.txt`),
/// whatever their case, are numbered in the order of the files.
fn labels(files: &[StoredFile]) -> Vec<String> {
    let plain: Vec<String> = files.iter().map(|file| oligo_name(&file.name)).collect();
    let mut seen: HashSet<String> = HashSet::new();
    let same = |a: &str| plain.iter().filter(|b| b.eq_ignore_ascii_case(a)).count() > 1;
    plain
        .iter()
        .map(|name| {
            let numbered = (1..).map(|n| format!("{name}_{n}"));
            let mut candidates = (!same(name)).then(|| name.clone()).into_iter().chain(numbered);
            candidates.find(|label| seen.insert(label.to_ascii_lowercase())).unwrap_or_default()
        })
        .collect()
}

/// Two files under one primer pair: no PCR could fetch the one without the
/// other.
fn share_primers(files: &[OrderedFile]) -> Option<String> {
    let mut holders: HashMap<[&DnaStrand; 2], &str> = HashMap::new();
    files.iter().find_map(|file| {
        let first = holders.insert([&file.primers.forward, &file.primers.reverse], &file.name)?;
        Some(format!("{first} and {} would both be under primer pair {}, so no PCR could tell them apart", file.name, file.primers.id))
    })
}

/// Where a file's primers could start a PCR besides their own sites: a
/// strand that holds the last bases of one, on either strand. Extension
/// starts from those bases, so fetching that file would copy this strand
/// too, or part of one.
fn stray_primer_sites(made: &Made, tube: &Tube) -> Option<String> {
    let Made { files, oligos, strands, .. } = made;
    let mut ends: HashMap<String, usize> = HashMap::new();
    for (i, file) in files.iter().enumerate() {
        for primer in [&file.primers.forward, &file.primers.reverse] {
            let end = DnaStrand::new(primer.bases()[primer.len() - PRIMER_3P_SCREEN..].to_vec());
            ends.insert(end.reverse_complement().to_string(), i);
            ends.insert(end.to_string(), i);
        }
    }
    let in_tube = tube.parts.iter().flat_map(|part| part.strands.iter().map(|s| (part.label.as_str(), s)));
    let ordered = oligos.iter().map(|o| o.name.as_str()).zip(strands);
    let mut found = Vec::new();
    for (label, (pair, strand)) in ordered.chain(in_tube) {
        let text = strand.to_string();
        let site = files.first().map_or(0, |f| f.primers.forward.len());
        for at in 0..(text.len() + 1).saturating_sub(PRIMER_3P_SCREEN) {
            let Some(&file) = ends.get(&text[at..at + PRIMER_3P_SCREEN]) else { continue };
            let its_own_site = *pair == Some(files[file].pair) && (at + PRIMER_3P_SCREEN == site || at + site == text.len());
            if !its_own_site {
                found.push(format!("{label} holds the end of a primer of {} ({})", files[file].name, files[file].primers.id));
            }
        }
    }
    found.first().map(|first| {
        format!("{} strand(s) hold the last {PRIMER_3P_SCREEN} bases of a primer outside its own site, so fetching a file by PCR can copy others too: {first}{}", found.len(), if found.len() > 1 { ", among others" } else { "" })
    })
}

/// The files `nucle restore` would not give back from reads of this sheet's
/// strands and those already in the tube, tried on the strands themselves.
fn not_rebuilt(made: &Made, tube: &Tube) -> Result<Vec<String>, String> {
    let Made { files, strands, .. } = made;
    let in_tube = tube.parts.iter().flat_map(|part| &part.strands);
    let reads: Vec<DnaStrand> = strands.iter().chain(in_tube).map(|(_, strand)| strand.clone()).collect();
    let report = restore_from_reads(&reads, None).map_err(|e| format!("the order does not read back: {e}"))?;
    let missing = |file: &&OrderedFile| !report.files.iter().any(|r| r.name == file.name && r.bytes.is_some());
    Ok(files
        .iter()
        .filter(missing)
        .map(|file| {
            let why = report.files.iter().find(|r| r.name == file.name).and_then(|r| r.problem.as_deref()).unwrap_or("the header read back does not list it");
            format!("`nucle restore` cannot rebuild {} from reads alone: {why}", file.name)
        })
        .collect())
}

/// Empty rows a header may be written with to get one that suits.
const SPARE_HEADER_ROWS: usize = 8;

/// The archive header for `os`, with a number of data rows no header in the
/// tube has, since that is what tells headers apart in a mixture. The number
/// is in every strand and changes all bases after it, so when one of them
/// comes out hard to make, the next number is tried.
fn header_strands(os: &NucleOS, tube: &Tube, fine: &dyn Fn(&DnaStrand) -> bool) -> Result<Vec<DnaStrand>, String> {
    let archive_header = os.archive_header();
    let needed = header::data_rows(&archive_header)?;
    let mut first = None;
    for size in (needed..).filter(|&n| !tube.has_header_of(n)).take(1 + SPARE_HEADER_ROWS) {
        let strands = match header::header_strands_of(&archive_header, size) {
            Ok(strands) => strands,
            Err(_) if first.is_some() => break,
            Err(e) => return Err(e),
        };
        if strands.iter().all(fine) {
            return Ok(strands);
        }
        first.get_or_insert(strands);
    }
    first.ok_or_else(|| "the archive header has no free size left in this tube".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, pair: usize) -> OrderedFile {
        let primers = NucleOS::new(4).primers.primers[pair].clone();
        OrderedFile { name: name.into(), bytes: 1, codec: "hedges".into(), pair, primers, oligos: 0..0 }
    }

    #[test]
    fn two_files_under_one_primer_pair_are_an_error() {
        assert_eq!(share_primers(&[file("hot/a.txt", 0), file("cold/a.txt", 1)]), None);
        let clash = share_primers(&[file("hot/a.txt", 2), file("hot/b.txt", 1), file("cold/a.txt", 2)]).unwrap();
        assert!(clash.contains("hot/a.txt and cold/a.txt") && clash.contains("P0002"), "{clash}");
    }

    #[test]
    fn a_strand_past_a_limit_is_blamed_on_what_wrote_it() {
        let made = Made { oligos: Vec::new(), files: Vec::new(), strands: Vec::new(), flanks: None };
        let past = |names: &[&str]| how_to_avoid(&names.iter().map(|name| Difficult { oligo: name.to_string(), reasons: Vec::new() }).collect::<Vec<_>>(), &made);
        assert!(past(&["header_0", "header_2"]).contains("file name") && !past(&["header_0"]).contains("Hedges"));
        assert!(past(&["cold_a.txt_p4", "header_x.txt_d0"]).contains("Hedges") && !past(&["header_x.txt_d0"]).contains("file name"));
        assert!(past(&["cold_a.txt_p4", "header_1"]).contains("Hedges") && past(&["cold_a.txt_p4", "header_1"]).contains("file name"));
    }

    /// What `nucle restore` cannot rebuild from reads is said before the
    /// money is spent.
    #[test]
    fn a_file_no_reads_can_rebuild_is_named() {
        let stored = |name: &str| StoredFile { name: name.into(), profile: "Twist".into(), bytes: name.repeat(20).into_bytes(), codec: CodecKind::Ternary, parity: 2 };
        let mut made = strands_of(&[stored("cold/a.txt"), stored("cold/b.txt")], 0, &Tube::default(), &|_: &DnaStrand| true, &mut Vec::new()).unwrap();
        assert_eq!(not_rebuilt(&made, &Tube::default()).unwrap(), Vec::<String>::new());
        // Three of the second file's strands left out, one more than its
        // parity makes up for.
        let its_own: Vec<usize> = made.strands.iter().enumerate().filter(|(_, (pair, _))| *pair == Some(1)).map(|(i, _)| i).collect();
        for &i in its_own[..3].iter().rev() {
            made.strands.remove(i);
        }
        let named = not_rebuilt(&made, &Tube::default()).unwrap();
        assert!(named.len() == 1 && named[0].contains("cannot rebuild cold/b.txt"), "{named:?}");
    }

    /// The header is written in the first size that suits the vendor and no
    /// other header in the tube has.
    #[test]
    fn a_header_strand_that_is_hard_to_make_is_written_otherwise() {
        let mut os = NucleOS::new(4);
        os.dna_write_with_codec("cold/a.txt", b"hello", 2, CodecKind::Hedges).unwrap();
        let plain = header::header_strands(&os.archive_header()).unwrap();
        let any = |_: &DnaStrand| true;
        assert_eq!(header_strands(&os, &Tube::default(), &any).unwrap(), plain);
        let other = |strand: &DnaStrand| !plain.contains(strand);
        let written = header_strands(&os, &Tube::default(), &other).unwrap();
        assert!(written.iter().all(other));
        assert_eq!(header::read_header(&written).unwrap(), os.archive_header());
        // One the vendor can make in no size is left for the check to name.
        assert_eq!(header_strands(&os, &Tube::default(), &|_: &DnaStrand| false).unwrap(), plain);
    }

    /// A payload that holds the end of another file's primer, on either
    /// strand, would be copied with that file.
    #[test]
    fn a_primer_site_inside_another_strand_is_found() {
        let files = [file("a", 0), file("b", 1)];
        let made = |strands: &[(Option<usize>, DnaStrand)]| Made {
            oligos: ["a_d0", "b_d0"].map(|name| Oligo { name: name.into(), sequence: String::new() }).to_vec(),
            files: vec![file("a", 0), file("b", 1)],
            strands: strands.to_vec(),
            flanks: None,
        };
        let tagged = |f: &OrderedFile, payload: &DnaStrand| (Some(f.pair), f.primers.tag_strand(payload));
        let plain = DnaStrand::from_str(&"ACGTCA".repeat(10)).unwrap();
        let end = DnaStrand::new(files[1].primers.reverse.bases()[8..].to_vec()).reverse_complement();
        let clean = [tagged(&files[0], &plain), tagged(&files[1], &plain)];
        assert_eq!(stray_primer_sites(&made(&clean), &Tube::default()), None);
        let holding = [tagged(&files[0], &end), clean[1].clone()];
        let found = stray_primer_sites(&made(&holding), &Tube::default()).unwrap();
        assert!(found.starts_with("1 strand(s)") && found.contains("a_d0 holds the end of a primer of b (P0001)"), "{found}");
    }
}
