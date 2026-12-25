//! `nucle parity` through the compiled binary.

use std::path::PathBuf;
use std::process::Command;

fn nucle() -> Command {
    Command::new(env!("CARGO_BIN_EXE_nucle-cli"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_parity_{}_{}", name, std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn json(cmd: &mut Command) -> serde_json::Value {
    let out = cmd.output().expect("spawn nucle-cli");
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("bad JSON ({e}): {}", String::from_utf8_lossy(&out.stdout)))
}

#[test]
fn parity_plans_past_the_store_default_for_low_fidelity_reads_at_three_per_strand() {
    let dir = scratch("lofi");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..1024u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let lofi = ["-c", "hedges", "-p", "array-lofi", "--coverage", "3"];

    let v = json(nucle().arg("--json").arg("parity").arg(&file).args(lofi));
    assert_eq!(v["data_strands"], 64);
    let unread = v["unread"].as_f64().unwrap();
    assert!((0.17..0.30).contains(&unread), "{unread}");
    let parity = v["parity"].as_u64().unwrap();
    assert!((30..60).contains(&parity), "{parity}");
    assert!(v["failure_probability"].as_f64().unwrap() <= 0.001);
    assert!(v["default_failure_probability"].as_f64().unwrap() > 0.99);

    let text = nucle().arg("parity").arg(&file).args(lofi).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(&format!("--redundancy {parity}")), "{text}");

    // A clean channel reads every strand; the trial bound alone keeps a
    // little parity.
    let clean = json(nucle().arg("--json").arg("parity").arg(&file).args(["-c", "hedges", "-p", "pristine", "--coverage", "1"]));
    assert_eq!(clean["unread"], 0.0);
    assert!(clean["parity"].as_u64().unwrap() < parity / 3, "{clean}");

    assert!(!nucle().arg("parity").arg(&file).args(["--max-failure", "0"]).output().unwrap().status.success());
    assert!(!nucle().arg("parity").arg(&file).args(["-c", "morse"]).output().unwrap().status.success());
    assert!(!nucle().arg("parity").arg(&file).args(["--coverage", "0"]).output().unwrap().status.success());
}

#[test]
fn store_and_migrate_plan_parity_for_the_channel_they_name() {
    let dir = scratch("store");
    let pool = dir.join("pool");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..256u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let run = |args: &[&str]| {
        let out = nucle().arg("--pool-dir").arg(&pool).arg("--json").args(args).output().expect("spawn nucle-cli");
        assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
        let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        (value, String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let path = file.to_str().unwrap();

    // Without a channel the default stays two parity strands.
    let (plain, _) = run(&["store", path, "-c", "hedges"]);
    assert_eq!(plain["parity_strand_count"], 2);
    assert!(plain.get("parity_plan").is_none());

    // Named, the parity is planned for it and the file still comes back.
    let (planned, warnings) = run(&["store", path, "-c", "hedges", "--channel", "array-lofi", "--coverage", "3"]);
    let parity = planned["parity_plan"]["parity"].as_u64().unwrap();
    assert!(parity > 2, "{planned}");
    assert_eq!(planned["parity_strand_count"].as_u64().unwrap(), parity);
    assert!(warnings.is_empty(), "{warnings}");

    // An explicit -r below the plan is honoured, with a warning.
    let (short, warnings) = run(&["store", path, "-c", "hedges", "-r", "2", "--channel", "array-lofi", "--coverage", "3"]);
    assert_eq!(short["parity_strand_count"], 2);
    assert!(warnings.contains("lose this file") && warnings.contains(&format!("the plan is {parity}")), "{warnings}");

    // Migrate plans the same way, from the stored file's own bytes.
    let name = planned["filename"].as_str().unwrap().to_string();
    let (migrated, _) = run(&["migrate", &name, "--channel", "array-hifi", "--coverage", "3"]);
    let hifi = migrated["parity_plan"]["parity"].as_u64().unwrap();
    assert!(hifi > 0 && hifi < parity, "{migrated}");
    assert_eq!(migrated["redundancy"].as_u64().unwrap(), hifi);

    // --coverage alone means nothing without a channel.
    assert!(!nucle().arg("--pool-dir").arg(&pool).args(["store", path, "--coverage", "3"]).output().unwrap().status.success());
}

#[test]
fn store_points_at_hedges_when_ternary_cannot_hold_up() {
    let dir = scratch("ternary");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..256u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let out = nucle()
        .arg("--pool-dir").arg(dir.join("pool"))
        .args(["store", file.to_str().unwrap(), "-c", "ternary", "--channel", "array-lofi", "--coverage", "6"])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("--codec hedges"), "{stderr}");
}

/// A Fountain file cannot use its parity once a droplet is lost, and does not
/// need it: of 20 files of 10 KB from 10 Illumina reads 20 came back without. The
/// plan was 16 parity strands a stripe, and that 2 lose the file every time.
#[test]
fn a_fountain_file_is_told_what_counting_gives() {
    let dir = scratch("fountain");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..2048u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let args = ["-c", "fountain", "-p", "illumina"];
    let v = json(nucle().arg("--json").arg("parity").arg(&file).args(args));
    assert_eq!((v["parity"].as_u64(), v["more_droplets"].as_u64(), v["default_parity"].as_u64()), (Some(0), Some(0), Some(2)), "{v}");
    for field in ["failure_probability", "default_failure_probability"] {
        assert!(v.as_object().unwrap().contains_key(field) && v[field].is_null(), "{field}: {v}");
    }
    let tried = v["files_tried"].as_u64().unwrap();
    assert!(tried >= 5 && v["files_back"] == tried, "{v}");
    assert!(v["unread"].as_f64().unwrap() > 0.0 && v["data_strands"].as_u64().unwrap() > 128, "{v}");

    let text = nucle().arg("parity").arg(&file).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(&format!("{tried} of {tried} files counted came back")) && text.contains("do not show that fewer than 0.100% are lost"), "{text}");
    assert!(!text.contains("chance of losing") && !text.contains("--redundancy"), "{text}");
}

/// Where a file is lost more often, more droplets bring it back, and a store
/// for that channel writes them.
#[test]
fn a_fountain_file_gets_more_droplets_and_no_parity() {
    let dir = scratch("droplets");
    let pool = dir.join("pool");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..600u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let channel = ["--coverage", "5", "--copies", "1000"];
    let plan = json(nucle().args(["--json", "parity", "-c", "fountain", "-p", "nanopore"]).args(channel).arg(&file));
    let (more, droplets) = (plan["more_droplets"].as_u64().unwrap(), plan["data_strands"].as_u64().unwrap());
    assert!(more > 0 && plan["parity"] == 0, "{plan}");
    let counted = plan["counted"].as_array().unwrap();
    let (first, last) = (&counted[0], &counted[counted.len() - 1]);
    assert!(first["back"].as_u64() < first["tried"].as_u64() && last["back"] == last["tried"] && last["droplets"] == droplets, "{plan}");

    let store = |more: &[&str]| {
        let out = nucle().arg("--pool-dir").arg(&pool).args(["--json", "store", "-c", "fountain", "--channel", "nanopore"]).args(channel).args(more).arg(&file).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        (serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let (stored, warnings) = store(&[]);
    assert_eq!((stored["data_strand_count"].as_u64(), stored["parity_strand_count"].as_u64()), (Some(droplets), Some(0)), "{stored}");
    assert!(stored["parity_plan"]["failure_probability"].is_null() && stored["parity_plan"]["parity"] == 0 && !warnings.contains("warning"), "{stored} {warnings}");
    let (given, warnings) = store(&["-r", "4"]);
    assert_eq!(given["parity_strand_count"], 4);
    assert!(warnings.contains("cannot use them once a droplet is lost") && !warnings.contains("lose this file"), "{warnings}");
}

/// Some channels are too much for it, however many droplets there are.
#[test]
fn a_channel_that_fountain_does_not_suit_is_said_to_be_one() {
    let dir = scratch("unsuited");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..200u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let args = ["-c", "fountain", "-p", "nanopore", "--coverage", "2"];
    // It ends as a plan does that no parity meets, and says in JSON what is known.
    let out = nucle().arg("--json").arg("parity").arg(&file).args(args).output().unwrap();
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(out.status.code(), Some(1), "{v}");
    assert!(v["parity"].is_null() && v["suits"] == false && v["codec_that_suits"].is_string() && v["ok"] == false, "{v}");
    let codec = v["codec_that_suits"].as_str().unwrap();
    assert!(v["error"]["message"].as_str().unwrap().contains(&format!("try --codec {codec}")), "{v}");
    let text = nucle().arg("parity").arg(&file).args(args).output().unwrap();
    assert_eq!(text.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&text.stderr).contains(&format!("try --codec {codec}")), "{}", String::from_utf8_lossy(&text.stderr));
    let store = nucle().arg("--pool-dir").arg(dir.join("pool")).arg("store").arg(&file).args(["-c", "fountain", "--channel", "nanopore", "--coverage", "2"]).output().unwrap();
    let why = String::from_utf8_lossy(&store.stderr);
    assert!(!store.status.success() && why.contains("fountain does not suit") && why.contains(&format!("--codec {codec}")), "{why}");
}

/// A file too large to be counted was stored though most of the largest files
/// that were counted before had been lost.
#[test]
fn a_large_file_is_not_stored_for_a_channel_that_loses_smaller_ones() {
    let dir = scratch("large");
    let pool = dir.join("pool");
    let file = dir.join("large.bin");
    std::fs::write(&file, (0..110_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let on = |args: &[&str]| nucle().arg("--pool-dir").arg(&pool).args(args).output().unwrap();
    let path = file.to_str().unwrap();
    let channel = ["--channel", "nanopore", "--coverage", "15"];
    let refused = |out: std::process::Output| {
        let why = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.code() == Some(1) && why.contains("fountain does not suit") && why.contains("came back") && why.contains("try --codec"), "{why}");
    };
    refused(on(&[&["store", path, "-c", "fountain"], &channel[..]].concat()));
    assert!(!pool.join("state.json").exists());
    refused(on(&["parity", path, "-c", "fountain", "-p", "nanopore", "--coverage", "15"]));
    let out = on(&["--json", "parity", path, "-c", "fountain", "-p", "nanopore", "--coverage", "15"]);
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(out.status.code() == Some(1) && v["parity"].is_null() && v["suits"] == false && v["codec_that_suits"].is_string(), "{v}");

    assert!(on(&["store", path, "-c", "ternary"]).status.success());
    refused(on(&[&["migrate", "large.bin", "-c", "fountain"], &channel[..]].concat()));
    let list: serde_json::Value = serde_json::from_slice(&on(&["--json", "list"]).stdout).unwrap();
    assert_eq!(list.as_array().unwrap()[0]["codec"], "ternary-rotating-cipher", "{list}");

    // Nothing is known of this channel, and nothing is stored either.
    let out = on(&["store", path, "-c", "fountain", "--channel", "array-lofi"]);
    let why = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.code() == Some(1) && why.contains("no files were counted for this channel"), "{why}");
    // Of this one all came back, and it says that they were smaller ones.
    let out = on(&["parity", path, "-c", "fountain", "-p", "illumina"]);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("too large to be counted") && said.contains("Of files of 50 KB"), "{said}");
}

/// 6 of 20 files came back, 70% were asked not to be lost, and the plan said
/// that fewer are. As many as 86% can be.
#[test]
fn a_count_with_lost_files_does_not_show_that_no_more_are() {
    let dir = scratch("lost");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..1024u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let args = ["-c", "fountain", "-p", "nanopore", "--coverage", "7", "--max-failure", "0.8"];
    let v = json(nucle().arg("--json").arg("parity").arg(&file).args(args));
    let (tried, back) = (v["files_tried"].as_u64().unwrap(), v["files_back"].as_u64().unwrap());
    let upper = v["could_lose"].as_f64().unwrap();
    assert!(back < tried && upper > 1.0 - back as f64 / tried as f64, "{v}");
    assert_eq!(v["target_shown"], upper <= 0.8, "{v}");
    let text = nucle().arg("parity").arg(&file).args(args).output().unwrap();
    let text = String::from_utf8_lossy(&text.stdout);
    assert!(text.contains(&format!("{:.1}% could be", upper * 100.0)) == (upper > 0.8), "{text}");

    // And of files that all came back: they suit, and do not show one in 1,000.
    let v = json(nucle().args(["--json", "parity", "-c", "fountain"]).arg(&file));
    assert!(v["suits"] == true && v["target_shown"] == false && v["could_lose"].as_f64().unwrap() > 0.1, "{v}");
}

/// The advice of a refused order, `migrate --redundancy 0`, took the planned
/// droplets away, and a plan for a better channel takes some and says so.
#[test]
fn a_migration_says_when_it_writes_fewer_droplets() {
    let dir = scratch("fewer");
    let pool = dir.join("pool");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..600u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let run = |args: &[&str]| {
        let out = nucle().arg("--pool-dir").arg(&pool).arg("--json").args(args).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        (serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    let droplets = || run(&["list"]).0.as_array().unwrap()[0]["data_strands"].as_u64().unwrap();
    let usual = run(&["store", file.to_str().unwrap(), "-c", "fountain"]).0["data_strand_count"].as_u64().unwrap();
    run(&["extend-fountain", "payload.bin", "--droplets", "30"]);
    let (_, said) = run(&["migrate", "payload.bin", "--redundancy", "0"]);
    assert_eq!((droplets(), said.contains("fewer")), (usual + 30, false), "{said}");
    let (_, said) = run(&["migrate", "payload.bin", "--channel", "illumina"]);
    assert_eq!(droplets(), usual, "{said}");
    assert!(said.contains(&format!("{usual} droplets")) && said.contains(&format!("{}", usual + 30)) && said.contains("fewer"), "{said}");
}

/// Fewer molecules lose more strands at the same number of reads, so the
/// plan asks for more parity, and says for how many it is.
#[test]
fn fewer_copies_need_more_parity() {
    let dir = scratch("copies");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..1024u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let plan = |copies: &str| json(nucle().arg("--json").arg("parity").arg(&file).args(["-c", "hedges", "-p", "illumina", "--copies", copies]));
    let (many, few) = (plan("1000"), plan("5"));
    assert_eq!((&many["copies"], &few["copies"]), (&serde_json::json!(1000.0), &serde_json::json!(5.0)));
    assert!(few["unread"].as_f64().unwrap() > 2.0 * many["unread"].as_f64().unwrap(), "{many} {few}");
    assert!(few["parity"].as_u64().unwrap() > many["parity"].as_u64().unwrap(), "{many} {few}");
    assert!(!nucle().arg("parity").arg(&file).args(["--copies", "0"]).output().unwrap().status.success());

    let text = nucle().arg("parity").arg(&file).output().unwrap();
    assert!(String::from_utf8_lossy(&text.stdout).contains("10 reads and 1000 copies per strand"));
}

/// The usual number of copies is a kind one, so a recovery table never shows
/// it alone.
#[test]
fn the_benchmark_gives_a_row_at_ten_copies_too() {
    let dir = scratch("benchmark");
    let file = dir.join("payload.txt");
    std::fs::write(&file, b"sixty bytes or so of text for two rows of the benchmark table").unwrap();
    let rows = json(nucle().args(["--json", "benchmark", "-p", "illumina"]).arg(&file));
    let copies: Vec<f64> = rows.as_array().unwrap().iter().map(|r| r["copies"].as_f64().unwrap()).collect();
    assert_eq!(copies, [1000.0, 10.0]);

    let simulated = json(nucle().args(["--json", "simulate", "-p", "nanopore-sup", "-c", "5", "--copies", "20"]).arg(&file));
    assert_eq!((simulated["channel"].as_str(), simulated["copies"].as_f64()), (Some("molecules-1"), Some(20.0)));
    assert!(simulated["strands_read"].as_u64().unwrap() <= simulated["input_strands"].as_u64().unwrap());
}

/// The benchmark wrote 4 parity strands whatever the channel lost, so what it
/// showed of Nanopore was files that had never been given a chance.
#[test]
fn the_benchmark_and_the_pipeline_plan_their_parity() {
    let dir = scratch("planned");
    let file = dir.join("payload.bin");
    std::fs::write(&file, (0..400u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 13) as u8).collect::<Vec<u8>>()).unwrap();
    let rows = json(nucle().args(["--json", "benchmark", "-p", "nanopore"]).arg(&file));
    let rows = rows.as_array().unwrap();
    let parity: Vec<u64> = rows.iter().map(|r| r["parity"].as_u64().unwrap()).collect();
    assert!(rows.iter().all(|r| r["parity_planned"] == true && r["recovery_ok"] == true), "{rows:?}");
    assert!(parity[0] > 8 && parity[1] > parity[0], "{parity:?}");
    let shown = nucle().args(["benchmark", "-p", "illumina"]).arg(&file).output().unwrap();
    assert!(String::from_utf8_lossy(&shown.stdout).contains("planned so that a file is lost at most once in 1000 times"));

    let given = json(nucle().args(["--json", "benchmark", "-p", "illumina", "-r", "5"]).arg(&file));
    assert!(given.as_array().unwrap().iter().all(|r| r["parity"] == 5 && r["parity_planned"] == false), "{given}");

    let run = nucle().args(["pipeline", "-f", "2", "-s", "200", "-p", "nanopore"]).output().unwrap();
    let text = String::from_utf8_lossy(&run.stdout);
    assert!(run.status.success() && text.contains("strands, planned"), "{text}");
}

/// What a Nanopore figure is worth is said where it is printed.
#[test]
fn a_profile_says_what_its_figures_leave_out() {
    let dir = scratch("caveat");
    let file = dir.join("payload.bin");
    std::fs::write(&file, b"a few bytes").unwrap();
    let said = |profile: &str| String::from_utf8_lossy(&nucle().args(["simulate", "-p", profile]).arg(&file).output().unwrap().stderr).into_owned();
    assert!(said("nanopore").contains("fitted to one MinION pool"), "{}", said("nanopore"));
    assert!(said("idt").contains("not fitted to any pool"), "{}", said("idt"));
    assert!(!said("illumina").contains("Note:"), "{}", said("illumina"));
}
