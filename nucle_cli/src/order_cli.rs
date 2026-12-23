//! `nucle hardware order`: the strands of the files a program has stored
//! when it ends, written as an oligo-pool order sheet for Twist or IDT and
//! checked against the vendor's limits. Nothing is ordered; the sheet is
//! for a person to upload (see `nucle_hardware::order_sheet`).

use nucle_hardware::order_sheet::{check, melting_celsius, oligo_name, render, Flanks, Oligo, Vendor};
use nucle_lang::{Declaration, Effect, Operation};
use nucle_vfs::catalog::Catalog;
use nucle_vfs::file::DnaFile;
use nucle_vfs::syscall::{CodecKind, NucleOS};
use std::path::Path;

pub fn cmd_order(source: &str, vendor: &str, out: &str, flank: Option<&str>, json: bool) {
    let fail = |message: String| -> ! {
        eprintln!("{message}");
        std::process::exit(1);
    };
    let vendor = Vendor::parse(vendor).unwrap_or_else(|| fail(format!("unknown vendor '{vendor}'; expected twist or idt")));
    let format = vendor.format_for(out).unwrap_or_else(|e| fail(e));
    let flanks = flank.map(|text| Flanks::parse(text).unwrap_or_else(|e| fail(e)));
    let Stored { files, notes } = files_left_stored(source).unwrap_or_else(|e| fail(e));
    let mut oligos = oligos_of(&files).unwrap_or_else(|e| fail(e));
    if let Some(flanks) = &flanks {
        let mut problems = flanks.problems();
        if problems.is_empty() {
            let (flanked, screen) = flanks.apply(&oligos);
            problems = screen;
            oligos = flanked;
        }
        if !problems.is_empty() {
            fail(format!("these primers would not suit this order; no sheet written:\n  {}", problems.join("\n  ")));
        }
    }
    let report = check(vendor, &oligos);
    if !report.problems.is_empty() {
        fail(format!("{} would not take this order; no sheet written:\n  {}", vendor.name(), report.problems.join("\n  ")));
    }
    if let Err(e) = nucle_durable::write_atomic(out.as_ref(), render(format, &oligos).as_ref()) {
        fail(format!("Error writing '{out}': {e}"));
    }

    for note in &notes {
        eprintln!("Note: {note}");
    }
    if json {
        println!(
            "{}",
            serde_json::json!({
                "vendor": vendor.name(),
                "out": out,
                "files": files.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
                "notes": notes,
                "oligos": report.oligos,
                "shortest": report.shortest,
                "longest": report.longest,
                "idt_scales": report.idt_scales,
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
    for file in &files {
        println!("  {} ({} bytes)", file.name, file.bytes.len());
    }
    if let Some(f) = &flanks {
        println!(
            "Every oligo starts with {} and ends with the reverse complement of {} (Tm {:.1} and {:.1} °C): one PCR with that pair amplifies the whole pool.",
            f.forward,
            f.reverse,
            melting_celsius(&f.forward),
            melting_celsius(&f.reverse)
        );
    }
    if vendor == Vendor::Idt {
        println!("IDT oPools scales that take a pool this size: {}.", report.idt_scales.join(", "));
        println!("IDT's oPools page takes Excel uploads: paste the Name and Sequence columns into its template.");
    }
    println!("Nothing was ordered.");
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
fn files_left_stored(path: &str) -> Result<Stored, String> {
    let source = std::fs::read_to_string(path).map_err(|e| format!("Error reading source file '{path}': {e}"))?;
    let mut plan = nucle_lang::compile(&source).map_err(|e| e.to_string())?;
    let mut notes = Vec::new();
    let left_out = leave_out_reads(&mut plan.program.declarations);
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
    Ok(Stored { files, notes })
}

/// The newest version of `file` that is not a simulation's.
fn newest_real_version<'a>(catalog: &'a Catalog, file: &'a DnaFile) -> Option<&'a DnaFile> {
    Some(file).filter(|f| is_real(f)).or_else(|| catalog.history(&file.filename).iter().rev().find(|f| is_real(f)))
}

fn is_real(file: &DnaFile) -> bool {
    file.manifest.as_ref().is_none_or(|m| m.simulation_assumptions.is_none())
}

/// Takes every `decode reads` out of `declarations` and says how many. It
/// reads files a sequencer writes after the order, and touches no pool.
fn leave_out_reads(declarations: &mut Vec<Declaration>) -> usize {
    let before = declarations.len();
    declarations.retain(|d| !matches!(d, Declaration::Operation(Operation::Decode(_))));
    let mut left_out = before - declarations.len();
    for declaration in declarations {
        left_out += match declaration {
            Declaration::Function(function) => leave_out_reads(&mut function.body),
            Declaration::For(each) => leave_out_reads(&mut each.body),
            _ => 0,
        };
    }
    left_out
}

/// What synthesis has to make of `files`: the archive header's strands,
/// then each file's data and parity strands with their primers. The files go
/// into a pool of their own, so the sheet uses one primer pair per file,
/// however many the program used up on others.
fn oligos_of(files: &[StoredFile]) -> Result<Vec<Oligo>, String> {
    let mut os = NucleOS::new(files.len());
    for file in files {
        os.dna_write_with_codec(&file.name, &file.bytes, file.parity, file.codec)?;
    }
    let header = os.archive_header().to_strands().map_err(|e| e.to_string())?;
    let mut oligos: Vec<Oligo> = header.iter().enumerate().map(|(i, s)| Oligo { name: format!("header_{i}"), sequence: s.to_string() }).collect();
    for file in files {
        let id = &os.catalog.get_by_name(&file.name).ok_or_else(|| format!("'{}' did not reach the sheet", file.name))?.file_id;
        for entry in os.pool.get_file_strands(id) {
            let kind = if entry.is_parity { "p" } else { "d" };
            oligos.push(Oligo { name: format!("{}_{kind}{}", oligo_name(&file.name), entry.strand_index), sequence: entry.strand.to_string() });
        }
    }
    Ok(oligos)
}
