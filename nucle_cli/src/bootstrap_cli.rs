//! `nucle bootstrap export|inspect`: write a pool's strands with its
//! self-describing header, and recover the header from any strand dump.

use crate::output_file::OutputFile;
use nucle_codec::base::DnaStrand;
use nucle_codec::bootstrap::{codec_name, ArchiveHeader};
use nucle_ecc::realdata::parse_sequences;
use nucle_vfs::export::export;

pub fn cmd_export(out: &str, force: bool, all_versions: bool, pool_dir: &std::path::Path, passphrase: Option<&str>, json: bool) {
    let to = OutputFile::new(out, force);
    let failed = |why: String| -> ! {
        eprintln!("Export failed: {why}");
        std::process::exit(1);
    };
    to.check().unwrap_or_else(|e| failed(e));
    let os = crate::open_pool(pool_dir, passphrase);
    let export = export(&os, all_versions).unwrap_or_else(|e| {
        eprintln!("Could not build the archive header: {e}");
        std::process::exit(1);
    });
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
    let (header_strands, total) = (export.header_strands.len(), names.len());
    if json {
        let files: Vec<serde_json::Value> = export
            .files
            .iter()
            .map(|f| serde_json::json!({ "name": f.name, "version": f.version, "current": f.current, "strands": f.strands().count(), "primer": f.primer_id }))
            .collect();
        let left_out: Vec<serde_json::Value> = export.left_out.iter().map(|(name, version)| serde_json::json!({ "name": name, "version": version })).collect();
        println!("{}", serde_json::json!({ "out": out, "header_strands": header_strands, "total_strands": total, "files": files, "older_versions_left_out": left_out }));
    } else {
        println!("Wrote {total} strands to {out} ({header_strands} header + {} data).", total - header_strands);
        for f in &export.files {
            println!("  {} v{}{}: {} strands under {}", f.name, f.version, if f.current { "" } else { " (older)" }, f.strands().count(), f.primer_id);
        }
        println!("`nucle bootstrap inspect {out}` recovers the file table from the strands alone.");
    }
}

pub fn cmd_inspect(file: &str, flank: Option<&str>, json: bool) {
    let text = std::fs::read_to_string(file).unwrap_or_else(|e| {
        eprintln!("Error reading '{file}': {e}");
        std::process::exit(1);
    });
    // Lines with anything but A, C, G and T are left out.
    let (mut strands, _) = parse_sequences(&text, true).unwrap_or_else(|e| {
        eprintln!("Error parsing '{file}': {e}");
        std::process::exit(1);
    });
    if let Some(flank) = flank {
        let flanks = nucle_hardware::order_sheet::Flanks::parse(flank).unwrap_or_else(|e| {
            eprintln!("{e}");
            std::process::exit(1);
        });
        strands = strands.iter().filter_map(|s| DnaStrand::from_str(flanks.strip(&s.to_string())).ok()).collect();
    }
    let header = match ArchiveHeader::from_strands(&strands) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("No usable archive header in {} strands: {e}", strands.len());
            std::process::exit(1);
        }
    };
    let headers = ArchiveHeader::every_from_strands(&strands);
    for why in headers.iter().filter_map(|h| h.as_ref().err()) {
        eprintln!("Note: another archive header among the strands cannot be read: {why}");
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&header).unwrap());
        return;
    }
    println!("Archive header recovered from {} strands", strands.len());
    if headers.len() > 1 {
        println!("  {} headers, one for each order in the tube; the files below are of all that can be read", headers.len());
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
        if let Some(why) = f.impossible() {
            println!("      these counts cannot be right: {why}");
        } else if let Some(note) = f.unusual() {
            println!("      written by an earlier release: {note}");
        }
    }
}
