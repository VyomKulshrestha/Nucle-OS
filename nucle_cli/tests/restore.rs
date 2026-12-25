//! `nucle restore` through the compiled binary: files rebuilt from reads of
//! an order sheet alone, with no pool directory.

use std::path::{Path, PathBuf};
use std::process::Command;

const PAIR: &str = "ACGTCAGTGCATGACTGACT,TGCATCAGTCAGACTGCATG";

fn nucle() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_restore_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A flanked order sheet for a pool holding `payload` as `notes.txt`.
fn sheet(dir: &Path, codec: &str, payload: &str) -> Vec<String> {
    std::fs::write(dir.join("notes.txt"), payload).unwrap();
    std::fs::write(dir.join("p.nsl"), format!("pool lab: DnaPool {{ codec: {codec}, redundancy: 4x, profile: Twist }}\nstore \"notes.txt\" into lab\n")).unwrap();
    let out = nucle().args(["hardware", "order"]).arg(dir.join("p.nsl")).args(["--vendor", "twist", "--flank", PAIR, "--out"]).arg(dir.join("order.fasta")).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    std::fs::read_to_string(dir.join("order.fasta")).unwrap().lines().filter(|l| !l.starts_with('>')).map(str::to_string).collect()
}

/// Three reads of each oligo, shuffled: one exact, one with a base
/// changed, one with a base dropped, as FASTQ.
fn reads(oligos: &[String]) -> String {
    let mut reads = Vec::new();
    for (i, oligo) in oligos.iter().enumerate() {
        let mut changed: Vec<char> = oligo.chars().collect();
        let at = 45 + (i * 7) % 50;
        changed[at] = if changed[at] == 'A' { 'C' } else { 'A' };
        let mut dropped: Vec<char> = oligo.chars().collect();
        dropped.remove(60 + (i * 5) % 40);
        reads.push(oligo.clone());
        reads.push(changed.into_iter().collect());
        reads.push(dropped.into_iter().collect());
    }
    reads.reverse();
    reads.iter().enumerate().map(|(i, r)| format!("@r{i}\n{r}\n+\n{}\n", "I".repeat(r.len()))).collect()
}

#[test]
fn a_hedges_file_comes_back_from_reads_of_its_order_sheet() {
    let dir = scratch("hedges");
    let payload = "Written by NucleScript, read back from its reads alone.\n".repeat(4);
    std::fs::write(dir.join("reads.fastq"), reads(&sheet(&dir, "Hedges", &payload))).unwrap();
    let out = nucle().arg("--json").arg("restore").arg(dir.join("reads.fastq")).args(["--flank", PAIR, "--out"]).arg(dir.join("restored")).output().unwrap();
    assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["files"][0]["name"], "lab/notes.txt");
    assert_eq!(v["files"][0]["restored"], true);
    assert_eq!(std::fs::read_to_string(dir.join("restored").join("lab").join("notes.txt")).unwrap(), payload);

    // Without the flanks named, every strand's own primers are found inside
    // them.
    let bare = nucle().arg("restore").arg(dir.join("reads.fastq")).args(["--out"]).arg(dir.join("bare")).output().unwrap();
    assert!(bare.status.success(), "{}{}", String::from_utf8_lossy(&bare.stdout), String::from_utf8_lossy(&bare.stderr));
    // With the wrong ones named, no read has them.
    let wrong = "GATTGCCAACTGGTACCTTG,CCTAGTTGACAGGCAATCGT";
    let out = nucle().arg("restore").arg(dir.join("reads.fastq")).args(["--flank", wrong, "--out"]).arg(dir.join("wrong")).output().unwrap();
    assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("carried the primer sites given"));
}

/// The header of an earlier release does not name the files' primers. What
/// that takes is said while it is done, and not on standard output.
#[test]
fn a_search_for_the_primers_of_files_is_announced() {
    use nucle_vfs::syscall::{CodecKind, NucleOS};
    let dir = scratch("old_header");
    let mut os = NucleOS::new(4);
    os.dna_write_with_codec("notes.txt", b"kept since", 2, CodecKind::Ternary).unwrap();
    let mut header = os.archive_header();
    header.files.iter_mut().for_each(|file| (file.primer, file.rs_parity) = (None, None));
    let strands = os.pool.all_strands().into_iter().cloned().chain(header.to_strands().unwrap());
    let fasta: String = strands.enumerate().map(|(i, strand)| format!(">{i}\n{strand}\n")).collect();
    std::fs::write(dir.join("old.fasta"), fasta).unwrap();
    let out = nucle().arg("--json").arg("restore").arg(dir.join("old.fasta")).arg("--out").arg(dir.join("out")).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("does not say which primers each file has") && said.contains("first 64 primer pairs for 1 file(s)"), "{said}");
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(v["files"][0]["restored"], true);
}

/// An older header has no parity. With a strand of it lost, none of its files
/// came back.
#[test]
fn files_outside_a_gap_in_an_older_header_are_restored() {
    use nucle_vfs::syscall::{CodecKind, NucleOS};
    let dir = scratch("old_header_gap");
    let mut os = NucleOS::new(8);
    for i in 0..6u8 {
        os.dna_write_with_codec(&format!("file number {i}.txt"), &[b'a' + i; 40], 2, CodecKind::Hedges).unwrap();
    }
    let mut header = os.archive_header();
    header.files.iter_mut().for_each(|file| (file.primer, file.rs_parity) = (None, None));
    let of_header = header.to_strands().unwrap();
    let restore = |lost: usize| {
        let strands = of_header.iter().enumerate().filter(|(i, _)| *i != lost).map(|(_, strand)| strand).chain(os.pool.all_strands());
        let fasta: String = strands.enumerate().map(|(i, strand)| format!(">{i}\n{strand}\n")).collect();
        std::fs::write(dir.join("old.fasta"), fasta).unwrap();
        let out = nucle().arg("--json").arg("restore").arg(dir.join("old.fasta")).args(["--force", "--out"]).arg(dir.join("out")).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        (v, String::from_utf8_lossy(&out.stderr).to_string(), out.status.code())
    };
    // The third strand of sector one has bytes 40 to 59 of the table, where
    // the second file's entry begins.
    let (v, said, code) = restore(3);
    let names: Vec<&str> = v["files"].as_array().unwrap().iter().filter(|f| f["restored"] == true).map(|f| f["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["file number 0.txt", "file number 2.txt", "file number 3.txt", "file number 4.txt", "file number 5.txt"], "{said}");
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("found 9 of 10 strands") && said.contains("Bytes 40 to 59 of its file table are not known: 1 of its 6 files is not listed"), "{said}");
    assert!(v["header_gap"].as_str().unwrap().contains("Bytes 40 to 59"), "{v}");
    // Without the first, how many there are is not known either.
    let (v, said, code) = restore(1);
    assert!(v["files"].as_array().unwrap().len() == 5 && code == Some(1) && said.contains("some may be missing"), "{said}");
    let (v, _, code) = restore(usize::MAX);
    assert!(v["header_gap"].is_null() && v["files"].as_array().unwrap().len() == 6 && code == Some(0), "{v}");
}

/// Two archives in one tube, the second read once. Its files used to be
/// missing without a word.
#[test]
fn a_second_archive_read_once_is_restored_or_said_to_be_there() {
    use nucle_vfs::syscall::{CodecKind, NucleOS};
    let dir = scratch("two_archives");
    let mut os = NucleOS::new(4);
    os.dna_write_with_codec("first.txt", b"read three hundred times", 2, CodecKind::Ternary).unwrap();
    let first = os.strands_with_header().unwrap();
    let mut other = NucleOS::new(4);
    // Under the second primer pair, as an order for the same tube has it.
    other.dna_write_with_codec("spare", b"takes the first pair", 2, CodecKind::Ternary).unwrap();
    other.dna_write_with_codec("a name that takes another row.txt", "read once ".repeat(12).as_bytes(), 2, CodecKind::Ternary).unwrap();
    other.dna_delete("spare").unwrap();
    let second = other.strands_with_header().unwrap();
    let header = nucle_vfs::header::header_strands(&other.archive_header()).unwrap();
    let restore = |second: Vec<String>| {
        let reads = (0..300).flat_map(|_| first.iter().map(|strand| strand.to_string())).chain(second);
        let fasta: String = reads.enumerate().map(|(i, read)| format!(">{i}\n{read}\n")).collect();
        std::fs::write(dir.join("tube.fasta"), fasta).unwrap();
        let out = nucle().arg("--json").arg("restore").arg(dir.join("tube.fasta")).args(["--force", "--out"]).arg(dir.join("out")).output().unwrap();
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        (v, String::from_utf8_lossy(&out.stderr).to_string(), out.status.success())
    };
    let (v, said, right) = restore(second.iter().map(|strand| strand.to_string()).collect());
    let restored: Vec<(&str, bool)> = v["files"].as_array().unwrap().iter().map(|f| (f["name"].as_str().unwrap(), f["restored"] == true)).collect();
    assert_eq!(restored, [("first.txt", true), ("a name that takes another row.txt", true)], "{said}");
    assert!(right && !said.contains("Note"), "{said}");

    // Part of its header: its files are missing, and that is a failure.
    let (v, said, right) = restore(vec![header[0].to_string()]);
    assert!(!right, "{said}");
    assert_eq!(v["files"].as_array().unwrap().len(), 1);
    assert_eq!(v["header_problems"].as_array().unwrap().len(), 1, "{v}");
    assert!(said.contains("another archive header, whose files are not listed") && said.contains("incomplete: 1 of "), "{said}");

    // None of it: what is left over is mentioned, and all that is listed is
    // there.
    let strands: Vec<String> = second.iter().filter(|strand| !header.contains(strand)).map(|strand| strand.to_string()).collect();
    let count = strands.len();
    let (v, said, right) = restore(strands);
    assert!(right && said.contains(&format!("{count} reads carry primers that no listed file has: perhaps another archive")), "{said}");
    assert!(v["other_reads"].as_str().unwrap().contains("too few of its reads"), "{v}");
}

/// A file stored after the export whose header is there. Its strands were
/// mentioned with exit code 0, or, if they were three or fewer, not at all.
#[test]
fn a_file_that_the_header_does_not_list_is_a_failure() {
    let dir = scratch("unlisted");
    let run = |args: &[&str]| {
        let out = nucle().current_dir(&dir).args(["--pool-dir", "pool"]).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    for (size, parity) in [(5, "0"), (5, "2"), (300, "2")] {
        let _ = std::fs::remove_dir_all(dir.join("pool"));
        for name in ["one", "two", "last"] {
            if name == "last" {
                run(&["bootstrap", "export", "older.fasta", "--force"]);
            }
            std::fs::write(dir.join(name), name.repeat(size).split_at(size).0).unwrap();
            run(&["store", name, "-r", parity, "-c", "hedges"]);
        }
        run(&["bootstrap", "export", "newer.fasta", "--force"]);
        let records = |name: &str, kind: &str| -> Vec<String> {
            let text = std::fs::read_to_string(dir.join(name)).unwrap();
            text.split('>').filter(|record| record.contains(kind)).map(|record| format!(">{record}")).collect()
        };
        let (header, strands) = (records("older.fasta", " header"), records("newer.fasta", " data "));
        let of_last = records("newer.fasta", " data last ").len();
        for copies in [1, 7] {
            std::fs::write(dir.join("mix.fasta"), (0..copies).flat_map(|_| header.iter().chain(&strands).cloned()).collect::<String>()).unwrap();
            let (ok, json, said) = restore(&dir.join("mix.fasta"), &dir.join("out"), &["--force"]);
            assert!(["one", "two"].iter().all(|name| entry(&json, name)["restored"] == true), "{json}");
            assert!(!ok, "{of_last} strands, {copies} times: {said}");
            assert!(said.contains(&format!("{} reads carry primers that no listed file has", of_last * copies)) && said.contains("missing"), "{said}");
            assert_eq!(json["unlisted_files"], true);
            // With the header that lists it, nothing is over.
            let whole = records("newer.fasta", " ");
            std::fs::write(dir.join("all.fasta"), (0..copies).flat_map(|_| whole.clone()).collect::<String>()).unwrap();
            let (ok, json, said) = restore(&dir.join("all.fasta"), &dir.join("out"), &["--force"]);
            assert!(ok && json["unlisted_files"] == false && !said.contains("no listed file"), "{said}");
        }
    }
}

/// `restore` used to rebuild HEDGES files only.
#[test]
fn a_ternary_file_comes_back_from_reads_that_run_both_ways() {
    let dir = scratch("ternary");
    let payload = "told apart by the numbers its strands start with";
    let fastq = reads(&sheet(&dir, "Ternary", payload));
    // Every other read from the opposite strand, all with adapters on.
    let turned: Vec<String> = fastq
        .lines()
        .enumerate()
        .map(|(i, line)| match (i % 4, i % 8) {
            (1, 1) => format!("AATGATACGGCGACC{line}ATCTCGTATGCCG"),
            (1, _) => {
                let other: String = line.chars().rev().map(|c| match c { 'A' => 'T', 'T' => 'A', 'C' => 'G', _ => 'C' }).collect();
                format!("AATGATACGGCGACC{other}ATCTCGTATGCCG")
            }
            (3, _) => format!("{line}{}", "I".repeat(28)),
            _ => line.to_string(),
        })
        .collect();
    std::fs::write(dir.join("reads.fastq"), turned.join("\n")).unwrap();
    for flank in [&["--flank", PAIR][..], &[]] {
        let to = dir.join(format!("restored{}", flank.len()));
        let out = nucle().arg("restore").arg(dir.join("reads.fastq")).args(flank).arg("--out").arg(&to).output().unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert_eq!(std::fs::read_to_string(to.join("lab").join("notes.txt")).unwrap(), payload);
        let out = nucle().args(["bootstrap", "inspect"]).arg(dir.join("reads.fastq")).args(flank).output().unwrap();
        assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("lab/notes.txt"), "{}", String::from_utf8_lossy(&out.stderr));
    }
}

/// The strands of a pool that holds each of `names`, stored from the
/// directory `work`, with its name as its content.
fn exported(dir: &Path, names: &[&str]) -> PathBuf {
    let work = dir.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let run = |args: &[&str]| {
        let out = nucle().current_dir(&work).args(["--pool-dir", "../pool"]).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    for name in names {
        std::fs::write(work.join(name), name).unwrap();
        run(&["store", name, "-c", "hedges", "-r", "2"]);
    }
    run(&["bootstrap", "export", "../pool.fasta"]);
    dir.join("pool.fasta")
}

fn restore(strands: &Path, out: &Path, more: &[&str]) -> (bool, serde_json::Value, String) {
    let done = nucle().args(["--json", "restore"]).arg(strands).arg("--out").arg(out).args(more).output().unwrap();
    let json = serde_json::from_slice(&done.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&done.stderr)));
    (done.status.success(), json, String::from_utf8_lossy(&done.stderr).to_string())
}

fn entry<'a>(json: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    json["files"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap_or_else(|| panic!("no {name}: {json}"))
}

/// `store ../data/report.bin` kept that name, `restore` rebuilt the file and
/// refused to write it, and there was no other way to its bytes. A rebuilt file
/// is written whatever its name is, and inside the directory.
#[test]
fn a_rebuilt_file_is_written_inside_the_directory_whatever_its_name() {
    use nucle_vfs::syscall::{CodecKind, NucleOS};
    let dir = scratch("odd_names");
    let names = [
        "../data/report.bin", "../../up.txt", "a/../../b.txt", "/abs.txt", "//server/x.txt", "C:\\data\\abs.txt", "C:rel.txt", "..\\win.txt", "..", "../..", ".", "", "/", "a/", "./dot.txt",
        "a//b.txt", "report.bin", "_up/data/report.bin", "nul\0byte.txt", "plain.txt",
    ];
    let mut os = NucleOS::new(names.len());
    for i in 0..names.len() {
        os.dna_write_with_codec(&format!("{i:02}"), format!("content {i}").as_bytes(), 2, CodecKind::Hedges).unwrap();
    }
    // Under names that no command gives a file any more.
    let mut header = os.archive_header();
    header.files.iter_mut().zip(names).for_each(|(file, name)| file.name = name.to_string());
    let strands = nucle_vfs::header::header_strands(&header).unwrap().into_iter().chain(os.pool.all_strands().into_iter().cloned());
    let fasta: String = strands.enumerate().map(|(i, strand)| format!(">{i}\n{strand}\n")).collect();
    std::fs::write(dir.join("odd.fasta"), fasta).unwrap();
    let out = dir.join("one").join("two").join("restored");
    for more in [&[][..], &["--force"]] {
        let (ok, json, said) = restore(&dir.join("odd.fasta"), &out, more);
        assert!(ok, "{more:?}: {json}{said}");
        for (i, name) in names.iter().enumerate() {
            let path = PathBuf::from(entry(&json, name)["path"].as_str().unwrap());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("content {i}"), "{name:?} at {}", path.display());
            assert!(path.canonicalize().unwrap().starts_with(out.canonicalize().unwrap()), "{name:?} at {}", path.display());
        }
        assert_eq!(files_under(&dir.join("one")).len(), names.len(), "{:?}", files_under(&dir.join("one")));
        // It says which have another name than in the archive.
        assert!(said.contains("'../data/report.bin' as '_up/data/report.bin") && said.contains("'/abs.txt' as '_root/abs.txt'") && !said.contains("plain.txt"), "{said}");
    }
}

/// A file of the user's with a stored file's name was written over.
#[test]
fn restore_leaves_files_that_are_there_unless_told_to_replace_them() {
    let dir = scratch("exists");
    let strands = exported(&dir, &["a.txt", "b.txt"]);
    let out = dir.join("restored");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("a.txt"), "mine").unwrap();
    let (ok, json, _) = restore(&strands, &out, &[]);
    assert!(!ok);
    assert!(entry(&json, "a.txt")["problem"].as_str().unwrap().contains("--force"), "{json}");
    assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "mine");
    assert_eq!(std::fs::read_to_string(out.join("b.txt")).unwrap(), "b.txt");
    let (ok, json, _) = restore(&strands, &out, &["--force"]);
    assert!(ok, "{json}");
    assert_eq!(std::fs::read_to_string(out.join("a.txt")).unwrap(), "a.txt");
}

/// [`exported`] for names that no file here may be able to have: each file is
/// stored under one that it can, and renamed in the pool.
fn exported_as(dir: &Path, names: &[&str]) -> PathBuf {
    let run = |args: &[&str]| {
        let out = nucle().current_dir(dir).args(["--pool-dir", "pool"]).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    for name in names {
        std::fs::write(dir.join("stored"), name).unwrap();
        run(&["store", "stored", "-c", "hedges", "-r", "2"]);
        run(&["rename", "stored", name]);
    }
    run(&["bootstrap", "export", "pool.fasta"]);
    dir.join("pool.fasta")
}

/// The files under `dir`, whatever their names.
fn files_under(dir: &Path) -> Vec<PathBuf> {
    let entries: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path()).collect();
    entries.into_iter().flat_map(|path| if path.is_dir() { files_under(&path) } else { vec![path] }).collect()
}

/// Windows takes `case.txt`, `CASE.TXT` and `case.txt.` for one file, has none
/// called `NUL` or `q?.txt`, and hides what is written to `ab:cd`. With --force
/// the second of two such names was written over the first and both were
/// reported, and without it the second was not written at all.
#[test]
fn every_restored_file_has_a_file_of_its_own() {
    let dir = scratch("own");
    let names = [
        "case.txt", "CASE.TXT", "Case.txt.", "dot.txt", "dot.txt.", "dot.txt ", "f", "F/inner.txt", "F/other.txt", "D/x.txt", "d", "NUL", "con.txt", "ab:cd", "ab:x", "q?.txt", "...",
        "caf\u{e9}.txt", "cafe\u{301}.txt", "CAF\u{c9}.TXT",
        // What a file is called while `t.txt` is written.
        "T.txt.tmp", "t.txt",
    ];
    let strands = exported_as(&dir, &names);
    let out = dir.join("restored");
    let all_there = |more: &[&str]| {
        let (ok, json, said) = restore(&strands, &out, more);
        assert!(ok, "{more:?}: {json}{said}");
        for name in names {
            let path = entry(&json, name)["path"].as_str().unwrap().to_string();
            assert!(std::fs::read(&path).unwrap() == name.as_bytes(), "{more:?}: '{name}' is not what '{path}' holds: {json}");
        }
        let there = files_under(&out);
        assert_eq!(there.len(), names.len(), "{more:?}: {there:?}");
    };
    all_there(&[]);
    // What was there before is replaced, and nothing that this command wrote.
    all_there(&["--force"]);
    let (ok, json, _) = restore(&strands, &out, &[]);
    assert!(!ok && names.iter().all(|name| entry(&json, name)["problem"].as_str().unwrap().contains("--force")), "{json}");
    std::fs::remove_dir_all(&out).unwrap();
    all_there(&["--force"]);
}

/// A name of a pool is not a way out of the directory, whatever this system
/// makes of it.
#[test]
fn a_file_of_the_users_is_not_replaced_under_another_spelling() {
    let dir = scratch("spelling");
    let strands = exported_as(&dir, &["Notes.txt"]);
    let out = dir.join("restored");
    std::fs::create_dir_all(&out).unwrap();
    std::fs::write(out.join("notes.TXT"), "mine").unwrap();
    let (ok, json, _) = restore(&strands, &out, &[]);
    assert_eq!(std::fs::read(out.join("notes.TXT")).unwrap(), b"mine");
    // One file where the disk takes the two names for one, or both.
    assert_eq!(files_under(&out).len(), if ok { 2 } else { 1 }, "{json}");
}

/// A file is written under another name first. That was `<name>.tmp`, whoever's
/// file that was, and it was gone afterwards.
#[test]
fn a_file_beside_the_one_that_is_written_stays() {
    let dir = scratch("beside");
    std::fs::write(dir.join("a.txt"), "alpha").unwrap();
    let program = "pool   hot: DnaPool { codec: Ternary, redundancy: 4x, profile: Illumina }\n";
    for name in ["out", "p.nsl", "batch.json", "nucle.lock"] {
        std::fs::write(dir.join(name), program).unwrap();
        std::fs::write(dir.join(format!("{name}.tmp")), format!("mine, beside {name}")).unwrap();
    }
    std::fs::write(dir.join("s.nsl"), format!("{program}store \"a.txt\" into hot\n")).unwrap();
    let run = |args: &[&str]| {
        let out = nucle().current_dir(&dir).args(["--pool-dir", "pool"]).args(args).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    run(&["store", "a.txt"]);
    run(&["retrieve", "a.txt", "-o", "out", "--force"]);
    assert_eq!(std::fs::read(dir.join("out")).unwrap(), b"alpha");
    for output in ["encode a.txt -o out --force", "bootstrap export out --force", "doc s.nsl --output out --force", "fmt p.nsl --write", "fmt p.nsl --write --json"] {
        std::fs::write(dir.join("p.nsl"), program).unwrap();
        run(&output.split(' ').collect::<Vec<_>>());
    }
    run(&["hardware", "export", "s.nsl", "--confirm", "--force", "-o", "batch.json"]);
    std::fs::remove_file(dir.join("nucle.lock")).unwrap();
    run(&["package", "lock"]);
    for name in ["out", "p.nsl", "batch.json", "nucle.lock"] {
        let beside = std::fs::read_to_string(dir.join(format!("{name}.tmp")));
        assert_eq!(beside.ok(), Some(format!("mine, beside {name}")));
    }
    // An image keeps files of its own beside it, so it is not started where
    // another file has the name of one.
    for suffix in ["tmp", "previous", "previous.tmp", "damaged"] {
        let (image, theirs) = (format!("{suffix}.img"), dir.join(format!("{suffix}.img.{suffix}")));
        std::fs::write(&theirs, "mine").unwrap();
        let create = ["block", "create", &image, "--backend", "synthesis-array", "--block-size", "16", "--capacity-blocks", "4"];
        let out = nucle().current_dir(&dir).args(create).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && said.contains(&format!("{suffix}.img.{suffix}' already exists")), "{suffix}: {said}");
        assert_eq!(std::fs::read(&theirs).unwrap(), b"mine", "{suffix}");
        assert!(!dir.join(&image).exists());
    }
}
