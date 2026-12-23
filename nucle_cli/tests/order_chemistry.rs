//! `nucle hardware order` against what a vendor can make: every oligo as it
//! will be synthesized, primers and flanks included.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn nucle() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_chemistry_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn order(dir: &Path, codec: &str, data: &[u8], more: &[&str]) -> Output {
    std::fs::write(dir.join("data.bin"), data).unwrap();
    std::fs::write(dir.join("p.nsl"), format!("pool cold: DnaPool {{ codec: {codec}, redundancy: 3x, profile: Twist }}\nstore \"data.bin\" into cold\n")).unwrap();
    nucle().args(["hardware", "order", "p.nsl"]).args(more).current_dir(dir).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Yin-Yang writes a file of zeros as ATATAT... from end to end.
#[test]
fn strands_no_vendor_can_make_well_are_refused_by_name() {
    let dir = scratch("zeros");
    for (vendor, sheet) in [("twist", "order.fasta"), ("idt", "order.csv")] {
        let out = order(&dir, "YinYang", &[0; 400], &["--vendor", vendor, "--out", sheet]);
        assert!(!out.status.success(), "{vendor} took it");
        let why = text(&out.stderr);
        assert!(why.contains("cold_data.bin_d3") && why.contains("GC") && why.contains("pairs with itself"), "{why}");
        assert!(why.contains("--allow-difficult"), "{why}");
        assert!(!dir.join(sheet).exists());
    }
    let ones = order(&dir, "YinYang", &[0xFF; 400], &["--vendor", "twist", "--out", "ones.fasta"]);
    assert!(!ones.status.success());
    assert!(text(&ones.stderr).contains("in a row"), "{}", text(&ones.stderr));
}

#[test]
fn an_order_past_the_limits_says_so_on_the_sheet() {
    let dir = scratch("allowed");
    let out = order(&dir, "YinYang", &[0; 400], &["--vendor", "twist", "--allow-difficult", "--out", "order.fasta"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("past Twist's limits"), "{}", text(&out.stderr));
    let sheet = std::fs::read_to_string(dir.join("order.fasta")).unwrap();
    let names: Vec<&str> = sheet.lines().filter_map(|l| l.strip_prefix('>')).collect();
    assert!(names.contains(&"cold_data.bin_d3_over-limits"), "{names:?}");
    assert!(names.contains(&"header_0"), "a strand within the limits keeps its name: {names:?}");
    // The sheet still says what it holds.
    let header = nucle().args(["--json", "bootstrap", "inspect", "order.fasta"]).current_dir(&dir).output().unwrap();
    assert!(text(&header.stdout).contains("cold/data.bin"));
}

#[test]
fn ordinary_files_pass_in_the_codecs_that_whiten_or_screen() {
    let dir = scratch("ordinary");
    for data in [vec![0; 400], b"id,value\n1,42\n2,43\n3,44\n".repeat(16)] {
        for codec in ["Ternary", "Hedges", "Fountain"] {
            let out = order(&dir, codec, &data, &["--vendor", "twist", "--out", "order.fasta"]);
            assert!(out.status.success(), "{codec}: {}", text(&out.stderr));
        }
    }
}
