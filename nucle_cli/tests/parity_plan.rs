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
