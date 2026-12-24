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

/// A file whose Fountain strands are past Twist's limits. The parity over
/// droplets has whatever bases it comes out with, and one file in 15,000 this
/// small has a strand of 66% G and C.
const HARD_FOR_TWIST: &[u8] = b"count 34305\n";
/// The same with six C in a row, which IDT names.
const HARD_FOR_IDT: &[u8] = b"count 122\n";

#[test]
fn strands_no_vendor_can_make_well_are_refused_by_name() {
    let dir = scratch("hard");
    for (vendor, sheet, file, strand, reason) in [
        ("twist", "order.fasta", HARD_FOR_TWIST, "cold_data.bin_p3", "66% GC, outside"),
        ("idt", "order.csv", HARD_FOR_IDT, "cold_data.bin_p5", "6 C in a row"),
    ] {
        let out = order(&dir, "Fountain", file, &["--vendor", vendor, "--out", sheet]);
        assert!(!out.status.success(), "{vendor} took it");
        let why = text(&out.stderr);
        assert!(why.contains(strand) && why.contains(reason), "{why}");
        assert!(why.contains("--allow-difficult") && why.contains("The parity of cold/data.bin is the cause"), "{why}");
        assert!(!dir.join(sheet).exists());
    }
}

/// What the refusal says to do works: the change to the program, and the
/// command for a file the program has stored.
#[test]
fn a_fountain_file_past_the_limits_can_be_ordered_as_the_refusal_says() {
    let dir = scratch("fountain");
    let refused = order(&dir, "Fountain", HARD_FOR_IDT, &["--vendor", "idt", "--out", "order.csv"]);
    let command = "nucle migrate cold/data.bin --codec yin-yang-screened";
    let why = text(&refused.stderr);
    assert!(why.contains("Give `pool cold` in the program `codec: YinYang`") && why.contains(command), "{why}");
    let run = |args: &[&str]| {
        let out = nucle().args(args).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        text(&out.stderr)
    };

    // The pool the commands after it take when none is named.
    run(&["--pool-dir", ".nucleos", "run", "p.nsl"]);
    assert!(run(&["bootstrap", "export", "strands.fasta"]).contains(command));
    run(&command.split(' ').skip(1).collect::<Vec<_>>());
    assert!(!run(&["bootstrap", "export", "strands.fasta", "--force"]).contains("past what"));
    run(&["restore", "strands.fasta", "--out", "back"]);
    assert_eq!(std::fs::read(dir.join("back/cold/data.bin")).unwrap(), HARD_FOR_IDT);

    let changed = order(&dir, "YinYang", HARD_FOR_IDT, &["--vendor", "idt", "--out", "order.csv"]);
    assert!(changed.status.success(), "{}", text(&changed.stderr));
}

/// Yin-Yang writes a file of zeros as ATATAT... from end to end and one of
/// 0xFF in runs of C, and the parity of a ternary file has any bases. No
/// vendor took such an order. They are ordered in the screened form of the
/// codec, which the command, the sheet's header and `restore` name.
#[test]
fn yin_yang_and_ternary_pools_are_ordered_in_strands_a_vendor_can_make() {
    let dir = scratch("screened");
    let table: String = (0..200).map(|i| format!("{i},S{:04},ok\n", i * 7 % 999)).collect();
    for (codec, ordered_in) in [("YinYang", "yin-yang-screened"), ("Ternary", "ternary-screened"), ("YinYangScreened", "yin-yang-screened"), ("TernaryScreened", "ternary-screened")] {
        for data in [vec![0; 1_200], vec![0xFF; 1_200], table.clone().into_bytes()] {
            for (vendor, sheet) in [("twist", "order.fasta"), ("idt", "order.csv")] {
                let out = order(&dir, codec, &data, &["--vendor", vendor, "--out", sheet, "--force"]);
                assert!(out.status.success(), "{codec}: {}", text(&out.stderr));
                assert!(!text(&out.stderr).contains("limits") && !text(&out.stderr).contains("in a row"), "{codec}: {}", text(&out.stderr));
                assert!(text(&out.stdout).contains(&format!("({} bytes, {ordered_in})", data.len())), "{}", text(&out.stdout));
            }
            let back = nucle().args(["--json", "restore", "order.csv", "--out", "back"]).current_dir(&dir).output().unwrap();
            assert!(back.status.success() && text(&back.stdout).contains(ordered_in), "{codec}: {}", text(&back.stderr));
            assert!(std::fs::read(dir.join("back/cold/data.bin")).unwrap() == data, "{codec}");
            std::fs::remove_dir_all(dir.join("back")).unwrap();
        }
    }
}

#[test]
fn an_order_past_the_limits_says_so_on_the_sheet() {
    let dir = scratch("allowed");
    let out = order(&dir, "Fountain", HARD_FOR_TWIST, &["--vendor", "twist", "--allow-difficult", "--out", "order.fasta"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(text(&out.stderr).contains("past Twist's limits"), "{}", text(&out.stderr));
    let sheet = std::fs::read_to_string(dir.join("order.fasta")).unwrap();
    let names: Vec<&str> = sheet.lines().filter_map(|l| l.strip_prefix('>')).collect();
    assert!(names.contains(&"cold_data.bin_p3_over-limits"), "{names:?}");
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
            let out = order(&dir, codec, &data, &["--vendor", "twist", "--out", "order.fasta", "--force"]);
            assert!(out.status.success(), "{codec}: {}", text(&out.stderr));
        }
    }
}

/// About one strand in 10 million is outside 40 to 60% GC, or has five of one
/// base in a row, in all 16 ways it can be written. It was written in one of
/// them without a word. The second strand of this file is one.
#[test]
fn a_strand_no_way_to_write_is_good_is_named() {
    let dir = scratch("no_way");
    let second = [
        71, 126, 59, 176, 61, 105, 216, 66, 26, 52, 160, 68, 189, 133, 123, 243, 137, 19, 227, 121, 128, 182, 77, 109, 255, 85, 200, 180, 121, 88, 239, 182, 109, 149,
    ];
    let data = [&[0; 30][..], &second].concat();
    let out = order(&dir, "YinYang", &data, &["--vendor", "idt", "--out", "order.csv"]);
    let said = text(&out.stderr);
    assert!(out.status.success() && said.contains("1 of ") && said.contains("expect fewer reads of them: cold_data.bin_d1"), "{said}");

    let run = |args: &[&str]| {
        let out = nucle().args(["--pool-dir", "pool"]).args(args).current_dir(&dir).output().unwrap();
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        text(&out.stderr)
    };
    let note = "1 strand(s) of 'data.bin' are outside 40-60% GC";
    let said = run(&["store", "data.bin", "--codec", "yin-yang-screened"]);
    assert!(said.contains(note) && said.contains("in the nearest: d1."), "{said}");
    run(&["retrieve", "data.bin", "--output", "back.bin"]);
    assert_eq!(std::fs::read(dir.join("back.bin")).unwrap(), data);
    // Under other primers and in another codec it is a strand like any other.
    assert!(!run(&["migrate", "data.bin", "--codec", "ternary-screened"]).contains("strand(s) of"));
}

/// No vendor gives a number for hairpins, so the 20 bases looked for are our
/// own figure: such oligos are named and ordered.
#[test]
fn an_oligo_that_folds_back_on_itself_is_named_but_ordered() {
    let dir = scratch("hairpin");
    // Ternary writes these as a strand with ATGAGACGACGCAGATGACGAGTA, a loop,
    // and the reverse complement.
    let data = [
        92, 87, 202, 23, 217, 200, 44, 144, 85, 134, 223, 44, 159, 71, 126, 230, 209, 57, 122, 21, 162, 232, 181, 104, 82, 200, 26, 161, 192, 55, 38, 61, 100, 237, 254, 131,
        244, 161, 47, 166, 136, 32, 167, 54, 87, 63, 247, 226, 160, 136, 83, 47, 193, 39, 115, 36, 247, 46, 188, 134,
    ];
    let out = order(&dir, "Ternary", &data, &["--vendor", "twist", "--out", "order.fasta"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let said = text(&out.stderr);
    assert!(said.contains("pair with themselves") && said.contains("cold_data.bin_d1"), "{said}");
    let sheet = std::fs::read_to_string(dir.join("order.fasta")).unwrap();
    assert!(!sheet.contains("over-limits"));
}

/// Twist's product sheet takes pools from 2 sequences, so a small sheet is an
/// order like any other.
#[test]
fn a_small_order_is_not_questioned() {
    let dir = scratch("small");
    let out = order(&dir, "Hedges", b"a small file", &["--vendor", "twist", "--out", "order.fasta"]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stderr), "");
}
