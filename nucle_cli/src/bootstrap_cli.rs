//! `nucle bootstrap export|inspect`: write a pool's strands with its
//! self-describing header, and recover the header from any strand dump.

use crate::output_file::OutputFile;
use nucle_codec::bootstrap::codec_name;
use nucle_ecc::realdata::parse_sequences;
use nucle_hardware::order_sheet::Vendor;
use nucle_vfs::export::{export, ExportedFile};
use nucle_vfs::header::{merged, read_headers};
use nucle_vfs::restore::inside_flanks;
use nucle_vfs::syscall::{CodecKind, NucleOS};
use std::path::Path;

/// A stored file with strands a vendor would have trouble making.
struct HardToMake<'a> {
    name: &'a str,
    strands: usize,
    /// The command that writes it again in strands that are not.
    command: String,
}

/// `text` as one argument on a command line.
pub fn argument(text: &str) -> String {
    let plain = text.chars().all(|c| c.is_alphanumeric() || "._-/:".contains(c));
    if plain { text.to_string() } else { format!("\"{text}\"") }
}

/// Which files that can be written again have strands past the limits of Twist
/// or of IDT.
fn hard_to_make<'a>(os: &NucleOS, pool_dir: &Path, files: &'a [ExportedFile]) -> Vec<HardToMake<'a>> {
    let of_pool = if pool_dir == Path::new(crate::DEFAULT_POOL_DIR) { String::new() } else { format!("--pool-dir {} ", argument(&pool_dir.display().to_string())) };
    let past = |strand: &nucle_codec::base::DnaStrand| {
        let sequence = strand.to_string();
        [Vendor::Twist, Vendor::Idt].iter().any(|vendor| !vendor.difficulties(&sequence).is_empty())
    };
    let found = files.iter().filter(|file| file.current).filter_map(|file| {
        let strands = file.strands().filter(|strand| past(strand)).count();
        let stored_in = os.catalog.get_by_name(&file.name).and_then(|stored| CodecKind::from_codec_name(&stored.codec));
        let codec = if stored_in == Some(CodecKind::Ternary) { "ternary-screened" } else { "yin-yang-screened" };
        (strands > 0).then(|| HardToMake { name: &file.name, strands, command: format!("nucle {of_pool}migrate {} --codec {codec}", argument(&file.name)) })
    });
    found.collect()
}

pub fn cmd_export(out: &str, force: bool, all_versions: bool, pool_dir: &Path, passphrase: Option<&str>, json: bool) {
    let to = OutputFile::new(out, force);
    let failed = |why: String| -> ! {
        fail!("Export failed: {why}");
    };
    to.check().unwrap_or_else(|e| failed(e));
    let mut os = crate::open_pool(pool_dir, passphrase);
    let export = export(&os, all_versions).unwrap_or_else(|e| {
        fail!("Could not build the archive header: {e}");
    });
    // What does not come back from the pool's own strands does not come back from
    // these either.
    let unreadable: Vec<(&ExportedFile, String)> = export.files.iter().filter_map(|file| Some((file, os.dna_read_version(&file.name, file.version).err()?))).collect();
    // Each strand's name says what it is. Readers go by the strands alone.
    let mut names: Vec<String> = vec!["header".to_string(); export.header_strands.len()];
    for file in &export.files {
        let name = file.name.escape_debug();
        names.extend((0..file.data.len()).map(|i| format!("data {name} v{} d{i}", file.version)));
        names.extend((0..file.parity.len()).map(|i| format!("data {name} v{} p{}", file.version, file.data.len() + i)));
    }
    let fasta: String = names.iter().zip(export.strands()).enumerate().map(|(i, (name, s))| format!(">strand_{i} {name}\n{s}\n")).collect();
    to.write(fasta.as_bytes()).unwrap_or_else(|e| failed(e));
    if os.is_encrypted() {
        eprintln!("Note: the pool's state file is encrypted, but DNA is not: anyone with {out}, or with the strands made from it, can read the files.");
    }
    let left_out: Vec<String> = export.left_out.iter().map(|(name, version)| format!("{name} v{version}")).collect();
    if !left_out.is_empty() {
        eprintln!("Note: {} older version(s) are not in the export: {}. --all-versions puts them in, and in its header.", left_out.len(), left_out.join(", "));
    }
    for name in &export.names_too_long {
        let why = nucle_vfs::pool_name::check_length(name).err().unwrap_or_default();
        eprintln!("Not exported: {why}. Give the file a shorter one with `nucle rename`, and export again.");
    }
    let mut hard = hard_to_make(&os, pool_dir, &export.files);
    // These two are not to be written again from what the pool has.
    hard.retain(|hard| !os.may_be_older(hard.name) && !unreadable.iter().any(|(file, _)| file.current && file.name == hard.name));
    if !hard.is_empty() {
        const NAMED: usize = 10;
        let mut lines: Vec<String> = hard.iter().take(NAMED).map(|file| format!("  {} strands: {}", file.strands, file.command)).collect();
        if hard.len() > NAMED {
            lines.push(format!("  and {} more files", hard.len() - NAMED));
        }
        eprintln!(
            "Note: {} file(s) have strands past what Twist or IDT say they make well. To have them made, write the files again in strands that are not, and export after that:\n{}",
            hard.len(),
            lines.join("\n")
        );
    }
    let older: Vec<String> = export.files.iter().filter(|file| file.current && os.may_be_older(&file.name)).map(|file| format!("'{}'", file.name)).collect();
    let mut wrong = Vec::new();
    if !export.names_too_long.is_empty() {
        wrong.push(format!("{} file(s) are not exported, because their names are too long for the header", export.names_too_long.len()));
    }
    if !unreadable.is_empty() {
        let named: Vec<String> = unreadable.iter().map(|(file, why)| format!("'{}' v{} ({why})", file.name, file.version)).collect();
        let why = format!("exported as far as it is there, but it cannot be read from its strands, and could not be restored: {}", named.join(", "));
        eprintln!("Not readable: {why}.");
        wrong.push(why);
    }
    if !older.is_empty() {
        let why = format!("exported as they were before what was stored last under their names, or can be, which was lost with a damaged state of the pool: {}", older.join(", "));
        eprintln!("Not what was stored last: {why}.");
        wrong.push(why);
    }
    let lost = os.files_lost();
    if !lost.is_empty() {
        let named: Vec<String> = lost.iter().map(|name| format!("'{name}'")).collect();
        let why = format!(
            "not in the export, though the audit log has it as stored and not deleted: {}. It was lost with a damaged state of the pool, unless its deletion could not be logged. Store it \
             again, or delete it",
            named.join(", ")
        );
        eprintln!("Missing: {why}.");
        wrong.push(why);
    }
    let (header_strands, total) = (export.header_strands.len(), names.len());
    if json {
        let files: Vec<serde_json::Value> = export
            .files
            .iter()
            .map(|f| serde_json::json!({ "name": f.name, "version": f.version, "current": f.current, "strands": f.strands().count(), "primer": f.primer_id }))
            .collect();
        let left_out: Vec<serde_json::Value> = export.left_out.iter().map(|(name, version)| serde_json::json!({ "name": name, "version": version })).collect();
        let hard_to_make: Vec<serde_json::Value> = hard.iter().map(|file| serde_json::json!({ "name": file.name, "strands": file.strands, "command": file.command })).collect();
        let unreadable: Vec<serde_json::Value> = unreadable.iter().map(|(file, why)| serde_json::json!({ "name": file.name, "version": file.version, "why": why })).collect();
        let value = serde_json::json!({ "out": out, "header_strands": header_strands, "total_strands": total, "files": files, "older_versions_left_out": left_out, "hard_to_make": hard_to_make, "names_too_long": export.names_too_long, "files_lost": lost, "unreadable": unreadable });
        crate::failure::print_line(if wrong.is_empty() { value } else { crate::failure::with_failure(value, &wrong.join("; ")) });
    } else {
        println!("Wrote {total} strands to {out} ({header_strands} header + {} data).", total - header_strands);
        for f in &export.files {
            println!("  {} v{}{}: {} strands under {}", f.name, f.version, if f.current { "" } else { " (older)" }, f.strands().count(), f.primer_id);
        }
        println!("`nucle bootstrap inspect {out}` recovers the file table from the strands alone.");
    }
    if !wrong.is_empty() {
        std::process::exit(1);
    }
}

pub fn cmd_inspect(file: &str, flank: Option<&str>, json: bool) {
    let text = nucle_vfs::input::read_to_string(file).unwrap_or_else(|e| {
        fail!("Error reading '{file}': {e}");
    });
    let fail = |message: String| -> ! {
        fail!("{message}");
    };
    // Lines with anything but A, C, G and T are left out.
    let (reads, _) = parse_sequences(&text, true).unwrap_or_else(|e| fail(format!("Error parsing '{file}': {e}")));
    // A run's reads are as large again.
    drop(text);
    let flanks = flank.map(|text| crate::restore_cli::flank_pair(text).unwrap_or_else(|e| fail(e)));
    let (strands, _) = inside_flanks(&reads, flanks.as_ref());
    if strands.is_empty() {
        fail(format!("none of the {} strands carried the primer sites given", reads.len()));
    }
    let headers = read_headers(&strands);
    let count = headers.len();
    let (header, problems) = merged(headers);
    let header = match header.ok_or_else(|| problems.first().cloned().unwrap_or_default()) {
        Ok(h) => h,
        Err(e) => {
            fail!("No usable archive header in {} strands: {e}", strands.len());
        }
    };
    for why in &problems {
        eprintln!("Note: another archive header among the strands cannot be read: {why}");
    }
    if json {
        crate::failure::print(&header);
        return;
    }
    println!("Archive header recovered from {} strands", strands.len());
    if count > 1 {
        println!("  {count} headers, one for each order in the tube; the files below are of all that can be read");
    }
    println!("  default codec:  {}", codec_name(header.codec));
    println!("  strand length:  {} nt", header.strand_len);
    println!("  RS parity:      {} strands per stripe", header.rs_parity);
    println!("  files:          {}", header.files.len());
    for f in &header.files {
        let hash: String = f.hash_prefix.iter().map(|b| format!("{b:02x}")).collect();
        println!(
            "    {}  v{}  {} B  {}  {}d+{}p strands  sha256 {}…",
            f.name,
            f.version,
            f.size,
            codec_name(f.codec),
            f.data_strands,
            f.parity_strands,
            hash
        );
        if let Some(pair) = f.primer {
            println!("      primer pair {pair} of the library");
        }
        if let Some(why) = f.impossible() {
            println!("      these counts cannot be right: {why}");
        } else if let Some(note) = f.unusual() {
            println!("      written by an earlier release: {note}");
        }
    }
}
