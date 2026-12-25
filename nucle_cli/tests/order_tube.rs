//! Sheets for a tube that already holds DNA: the files of all of them must
//! come back from the mixture.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PAIR: &str = "ACGTCAGTGCATGACTGACT,TGCATCAGTCAGACTGCATG";

fn nucle() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_tube_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Orders `files` for the pool `tube` into `sheet`, with `more` arguments.
fn order(dir: &Path, files: &[&str], sheet: &str, more: &[&str]) -> Output {
    let mut program = "pool tube: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\n".to_string();
    for file in files {
        std::fs::write(dir.join(file), content(file)).unwrap();
        program.push_str(&format!("store \"{file}\" into tube\n"));
    }
    std::fs::write(dir.join("p.nsl"), program).unwrap();
    let vendor = if sheet.ends_with(".csv") { "idt" } else { "twist" };
    nucle().arg("--json").args(["hardware", "order", "p.nsl", "--vendor", vendor, "--out", sheet]).args(more).current_dir(dir).output().unwrap()
}

fn content(file: &str) -> String {
    format!("{file}: sample,yield\n1,42\n2,43\n")
}

fn json(out: &Output) -> serde_json::Value {
    assert!(out.status.success(), "{}{}", text(&out.stdout), text(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap()
}

/// The files `nucle restore` gives back from every strand of `sheets`,
/// mixed.
fn restored(dir: &Path, sheets: &[&str]) -> Vec<String> {
    let mixture: String = sheets.iter().map(|s| read(dir.join(s))).collect();
    std::fs::write(dir.join("mixture.fasta"), mixture).unwrap();
    let out = json(&nucle().args(["--json", "restore", "mixture.fasta", "--out", "restored"]).current_dir(dir).output().unwrap());
    let mut names: Vec<String> = Vec::new();
    for file in out["files"].as_array().unwrap() {
        let name = file["name"].as_str().unwrap();
        assert_eq!(read(dir.join("restored").join(name)), content(name.rsplit_once('/').unwrap().1));
        names.push(name.to_string());
    }
    names.sort();
    names
}

/// Two orders for one tube used to start from the same primer pair, and
/// their headers could not be told apart either.
#[test]
fn two_sheets_mixed_in_one_tube_both_come_back() {
    let dir = scratch("two");
    json(&order(&dir, &["run1.csv"], "monday.fasta", &[]));
    let v = json(&order(&dir, &["run2.csv", "run3.csv"], "tuesday.fasta", &["--in-tube", "monday.fasta"]));
    assert_eq!(v["primers"].as_array().unwrap().iter().map(|p| p["pair"].as_str().unwrap()).collect::<Vec<_>>(), ["P0001", "P0002"]);
    json(&order(&dir, &["run4.csv"], "wednesday.fasta", &["--in-tube", "monday.fasta", "--in-tube", "tuesday.fasta"]));
    assert_eq!(
        restored(&dir, &["monday.fasta", "tuesday.fasta", "wednesday.fasta"]),
        ["tube/run1.csv", "tube/run2.csv", "tube/run3.csv", "tube/run4.csv"]
    );
}

#[test]
fn a_flanked_sheet_and_a_csv_are_read_for_their_primers_too() {
    let dir = scratch("formats");
    json(&order(&dir, &["run1.csv"], "monday.fasta", &["--flank", PAIR]));
    let v = json(&order(&dir, &["run2.csv"], "tuesday.csv", &["--in-tube", "monday.fasta", "--flank", PAIR]));
    assert_eq!(v["primers"][0]["pair"], "P0001");
    let v = json(&order(&dir, &["run3.csv"], "wednesday.fasta", &["--in-tube", "tuesday.csv", "--in-tube", "monday.fasta"]));
    assert_eq!(v["primers"][0]["pair"], "P0002");
}

#[test]
fn a_pool_directory_can_be_what_the_tube_holds() {
    let dir = scratch("pool");
    for file in ["old1.txt", "old2.txt"] {
        std::fs::write(dir.join(file), file).unwrap();
        assert!(nucle().args(["--pool-dir", "stock", "store", file]).current_dir(&dir).output().unwrap().status.success());
    }
    // A deleted file's strands may still be in the tube.
    assert!(nucle().args(["--pool-dir", "stock", "delete", "old2.txt", "--confirm"]).current_dir(&dir).output().unwrap().status.success());
    let v = json(&order(&dir, &["run1.csv"], "order.fasta", &["--in-tube", "stock"]));
    assert_eq!(v["primers"][0]["pair"], "P0002");

    // Encryption is of the directory. The same tube gets the same sheet, and
    // without the passphrase none.
    assert!(nucle().args(["--pool-dir", "stock", "--pool-key", "open sesame", "encrypt-pool"]).current_dir(&dir).output().unwrap().status.success());
    for wrong in [&[][..], &["--pool-key", "open sesam"]] {
        let refused = order(&dir, &["run1.csv"], "locked.fasta", &[&["--in-tube", "stock"], wrong].concat());
        assert!(!refused.status.success() && text(&refused.stderr).contains("stock"), "{}", text(&refused.stderr));
        assert!(!dir.join("locked.fasta").exists());
    }
    json(&order(&dir, &["run1.csv"], "opened.fasta", &["--in-tube", "stock", "--pool-key", "open sesame"]));
    assert_eq!(read(dir.join("opened.fasta")), read(dir.join("order.fasta")));
}

#[test]
fn a_primer_number_to_start_from_must_be_free() {
    let dir = scratch("first");
    json(&order(&dir, &["run1.csv", "run2.csv"], "monday.fasta", &[]));
    let v = json(&order(&dir, &["run3.csv"], "ten.fasta", &["--first-primer", "10"]));
    assert_eq!(v["primers"][0]["pair"], "P0010");
    let taken = order(&dir, &["run3.csv"], "taken.fasta", &["--first-primer", "1", "--in-tube", "monday.fasta"]);
    assert!(!taken.status.success());
    assert!(text(&taken.stderr).contains("P0001") && text(&taken.stderr).contains("monday.fasta"), "{}", text(&taken.stderr));
    assert!(!dir.join("taken.fasta").exists());
}

#[test]
fn a_name_the_tube_already_holds_is_refused() {
    let dir = scratch("name");
    json(&order(&dir, &["run1.csv"], "monday.fasta", &[]));
    let again = order(&dir, &["run1.csv"], "again.fasta", &["--in-tube", "monday.fasta"]);
    assert!(!again.status.success());
    assert!(text(&again.stderr).contains("already holds a file called 'tube/run1.csv'"), "{}", text(&again.stderr));
    // Nor is the record of what is in the tube written over.
    let over = order(&dir, &["run2.csv"], "monday.fasta", &["--in-tube", "monday.fasta"]);
    assert!(!over.status.success());
    assert!(read(dir.join("monday.fasta")).contains("run1.csv"));
}

/// The text output names the pair of each file, both primers written out.
#[test]
fn a_sheet_says_which_primers_it_uses() {
    let dir = scratch("says");
    let v = json(&order(&dir, &["run1.csv"], "order.fasta", &[]));
    let primer = &v["primers"][0];
    assert_eq!((primer["file"].as_str(), primer["pair"].as_str()), (Some("tube/run1.csv"), Some("P0000")));
    let forward = primer["forward"].as_str().unwrap();
    let strands = read(dir.join("order.fasta"));
    assert!(strands.lines().any(|l| l.starts_with(forward)));
    let out = nucle().args(["hardware", "order", "p.nsl", "--vendor", "twist", "--out", "again.fasta"]).current_dir(&dir).output().unwrap();
    assert!(text(&out.stdout).contains(forward), "{}", text(&out.stdout));
}

/// `nucle restore` rebuilt HEDGES files only, and the command said so of the
/// others. What it still says is what a lost strand would cost.
#[test]
fn a_yin_yang_file_is_rebuilt_from_its_sheet() {
    let dir = scratch("codec");
    std::fs::write(dir.join("a.txt"), "ordered by the pool directory").unwrap();
    std::fs::write(dir.join("b.txt"), "ordered by itself").unwrap();
    std::fs::write(
        dir.join("p.nsl"),
        "pool y: DnaPool { codec: YinYang, redundancy: 3x, profile: Twist }\n\
         pool h: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\n\
         pool t: DnaPool { codec: Ternary, redundancy: 3x, profile: Twist }\n\
         store \"a.txt\" into y\nstore \"b.txt\" into h\nstore \"b.txt\" into t\n",
    )
    .unwrap();
    let out = nucle().args(["hardware", "order", "p.nsl", "--vendor", "twist", "--out", "order.fasta"]).current_dir(&dir).output().unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(!text(&out.stderr).contains("cannot rebuild"), "{}", text(&out.stderr));
    json(&nucle().args(["--json", "restore", "order.fasta", "--out", "restored"]).current_dir(&dir).output().unwrap());
    assert_eq!(read(dir.join("restored/y/a.txt")), "ordered by the pool directory");
    // Each file fits in one strand. Ternary parity over one is the same
    // strand three times; Yin-Yang strands had no number on the sheet either.
    assert!(text(&out.stderr).contains("Note: t_b.txt_p2, t_b.txt_p3 have the same sequence"), "{}", text(&out.stderr));
}

/// An IDT sheet is a table, and says what it holds like any other.
#[test]
fn a_csv_sheet_can_be_inspected_and_restored() {
    let dir = scratch("csv");
    json(&order(&dir, &["run1.csv"], "order.csv", &[]));
    let header = json(&nucle().args(["--json", "bootstrap", "inspect", "order.csv"]).current_dir(&dir).output().unwrap());
    assert_eq!(header["files"][0]["name"], "tube/run1.csv");
    json(&nucle().args(["--json", "restore", "order.csv", "--out", "restored"]).current_dir(&dir).output().unwrap());
    assert_eq!(read(dir.join("restored").join("tube").join("run1.csv")), content("run1.csv"));
}

/// Whatever the codec, a sheet's data strands under the pair the command
/// names give the file back, in any order.
#[test]
fn every_codec_reads_back_from_its_sheet() {
    use nucle_codec::base::{DnaCodec, DnaStrand, StrandCollection};
    use nucle_index::primer::PrimerPair;
    let dir = scratch("codecs");
    let data = "a line of an archive that fills a few strands\n".repeat(12);
    std::fs::write(dir.join("a.txt"), &data).unwrap();
    let codecs: [(&str, Box<dyn DnaCodec>); 4] = [
        ("Ternary", Box::new(nucle_codec::screened::ScreenedTernary::default())),
        ("YinYang", Box::new(nucle_codec::screened::ScreenedYinYang::default())),
        ("Hedges", Box::new(nucle_codec::hedges::HedgesCodec::new(Default::default()))),
        ("Fountain", Box::new(nucle_codec::fountain::FountainCodec::new(Default::default()))),
    ];
    for (name, codec) in codecs {
        std::fs::write(dir.join("p.nsl"), format!("pool p: DnaPool {{ codec: {name}, redundancy: 3x, profile: Twist }}\nstore \"a.txt\" into p\n")).unwrap();
        for (flank, sheet) in [(None, "plain.fasta"), (Some(PAIR), "flanked.fasta")] {
            let mut command = nucle();
            command.args(["--json", "hardware", "order", "p.nsl", "--vendor", "twist", "--first-primer", "3", "--out", sheet, "--force"]).current_dir(&dir);
            let v = json(&command.args(flank.map_or(vec![], |pair| vec!["--flank", pair])).output().unwrap());
            let strand = |s: &str| DnaStrand::from_str(s).unwrap();
            let primer = |role: &str| strand(v["primers"][0][role].as_str().unwrap());
            let pair = PrimerPair::new("file", primer("forward"), primer("reverse"));
            let text = read(dir.join(sheet));
            let lines: Vec<&str> = text.lines().collect();
            let cut = if flank.is_some() { 20 } else { 0 };
            let data_strands = lines.chunks(2).filter(|oligo| oligo[0].starts_with(">p_a.txt_d")).map(|oligo| &oligo[1][cut..oligo[1].len() - cut]);
            let mut strands: Vec<DnaStrand> = data_strands.map(|s| pair.untag_strand(&strand(s)).unwrap()).collect();
            strands.reverse();
            let decoded = codec.decode(&StrandCollection::from_strands(strands, data.len())).unwrap();
            assert_eq!(String::from_utf8(decoded).unwrap(), data, "{name} {sheet}");
        }
    }
}

/// The strands of `sheet` without the ones `leave_out` picks by name.
fn without(sheet: &str, leave_out: impl Fn(&str) -> bool) -> String {
    let lines: Vec<&str> = sheet.lines().collect();
    lines.chunks(2).filter(|oligo| !leave_out(&oligo[0][1..])).map(|oligo| format!("{}\n{}\n", oligo[0], oligo[1])).collect()
}

/// A sheet whose header rows were cut says which primers are taken and not
/// how its header is written, so the next header could not be kept apart.
/// The header has 8 strands and can lose 3.
#[test]
fn a_sheet_without_its_header_is_refused_as_what_a_tube_holds() {
    let dir = scratch("headerless");
    json(&order(&dir, &["run1.csv", "run2.csv"], "monday.fasta", &[]));
    let monday = read(dir.join("monday.fasta"));
    std::fs::write(dir.join("three.fasta"), without(&monday, |name| ["header_1", "header_4", "header_6"].contains(&name))).unwrap();
    json(&order(&dir, &["run3.csv"], "tuesday.fasta", &["--in-tube", "three.fasta"]));
    std::fs::remove_file(dir.join("tuesday.fasta")).unwrap();
    for (cut, names) in [("all.fasta", vec!["header_"]), ("four.fasta", vec!["header_0", "header_1", "header_4", "header_6"])] {
        std::fs::write(dir.join(cut), without(&monday, |name| names.iter().any(|n| name.starts_with(n)))).unwrap();
        let out = order(&dir, &["run3.csv"], "tuesday.fasta", &["--in-tube", cut]);
        assert!(!out.status.success(), "{cut}");
        let why = text(&out.stderr);
        assert!(why.contains(cut) && why.contains("archive header") && why.contains("--first-primer 2"), "{why}");
        assert!(!dir.join("tuesday.fasta").exists());
    }
    // One whole sheet does not hide another without a header beside it.
    json(&order(&dir, &["run3.csv"], "tuesday.fasta", &["--in-tube", "monday.fasta"]));
    let both = monday + &without(&read(dir.join("tuesday.fasta")), |name| name.starts_with("header_"));
    std::fs::write(dir.join("both.fasta"), both).unwrap();
    let v = json(&order(&dir, &["run4.csv"], "wednesday.fasta", &["--in-tube", "both.fasta"]));
    assert!(v["notes"].to_string().contains("3 primer pairs") && v["notes"].to_string().contains("2 files"), "{}", v["notes"]);
}

/// A pair that does not suit a file is not on the sheet, and the strands are named after
/// the one that they carry.
#[test]
fn a_file_on_a_sheet_has_the_pair_that_its_strands_carry() {
    let dir = scratch("passed_over");
    std::fs::write(dir.join("small.txt"), "small file 0, of some bytes").unwrap();
    std::fs::write(dir.join("p.nsl"), "pool tube: DnaPool { codec: Fountain, redundancy: 1x, profile: Twist }\nstore \"small.txt\" into tube\n").unwrap();
    let out = nucle().args(["--json", "hardware", "order", "p.nsl", "--vendor", "twist", "--out", "s.fasta", "--first-primer", "85"]).current_dir(&dir).output().unwrap();
    let sheet = json(&out);
    assert_eq!(sheet["primers"][0]["pair"], "P0086", "{sheet}");
    // The next order goes on after it.
    let next = json(&order(&dir, &["run.csv"], "next.fasta", &["--in-tube", "s.fasta"]));
    assert_eq!(next["primers"][0]["pair"], "P0087", "{next}");
    let _ = std::fs::remove_dir_all(&dir);
}
