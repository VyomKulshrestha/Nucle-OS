//! `retrieve ... where { ... }` lists the files that meet every condition,
//! and says how many there are.

use nucle_lang::{compile, execute_program};
use nucle_vfs::syscall::NucleOS;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

/// `count` files of 10, 20, 30... bytes, `f00.txt` and on, every third one a
/// `.csv`.
fn files(count: usize) -> (PathBuf, Vec<String>) {
    let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("nucle_lang_filters_{}_{id}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("2025")).unwrap();
    let names: Vec<String> = (0..count).map(|i| format!("f{i:02}.{}", if i % 3 == 2 { "csv" } else { "txt" })).collect();
    for (i, name) in names.iter().enumerate() {
        std::fs::write(dir.join(name), vec![b'a' + i as u8; 10 * (i + 1)]).unwrap();
    }
    (dir, names)
}

const POOLS: &str = "\
pool hot: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }
pool cold: DnaPool { codec: Ternary, redundancy: 2x, profile: Illumina }
";

fn run(dir: &Path, source: &str) -> (NucleOS, Vec<String>) {
    let mut plan = compile(source).unwrap_or_else(|e| panic!("compile: {e}"));
    let mut os = NucleOS::new(16);
    let steps = execute_program(&mut os, &mut plan, dir).unwrap_or_else(|e| panic!("execute: {e}")).steps;
    (os, steps)
}

/// The files the last `retrieve` of the program listed, without their pool.
fn found(steps: &[String]) -> Vec<String> {
    let at = steps.iter().rposition(|s| s.contains("retrieve from")).unwrap();
    steps[at + 1..].iter().filter_map(|s| Some(s.split("hot/").nth(1)?.split("  ").next()?.to_string())).collect()
}

#[test]
fn every_condition_filters() {
    let (dir, names) = files(6);
    let mut stores = POOLS.to_string();
    for (i, name) in names.iter().enumerate() {
        let tags = ["", " { tag: [\"medical\", \"2025\"] }", " { tag: \"Medical records\" }"][i % 3];
        stores += &format!("store \"{name}\" into hot{tags}\n");
    }
    std::fs::write(dir.join("2025").join("f00.txt"), "another f00").unwrap();
    stores += "store \"2025/f00.txt\" into hot { tag: \"junk\" }\nstore \"f01.txt\" into cold { tag: \"junk\" }\n";
    let sorted = |list: &str| -> Vec<String> { list.split_whitespace().map(str::to_string).collect() };
    for (condition, expected) in [
        ("size > 30", "f03.txt f04.txt f05.csv"),
        ("size < 30", "2025/f00.txt f00.txt f01.txt"),
        ("size = 30", "f02.csv"),
        ("size > 1mb", ""),
        ("size < 1kb, size > 40", "f04.txt f05.csv"),
        ("tag contains \"medical\"", "f01.txt f04.txt"),
        ("tag = \"Medical Records\"", "f02.csv f05.csv"),
        ("tag = medical, size > 30", "f04.txt"),
        ("tag = \"junk\"", "2025/f00.txt"),
        ("tag = \"nothing\"", ""),
        ("date > 2030-01-01", ""),
        ("date > 2020-02-29", "2025/f00.txt f00.txt f01.txt f02.csv f03.txt f04.txt f05.csv"),
        ("date < 2020-02-29", ""),
        ("name contains \"F0\", type = \"csv\"", "f02.csv f05.csv"),
        ("name = \"f00.txt\"", "2025/f00.txt f00.txt"),
        ("name = \"2025/f00.txt\"", "2025/f00.txt"),
        ("name = \"f0\"", ""),
        ("type = csv", "f02.csv f05.csv"),
        // Fields no file has, and values nothing can be compared with.
        ("colour = \"red\"", ""),
        ("size > \"big\"", ""),
        ("date > 2020-13-45", ""),
    ] {
        let (_, steps) = run(&dir, &format!("{stores}retrieve from hot where {{ {condition} }}\n"));
        assert_eq!(found(&steps), sorted(expected), "{condition}: {:?}", steps.last());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Conditions that hold for no file at all say why.
#[test]
fn a_condition_nothing_can_meet_says_so() {
    let (dir, names) = files(1);
    let store = format!("{POOLS}store \"{}\" into hot\n", names[0]);
    for (condition, why) in [
        ("colour = \"red\"", "files have no 'colour'"),
        ("size contains 3", "size"),
        ("size > \"big\"", "10MB"),
        ("date > \"spring\"", "2025-01-31"),
        ("tag > \"a\"", "tag"),
    ] {
        let source = format!("{store}retrieve from hot where {{ {condition} }}\n");
        let warnings = nucle_lang::compile(&source).unwrap().type_report.to_string();
        assert!(warnings.contains(why), "{condition}: {warnings}");
        let (_, steps) = run(&dir, &source);
        let last = steps.last().unwrap();
        assert!(last.contains("no matches") && last.contains(why), "{condition}: {last}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// "10 match(es)" for a pool of 13.
#[test]
fn a_long_list_says_how_much_of_it_is_shown() {
    let (dir, names) = files(13);
    let stores: String = names.iter().map(|name| format!("store \"{name}\" into hot\n")).collect();
    let (_, steps) = run(&dir, &format!("{POOLS}{stores}retrieve from hot\n"));
    assert!(steps.iter().any(|s| s.contains("13 match(es)") && s.contains("the first 10")), "{steps:?}");
    assert_eq!(found(&steps), names[..10]);
    let (_, steps) = run(&dir, &format!("{POOLS}{stores}retrieve from hot where {{ size < 105 }}\n"));
    assert!(steps.iter().any(|s| s.ends_with("10 match(es)")), "{steps:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The tags stay with the file: in the saved pool, through a rename, and in
/// the version a migration writes.
#[test]
fn tags_are_kept_with_the_file() {
    let (dir, names) = files(1);
    let source = format!("{POOLS}let kept: Result<DnaFile, Str> = store \"{}\" into hot {{ tag: [\"keep\"] }}\n", names[0]);
    let mut plan = compile(&source).unwrap();
    let pool = dir.join("pool");
    let mut os = NucleOS::open(&pool, 16).unwrap();
    execute_program(&mut os, &mut plan, &dir).unwrap();
    os.dna_rename("hot/f00.txt", "hot/renamed.txt").unwrap();
    nucle_vfs::migrate::migrate_object(&mut os, "hot/renamed.txt", Some(4), None).unwrap();
    os.persist(&pool).unwrap();
    let mut again = NucleOS::open(&pool, 16).unwrap();
    assert_eq!(again.dna_history("hot/renamed.txt").len(), 2);
    let mut plan = compile(&format!("{POOLS}retrieve from hot where {{ tag = keep }}\n")).unwrap();
    let steps = execute_program(&mut again, &mut plan, &dir).unwrap().steps;
    assert_eq!(found(&steps), ["renamed.txt"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Of `tag: "a", tags: ["b"]` only the last was kept, without a word.
#[test]
fn a_file_has_every_tag_it_is_given() {
    let (dir, _) = files(2);
    let store = "store \"f00.txt\" into hot { tag: \"a\", tags: [\"b\", \"c\"], coverage: 4x, tag: \"d\" }\nstore \"f01.txt\" into hot { tags: [\"b\"] }\n";
    for (tag, expected) in [("a", vec!["f00.txt"]), ("b", vec!["f00.txt", "f01.txt"]), ("c", vec!["f00.txt"]), ("d", vec!["f00.txt"])] {
        let source = format!("{POOLS}{store}retrieve from hot where {{ tag = \"{tag}\" }}\n");
        assert_eq!(found(&run(&dir, &source).1), expected, "{tag}");
        assert!(nucle_lang::check_source(&source).diagnostics.iter().all(|d| d.code != "E-OPTION-REPEATED"));
    }
    std::fs::remove_dir_all(dir).unwrap();
}
