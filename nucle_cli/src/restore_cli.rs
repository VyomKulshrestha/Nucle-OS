//! `nucle restore`: the files a pool held, rebuilt from sequencing reads
//! alone (see `nucle_vfs::restore`). Each file is written under `--out` by
//! the name the archive header gives it.

use nucle_codec::base::DnaStrand;
use nucle_ecc::realdata::parse_sequences;
use nucle_hardware::order_sheet::Flanks;
use nucle_index::primer::PrimerPair;
use nucle_vfs::restore::{restore_and_say, RestoredFile};
use crate::failure::with_failure;
use crate::output_dir::{is_called, OutputDir};
use std::path::{Path, PathBuf};

pub fn cmd_restore(reads_path: &str, out: &str, force: bool, flank: Option<&str>, json: bool) {
    let fail = |message: String| -> ! {
        fail!("{message}");
    };
    let text = nucle_vfs::input::read_to_string(reads_path).unwrap_or_else(|e| fail(format!("Error reading '{reads_path}': {e}")));
    let (reads, skipped) = parse_sequences(&text, true).unwrap_or_else(|e| fail(format!("Error parsing '{reads_path}': {e}")));
    // A run's reads are as large again.
    drop(text);
    let flanks = flank.map(|text| flank_pair(text).unwrap_or_else(|e| fail(e)));
    let report = restore_and_say(&reads, flanks.as_ref(), &|what| eprintln!("{what}")).unwrap_or_else(|e| fail(e));

    for why in &report.header_problems {
        eprintln!("Note: the reads hold another archive header, whose files are not listed: {why}");
    }
    if let Some(gap) = &report.header_gap {
        eprintln!("Note: {gap}.");
    }
    // What is left over when a header is known to be incomplete is its own.
    let others = report.others.note().filter(|_| report.header_problems.is_empty());
    if let Some(others) = &others {
        eprintln!("Note: {others}");
    }
    // The header can list several versions of one name. The newest is the
    // file; an older one gets its version after the name.
    let versions = &report.header.files;
    let newest = |name: &str| versions.iter().filter(|f| f.name == name).map(|f| f.version).max();
    // One file that cannot be written says nothing about the next.
    let mut written: Vec<Result<PathBuf, String>> = Vec::new();
    let mut to = OutputDir::new(Path::new(out), force);
    for (file, listed) in report.files.iter().zip(versions) {
        let write = |bytes: &Vec<u8>| {
            let name = if newest(&file.name) == Some(listed.version) { file.name.clone() } else { format!("{}.v{}", file.name, listed.version) };
            to.write(&name, bytes).map_err(|e| format!("rebuilt, but not written: {e}"))
        };
        let path = file.bytes.as_ref().map_or_else(|| Err(file.problem.clone().unwrap_or_else(|| "not rebuilt".into())), write);
        written.push(path);
    }
    let restored = written.iter().filter(|p| p.is_ok()).count();
    let elsewhere = |(file, path): (&RestoredFile, &Result<PathBuf, String>)| {
        let path = path.as_ref().ok().filter(|path| !is_called(Path::new(out), path, &file.name))?;
        Some(format!("'{}' as '{}'", file.name.escape_debug(), path.strip_prefix(out).unwrap_or(path).display().to_string().replace('\\', "/")))
    };
    let renamed: Vec<String> = report.files.iter().zip(&written).filter_map(elsewhere).collect();
    if !renamed.is_empty() {
        eprintln!("Note: {} file(s) are written under another name than the archive has for them, because of where it leads or what a disk takes: {}", renamed.len(), renamed.join(", "));
    }

    // A second archive whose files cannot be listed is missing as much as a
    // file that does not come back.
    let mut wrong: Vec<String> = Vec::new();
    if restored < report.files.len() {
        wrong.push(format!("{} of {} files are not written", report.files.len() - restored, report.files.len()));
    }
    wrong.extend(report.header_gap.clone());
    wrong.extend(report.header_problems.iter().map(|why| format!("the reads hold another archive header, whose files are not listed: {why}")));
    wrong.extend(others.iter().filter(|_| report.others.a_file).cloned());

    if json {
        let files: Vec<serde_json::Value> = report
            .files
            .iter()
            .zip(&written)
            .zip(versions)
            .map(|((f, path), listed)| {
                serde_json::json!({
                    "name": f.name,
                    "version": listed.version,
                    "size": f.size,
                    "codec": f.codec,
                    "reads": f.reads,
                    "restored": path.is_ok(),
                    "path": path.as_ref().ok().map(|p| p.display().to_string()),
                    "problem": path.as_ref().err().or(f.problem.as_ref()),
                })
            })
            .collect();
        let value = serde_json::json!({
            "reads": report.reads,
            "reads_skipped": skipped,
            "reads_inside_flanks": report.reads_inside_flanks,
            "header_problems": report.header_problems,
            "header_gap": report.header_gap,
            "other_reads": others,
            "unlisted_files": report.others.a_file,
            "files": files,
        });
        println!("{}", if wrong.is_empty() { value } else { with_failure(value, &wrong.join("; ")) });
    } else {
        println!("Read {} reads ({} with other bases left out).", report.reads, skipped);
        if flanks.is_some() {
            println!("{} carried the outer primer sites.", report.reads_inside_flanks);
        }
        println!("The archive header lists {} file(s); {} rebuilt:", report.files.len(), restored);
        for (f, path) in report.files.iter().zip(&written) {
            match path {
                Ok(p) => println!("  ✓ {} ({} B, {}) from {} reads -> {}", f.name, f.size, f.codec, f.reads, p.display()),
                Err(why) => println!("  ✗ {} ({} B, {}): {}", f.name, f.size, f.codec, why),
            }
        }
    }
    if !wrong.is_empty() {
        std::process::exit(1);
    }
}

/// The outer primer pair `--flank` names.
pub fn flank_pair(text: &str) -> Result<PrimerPair, String> {
    let flanks = Flanks::parse(text)?;
    let strand = |s: &str| DnaStrand::from_str(s).map_err(|e| format!("primer '{s}': {e}"));
    Ok(PrimerPair::new("flank", strand(&flanks.forward)?, strand(&flanks.reverse)?))
}
