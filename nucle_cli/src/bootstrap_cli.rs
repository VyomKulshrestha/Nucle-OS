//! `nucle bootstrap export|inspect`: write a pool's strands with its
//! self-describing header, and recover the header from any strand dump.

use nucle_codec::base::DnaStrand;
use nucle_codec::bootstrap::{codec_name, ArchiveHeader};
use nucle_ecc::realdata::parse_sequences;

pub fn cmd_export(out: &str, pool_dir: &std::path::Path, passphrase: Option<&str>, json: bool) {
    let os = crate::open_pool(pool_dir, passphrase);
    let strands = os.strands_with_header().unwrap_or_else(|e| {
        eprintln!("Could not build the archive header: {e}");
        std::process::exit(1);
    });
    let header_strands = os.archive_header().to_strands().map(|s| s.len()).unwrap_or(0);
    let mut fasta = String::new();
    for (i, s) in strands.iter().enumerate() {
        let label = if i < header_strands { "header" } else { "data" };
        fasta.push_str(&format!(">strand_{i} {label}\n{s}\n"));
    }
    if let Err(e) = nucle_durable::write_atomic(out.as_ref(), fasta.as_bytes()) {
        eprintln!("Error writing '{out}': {e}");
        std::process::exit(1);
    }
    if os.is_encrypted() {
        eprintln!("Note: the pool's state file is encrypted, but DNA is not: anyone with {out}, or with the strands made from it, can read the files.");
    }
    if json {
        println!("{}", serde_json::json!({ "out": out, "header_strands": header_strands, "total_strands": strands.len() }));
    } else {
        println!("Wrote {} strands to {} ({} header + {} data).", strands.len(), out, header_strands, strands.len() - header_strands);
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
