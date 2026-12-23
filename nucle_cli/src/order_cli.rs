//! `nucle hardware order`: the strands of the files a program has stored
//! when it ends, written as an oligo-pool order sheet for Twist or IDT and
//! checked against the vendor's limits. Nothing is ordered; the sheet is
//! for a person to upload (see `nucle_hardware::order_sheet`).

use crate::tube::{Tube, PAIRS_KNOWN};
use nucle_codec::base::DnaStrand;
use nucle_hardware::order_sheet::{check, melting_celsius, oligo_name, render, Difficult, Flanks, Oligo, OrderCheck, Vendor, HAIRPIN_ARM, PRIMER_3P_SCREEN};
use nucle_index::primer::PrimerPair;
use nucle_lang::{Declaration, Effect};
use nucle_vfs::catalog::Catalog;
use nucle_vfs::file::DnaFile;
use nucle_vfs::restore::restore_from_reads;
use nucle_vfs::syscall::{CodecKind, NucleOS};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub struct OrderArgs {
    pub source: String,
    pub vendor: String,
    pub out: String,
    pub flank: Option<String>,
    pub in_tube: Vec<String>,
    pub first_primer: Option<usize>,
    pub allow_difficult: bool,
}

pub fn cmd_order(args: OrderArgs, passphrase: Option<&str>, json: bool) {
    match order(&args, passphrase) {
        Ok(order) => order.print(&args.out, json),
        Err(message) => {
            eprintln!("{message}");
            std::process::exit(1);
        }
    }
}

/// A sheet that was written, and what there is to say about it.
struct Order {
    vendor: Vendor,
    flanks: Option<Flanks>,
    files: Vec<OrderedFile>,
    notes: Vec<String>,
    report: OrderCheck,
}

/// A file on the sheet, with the primer pair its strands carry.
struct OrderedFile {
    name: String,
    bytes: usize,
    /// The pair's number in the primer library.
    pair: usize,
    primers: PrimerPair,
}

fn order(args: &OrderArgs, passphrase: Option<&str>) -> Result<Order, String> {
    let vendor = Vendor::parse(&args.vendor).ok_or_else(|| format!("unknown vendor '{}'; expected twist or idt", args.vendor))?;
    let format = vendor.format_for(&args.out)?;
    let flanks = args.flank.as_deref().map(Flanks::parse).transpose()?;
    if args.in_tube.iter().any(|path| same_file(path, &args.out)) {
        return Err(format!("'{}' says what the tube already holds; write the new sheet beside it, not over it", args.out));
    }
    let tube = Tube::read(&args.in_tube, passphrase)?;
    let Stored { files, mut notes } = files_left_stored(&args.source, vendor)?;
    let first = first_primer(args.first_primer, files.len(), &tube, &mut notes)?;

    // The header can be written in several ways; one the vendor can make.
    let fine = |strand: &DnaStrand| {
        let oligo = Oligo { name: String::new(), sequence: strand.to_string() };
        let made = flanks.as_ref().map_or(oligo.sequence.clone(), |f| f.wrap(&oligo).sequence);
        vendor.difficulties(&made).is_empty()
    };
    let Sheet { mut oligos, strands, files: ordered } = strands_of(&files, first, &tube, &fine)?;
    notes.extend(stray_primer_sites(&ordered, &oligos, &strands, &tube));
    notes.extend(not_rebuilt(&ordered, &strands, &tube)?);
    if let Some(flanks) = &flanks {
        let mut problems = flanks.problems();
        if problems.is_empty() {
            let (flanked, screen) = flanks.apply(&oligos);
            problems = screen;
            oligos = flanked;
        }
        if !problems.is_empty() {
            return Err(format!("these primers would not suit this order; no sheet written:\n  {}", problems.join("\n  ")));
        }
    }
    let report = check(vendor, &oligos);
    if !report.problems.is_empty() {
        return Err(format!("{} would not take this order; no sheet written:\n  {}", vendor.name(), report.problems.join("\n  ")));
    }
    if !report.difficult.is_empty() {
        if !args.allow_difficult {
            return Err(format!(
                "{} of {} oligos are past {}'s limits; no sheet written:\n{}\n{} To order these all the same, pass --allow-difficult.",
                report.difficult.len(),
                report.oligos,
                vendor.name(),
                listed(&report.difficult),
                how_to_avoid(&report.difficult)
            ));
        }
        notes.push(format!("{} of {} oligos are past {}'s limits and are named {OVER_LIMITS} on the sheet:\n{}", report.difficult.len(), report.oligos, vendor.name(), listed(&report.difficult)));
        let over: HashSet<&str> = report.difficult.iter().map(|d| d.oligo.as_str()).collect();
        for oligo in oligos.iter_mut().filter(|o| over.contains(o.name.as_str())) {
            oligo.name.push_str(OVER_LIMITS);
        }
    }
    if !report.copies.is_empty() {
        notes.push(format!(
            "{} have the same sequence as an oligo before them, as the parity of a file that fits in one strand does (hedges numbers its strands); a vendor may make them as one, and then nothing makes up for losing it",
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
    notes.extend(vendor.pool_size_note(report.oligos));
    if report.beyond_practice > 0 {
        notes.push(format!(
            "{} of {} oligos have 5 or more of one base in a row or a GC content outside 40-60%, which published DNA-storage pools avoided; expect fewer reads of them",
            report.beyond_practice, report.oligos
        ));
    }
    if let Err(e) = nucle_durable::write_atomic(args.out.as_ref(), render(format, &oligos).as_ref()) {
        return Err(format!("Error writing '{}': {e}", args.out));
    }
    Ok(Order { vendor, flanks, files: ordered, notes, report })
}

/// The archive header's strands are named this and their number.
const HEADER_NAME: &str = "header_";

/// What to change so that none of `difficult` is needed.
fn how_to_avoid(difficult: &[Difficult]) -> String {
    let is_header = |d: &Difficult| d.oligo.strip_prefix(HEADER_NAME).is_some_and(|number| number.bytes().all(|b| b.is_ascii_digit()));
    let mut advice = Vec::new();
    if !difficult.iter().all(is_header) {
        advice.push("A pool with `codec: Hedges` avoids them in a file's strands, whatever the file holds.");
    }
    if difficult.iter().any(is_header) {
        advice.push("The header's strands spell out the files' names and sizes, whatever the codec: another file name changes them.");
    }
    advice.join(" ")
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
    for part in tube.parts.iter().filter(|part| part.pairs.len() > part.files.len()) {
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

impl Order {
    fn print(&self, out: &str, json: bool) {
        for note in &self.notes {
            eprintln!("Note: {note}");
        }
        let Order { vendor, flanks, files, notes, report } = self;
        if json {
            println!(
                "{}",
                serde_json::json!({
                    "vendor": vendor.name(),
                    "out": out,
                    "files": files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
                    "primers": files.iter().map(|f| serde_json::json!({
                        "file": f.name,
                        "pair": f.primers.id,
                        "forward": f.primers.forward.to_string(),
                        "reverse": f.primers.reverse.to_string(),
                    })).collect::<Vec<_>>(),
                    "over_limits": report.difficult.iter().map(|d| serde_json::json!({ "oligo": format!("{}{OVER_LIMITS}", d.oligo), "reasons": d.reasons })).collect::<Vec<_>>(),
                    "copies": report.copies,
                    "folding": report.folding,
                    "beyond_storage_practice": report.beyond_practice,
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
            println!("  {} ({} bytes), primers {}: {} and {}", file.name, file.bytes, file.primers.id, file.primers.forward, file.primers.reverse);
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
struct StoredFile {
    /// `<pool>/<name>`, as the program's pools hold it.
    name: String,
    bytes: Vec<u8>,
    codec: CodecKind,
    /// Reed-Solomon parity strands per stripe.
    parity: usize,
}

/// What a run of a program leaves to synthesize.
struct Stored {
    /// In the order the program stored them.
    files: Vec<StoredFile>,
    /// What the run did that the sheet does not hold.
    notes: Vec<String>,
}

/// Runs the program at `path` as `nucle run` does, against pools in memory,
/// and gives back the files stored for real when it ends. However a file got
/// there (a statement, a `let`, a function, a closure, a loop, a pipeline)
/// and whatever happened to it afterwards, the pools have it or they do not.
fn files_left_stored(path: &str, vendor: Vendor) -> Result<Stored, String> {
    let source = std::fs::read_to_string(path).map_err(|e| format!("Error reading source file '{path}': {e}"))?;
    let mut plan = nucle_lang::compile(&source).map_err(|e| e.to_string())?;
    let mut notes = Vec::new();
    let left_out = nucle_lang::hardware::without_reads(&mut plan.program);
    if left_out > 0 {
        notes.push(format!("{left_out} `decode reads` left out: there is nothing to sequence before the order"));
    }

    let base = Path::new(path).parent().unwrap_or_else(|| Path::new("."));
    let mut os = NucleOS::new(100);
    let run = nucle_lang::execute_program(&mut os, &mut plan, base).map_err(|e| format!("the program stops before its end, so no sheet was written: {e}"))?;
    notes.extend(run.steps.iter().filter(|step| step.starts_with('✗')).map(|step| format!("failed in the run: {}", step.trim_start_matches('✗').trim())));

    // A real store must be on the sheet, deleted, or named above.
    let mut last_effect = std::collections::BTreeMap::new();
    for effect in nucle_lang::take_run_trace().effects {
        last_effect.insert(effect.target, effect.effect);
    }

    let mut current: Vec<&DnaFile> = os.catalog.list();
    // Primer pairs are handed out in order, so this is the order of storing.
    current.sort_by(|a, b| (a.primer_id.len(), &a.primer_id).cmp(&(b.primer_id.len(), &b.primer_id)));
    let mut wanted = Vec::new();
    for file in current {
        let Some(real) = newest_real_version(&os.catalog, file) else {
            if last_effect.get(&file.filename) == Some(&Effect::Synthesis) {
                return Err(format!("'{}' was stored through simulated noise, so its strands are not the ones to order; no sheet was written", file.filename));
            }
            continue;
        };
        let versions = os.catalog.history(&file.filename).iter().chain([file]).filter(|v| is_real(v)).count();
        if versions > 1 {
            notes.push(format!("{} was stored {versions} times; only the last is on the sheet", file.filename));
        }
        wanted.push(real.clone());
    }
    let mut files = Vec::new();
    for file in wanted {
        files.push(StoredFile {
            bytes: os.dna_read_version(&file.filename, file.version)?,
            codec: CodecKind::from_codec_name(&file.codec).ok_or_else(|| format!("'{}' is in a codec this version does not write: {}", file.filename, file.codec))?,
            parity: file.rs_parity_per_stripe,
            name: file.filename,
        });
    }
    if files.is_empty() {
        return Err("the program stores nothing to synthesize: no real file is left in its pools when it ends".to_string());
    }
    for declaration in &plan.program.declarations {
        let Declaration::Pool(pool) = declaration else { continue };
        let other = Vendor::parse(&pool.profile.to_string()).filter(|&other| other != vendor);
        let holds_a_file = files.iter().any(|file| file.name.split('/').next() == Some(pool.name.as_str()));
        if let Some(other) = other.filter(|_| holds_a_file) {
            notes.push(format!("the program declares pool '{}' for {}, and its files are on this sheet for {}", pool.name, other.name(), vendor.name()));
        }
    }
    Ok(Stored { files, notes })
}

/// The newest version of `file` that is not a simulation's.
fn newest_real_version<'a>(catalog: &'a Catalog, file: &'a DnaFile) -> Option<&'a DnaFile> {
    Some(file).filter(|f| is_real(f)).or_else(|| catalog.history(&file.filename).iter().rev().find(|f| is_real(f)))
}

fn is_real(file: &DnaFile) -> bool {
    file.manifest.as_ref().is_none_or(|m| m.simulation_assumptions.is_none())
}

/// What synthesis has to make, before any outer primers go on.
struct Sheet {
    oligos: Vec<Oligo>,
    /// The oligos' strands in the same order, each with the number of its
    /// primer pair; the header's have none.
    strands: Vec<(Option<usize>, DnaStrand)>,
    files: Vec<OrderedFile>,
}

/// The archive header's strands, then each file's data and parity strands
/// with their primers. The files go into a pool of their own, from primer
/// pair number `first` on, so the sheet uses one pair per file however many
/// the program used up on others.
///
/// `fine` says whether the vendor can make a strand, once it is on the
/// sheet.
fn strands_of(files: &[StoredFile], first: usize, tube: &Tube, fine: &dyn Fn(&DnaStrand) -> bool) -> Result<Sheet, String> {
    let mut os = NucleOS::new(first + files.len());
    os.skip_primers(first);
    for file in files {
        if let Some(holder) = tube.holder_of_file(&file.name) {
            return Err(format!("{holder} already holds a file called '{}'; reads of the tube could not say which is which, so store this one under another name or pool", file.name));
        }
        os.dna_write_with_codec(&file.name, &file.bytes, file.parity, file.codec)?;
    }
    let header = header_strands(&os, tube, fine)?;
    let mut sheet = Sheet {
        oligos: header.iter().enumerate().map(|(i, s)| Oligo { name: format!("{HEADER_NAME}{i}"), sequence: s.to_string() }).collect(),
        strands: header.into_iter().map(|s| (None, s)).collect(),
        files: Vec::new(),
    };
    let labels = labels(files);
    for ((file, label), pair) in files.iter().zip(labels).zip(first..) {
        let lost = || format!("'{}' did not reach the sheet", file.name);
        let stored = os.catalog.get_by_name(&file.name).ok_or_else(lost)?;
        for entry in os.pool.get_file_strands(&stored.file_id) {
            let kind = if entry.is_parity { "p" } else { "d" };
            sheet.oligos.push(Oligo { name: format!("{label}_{kind}{}", entry.strand_index), sequence: entry.strand.to_string() });
            sheet.strands.push((Some(pair), entry.strand.clone()));
        }
        sheet.files.push(OrderedFile { name: file.name.clone(), bytes: file.bytes.len(), pair, primers: os.primers.get(&stored.primer_id).ok_or_else(lost)?.clone() });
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
fn stray_primer_sites(files: &[OrderedFile], oligos: &[Oligo], strands: &[(Option<usize>, DnaStrand)], tube: &Tube) -> Option<String> {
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
fn not_rebuilt(files: &[OrderedFile], strands: &[(Option<usize>, DnaStrand)], tube: &Tube) -> Result<Vec<String>, String> {
    let in_tube = tube.parts.iter().flat_map(|part| &part.strands);
    let reads: Vec<DnaStrand> = strands.iter().chain(in_tube).map(|(_, strand)| strand.clone()).collect();
    let report = restore_from_reads(&reads, None).map_err(|e| format!("the sheet does not read back, so it was not written: {e}"))?;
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

/// Empty strands a header may be written with to get one that suits.
const SPARE_HEADER_STRANDS: usize = 8;

/// The archive header for `os`, with a number of strands no header in the
/// tube has, since that is what tells headers apart in a mixture. The number
/// is in every strand and changes all bases after it, so when one of them
/// comes out hard to make, the next number is tried.
fn header_strands(os: &NucleOS, tube: &Tube, fine: &dyn Fn(&DnaStrand) -> bool) -> Result<Vec<DnaStrand>, String> {
    let header = os.archive_header();
    let needed = header.to_strands().map_err(|e| e.to_string())?.len() - 1;
    let mut first = None;
    for size in (needed..).filter(|&n| !tube.has_header_of(n)).take(1 + SPARE_HEADER_STRANDS) {
        let strands = match header.to_strands_of(size) {
            Ok(strands) => strands,
            Err(_) if first.is_some() => break,
            Err(e) => return Err(e.to_string()),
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
    use nucle_codec::bootstrap::ArchiveHeader;

    fn file(name: &str, pair: usize) -> OrderedFile {
        let primers = NucleOS::new(4).primers.primers[pair].clone();
        OrderedFile { name: name.into(), bytes: 1, pair, primers }
    }

    #[test]
    fn two_files_under_one_primer_pair_are_an_error() {
        assert_eq!(share_primers(&[file("hot/a.txt", 0), file("cold/a.txt", 1)]), None);
        let clash = share_primers(&[file("hot/a.txt", 2), file("hot/b.txt", 1), file("cold/a.txt", 2)]).unwrap();
        assert!(clash.contains("hot/a.txt and cold/a.txt") && clash.contains("P0002"), "{clash}");
    }

    #[test]
    fn a_strand_past_a_limit_is_blamed_on_what_wrote_it() {
        let past = |names: &[&str]| how_to_avoid(&names.iter().map(|name| Difficult { oligo: name.to_string(), reasons: Vec::new() }).collect::<Vec<_>>());
        assert!(past(&["header_0", "header_2"]).contains("file name") && !past(&["header_0"]).contains("Hedges"));
        assert!(past(&["cold_a.txt_p4", "header_x.txt_d0"]).contains("Hedges") && !past(&["header_x.txt_d0"]).contains("file name"));
        assert!(past(&["cold_a.txt_p4", "header_1"]).contains("Hedges") && past(&["cold_a.txt_p4", "header_1"]).contains("file name"));
    }

    /// The header is written in the first size that suits the vendor and no
    /// other header in the tube has.
    #[test]
    fn a_header_strand_that_is_hard_to_make_is_written_otherwise() {
        let mut os = NucleOS::new(4);
        os.dna_write_with_codec("cold/a.txt", b"hello", 2, CodecKind::Hedges).unwrap();
        let plain = os.archive_header().to_strands().unwrap();
        let any = |_: &DnaStrand| true;
        assert_eq!(header_strands(&os, &Tube::default(), &any).unwrap(), plain);
        let other = |strand: &DnaStrand| !plain.contains(strand);
        let written = header_strands(&os, &Tube::default(), &other).unwrap();
        assert!(written.iter().all(other));
        assert_eq!(ArchiveHeader::from_strands(&written).unwrap(), os.archive_header());
        // One the vendor can make in no size is left for the check to name.
        assert_eq!(header_strands(&os, &Tube::default(), &|_: &DnaStrand| false).unwrap(), plain);
    }

    /// A payload that holds the end of another file's primer, on either
    /// strand, would be copied with that file.
    #[test]
    fn a_primer_site_inside_another_strand_is_found() {
        let files = [file("a", 0), file("b", 1)];
        let tagged = |f: &OrderedFile, payload: &DnaStrand| (Some(f.pair), f.primers.tag_strand(payload));
        let plain = DnaStrand::from_str(&"ACGTCA".repeat(10)).unwrap();
        let end = DnaStrand::new(files[1].primers.reverse.bases()[8..].to_vec()).reverse_complement();
        let oligos = ["a_d0", "b_d0"].map(|name| Oligo { name: name.into(), sequence: String::new() });
        let clean = [tagged(&files[0], &plain), tagged(&files[1], &plain)];
        assert_eq!(stray_primer_sites(&files, &oligos, &clean, &Tube::default()), None);
        let holding = [tagged(&files[0], &end), clean[1].clone()];
        let found = stray_primer_sites(&files, &oligos, &holding, &Tube::default()).unwrap();
        assert!(found.starts_with("1 strand(s)") && found.contains("a_d0 holds the end of a primer of b (P0001)"), "{found}");
    }
}
