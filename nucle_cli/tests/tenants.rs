//! Proves per-tenant pool isolation end to end: two tenants storing
//! under the same `--pool-dir` never see each other's files, the
//! untenanted base pool is completely unaffected by either, `nucle
//! tenants` lists exactly the tenants that have data, `NUCLEOS_TENANT`
//! works like `--tenant`, and an invalid tenant name is rejected before
//! it ever becomes a path component. Spawns the real, compiled
//! `nucle-cli` binary (`CARGO_BIN_EXE_nucle-cli`).

use std::path::PathBuf;
use std::process::Command;

fn nucle_cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nucle-cli")
}

fn scratch_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("nucle_cli_tenants_test_{}_{}", name, std::process::id()))
}

#[test]
fn two_tenants_never_see_each_others_files() {
    let pool_dir = scratch_dir("isolation_pool");
    let src_dir = scratch_dir("isolation_src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&src_dir).unwrap();

    let acme_file = src_dir.join("acme.txt");
    let globex_file = src_dir.join("globex.txt");
    std::fs::write(&acme_file, b"acme's data").unwrap();
    std::fs::write(&globex_file, b"globex's data").unwrap();

    for (tenant, file) in [("acme", &acme_file), ("globex", &globex_file)] {
        let store = Command::new(nucle_cli_bin())
            .arg("--pool-dir").arg(&pool_dir)
            .arg("--tenant").arg(tenant)
            .arg("store").arg(file)
            .arg("--redundancy").arg("0")
            .output()
            .expect("failed to spawn nucle-cli for store");
        assert!(store.status.success(), "stderr: {}", String::from_utf8_lossy(&store.stderr));
    }

    let acme_list = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--tenant").arg("acme")
        .arg("list")
        .output()
        .expect("failed to spawn nucle-cli for acme list");
    let acme_out = String::from_utf8_lossy(&acme_list.stdout);
    assert!(acme_out.contains("acme.txt"));
    assert!(!acme_out.contains("globex.txt"));

    let globex_list = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--tenant").arg("globex")
        .arg("list")
        .output()
        .expect("failed to spawn nucle-cli for globex list");
    let globex_out = String::from_utf8_lossy(&globex_list.stdout);
    assert!(globex_out.contains("globex.txt"));
    assert!(!globex_out.contains("acme.txt"));

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

#[test]
fn the_untenanted_base_pool_is_unaffected_by_tenant_stores() {
    let pool_dir = scratch_dir("backcompat_pool");
    let src_dir = scratch_dir("backcompat_src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&src_dir).unwrap();

    let file = src_dir.join("tenant_only.txt");
    std::fs::write(&file, b"belongs to a tenant, not the base pool").unwrap();

    Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--tenant").arg("some_tenant")
        .arg("store").arg(&file)
        .arg("--redundancy").arg("0")
        .output()
        .expect("failed to spawn nucle-cli for tenant store");

    let base_list = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("list")
        .output()
        .expect("failed to spawn nucle-cli for base list");
    assert!(!base_list.status.success());
    assert!(String::from_utf8_lossy(&base_list.stderr).contains("there is no pool at"));

    // No state.json directly under pool_dir either -- the tenant's data
    // lives only under tenants/some_tenant/.
    assert!(!pool_dir.join("state.json").exists());
    assert!(pool_dir.join("tenants").join("some_tenant").join("state.json").exists());

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

#[test]
fn nucle_tenants_lists_exactly_the_tenants_with_data() {
    let pool_dir = scratch_dir("list_tenants_pool");
    let src_dir = scratch_dir("list_tenants_src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&src_dir).unwrap();

    let none_yet = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("tenants")
        .output()
        .expect("failed to spawn nucle-cli for tenants (empty)");
    assert!(none_yet.status.success());
    assert!(String::from_utf8_lossy(&none_yet.stdout).contains("No tenants found"));

    let file = src_dir.join("a.txt");
    std::fs::write(&file, b"data").unwrap();
    for tenant in ["zebra", "acme"] {
        Command::new(nucle_cli_bin())
            .arg("--pool-dir").arg(&pool_dir)
            .arg("--tenant").arg(tenant)
            .arg("store").arg(&file)
            .arg("--redundancy").arg("0")
            .output()
            .expect("failed to spawn nucle-cli for store");
    }

    let listed = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--json")
        .arg("tenants")
        .output()
        .expect("failed to spawn nucle-cli for tenants (populated)");
    assert!(listed.status.success());
    let names: Vec<String> = serde_json::from_slice(&listed.stdout).unwrap();
    assert_eq!(names, vec!["acme".to_string(), "zebra".to_string()], "expected sorted tenant names");

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

#[test]
fn nucleos_tenant_env_var_works_like_the_flag() {
    let pool_dir = scratch_dir("env_var_pool");
    let src_dir = scratch_dir("env_var_src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&src_dir).unwrap();

    let file = src_dir.join("a.txt");
    std::fs::write(&file, b"via env var").unwrap();

    Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("store").arg(&file)
        .arg("--redundancy").arg("0")
        .env("NUCLEOS_TENANT", "env_tenant")
        .output()
        .expect("failed to spawn nucle-cli for store via env var");

    let list = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--tenant").arg("env_tenant")
        .arg("list")
        .output()
        .expect("failed to spawn nucle-cli for list");
    assert!(String::from_utf8_lossy(&list.stdout).contains("a.txt"));

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

#[test]
fn an_invalid_tenant_name_is_rejected_before_touching_any_path() {
    let pool_dir = scratch_dir("invalid_tenant_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);

    for bad_name in ["../escape", "with/slash", ".."] {
        let result = Command::new(nucle_cli_bin())
            .arg("--pool-dir").arg(&pool_dir)
            .arg("--tenant").arg(bad_name)
            .arg("pool")
            .output()
            .expect("failed to spawn nucle-cli with an invalid tenant name");
        assert!(!result.status.success(), "expected '{}' to be rejected", bad_name);
        assert!(String::from_utf8_lossy(&result.stderr).contains("Invalid --tenant"));
    }

    // Nothing should have been created outside the intended pool_dir tree.
    assert!(!pool_dir.parent().unwrap().join("escape").exists());

    let _ = std::fs::remove_dir_all(&pool_dir);
}

/// Runs `nucle` for a tenant, and gives what it said on both outputs.
fn as_tenant(pool_dir: &std::path::Path, tenant: &str, args: &[&str]) -> (bool, String) {
    let out = Command::new(nucle_cli_bin()).arg("--pool-dir").arg(pool_dir).args(["--tenant", tenant]).args(args).output().unwrap();
    (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
}

fn tenants_of(pool_dir: &std::path::Path) -> Vec<String> {
    let out = Command::new(nucle_cli_bin()).arg("--pool-dir").arg(pool_dir).args(["--json", "tenants"]).output().unwrap();
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Windows and macOS take `ALICE` and `alice` for one folder, so a tenant could
/// read and delete another's files. One system's two tenants are another's one,
/// so it is refused on all of them.
#[test]
fn a_tenant_does_not_open_anothers_folder_by_another_spelling() {
    let pool_dir = scratch_dir("spelling_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);
    std::fs::create_dir_all(&pool_dir).unwrap();
    let file = pool_dir.join("a.txt");
    std::fs::write(&file, b"alice's").unwrap();
    for (tenant, spellings) in [
        ("alice", &["ALICE", "Alice", "alice.", "alice ", "alice. ."][..]),
        ("Zo\u{eb}", &["Zoe\u{308}", "ZO\u{cb}", "zoe\u{308}."][..]),
        ("stra\u{df}e", &["STRASSE", "strasse"][..]),
    ] {
        let (ok, said) = as_tenant(&pool_dir, tenant, &["store", file.to_str().unwrap()]);
        assert!(ok, "{said}");
        for spelling in spellings {
            for command in [&["delete", "a.txt", "--confirm"][..], &["list"], &["retrieve", "a.txt"], &["store", file.to_str().unwrap()]] {
                let (ok, said) = as_tenant(&pool_dir, spelling, command);
                assert!(!ok && said.contains(&format!("'{tenant}'")) && !said.contains("alice's"), "{spelling:?} {command:?}: {said}");
            }
        }
        let (ok, said) = as_tenant(&pool_dir, tenant, &["list"]);
        assert!(ok && said.contains("a.txt"), "{said}");
    }
    assert_eq!(tenants_of(&pool_dir), ["Zo\u{eb}", "alice", "stra\u{df}e"]);

    let out = Command::new(nucle_cli_bin()).arg("--pool-dir").arg(&pool_dir).env("NUCLEOS_TENANT", "ALICE").arg("list").output().unwrap();
    assert!(!out.status.success());
    let _ = std::fs::remove_dir_all(&pool_dir);
}

/// Two tenants that a system keeps apart already go on having a folder each.
#[test]
fn folders_that_are_there_keep_their_spelling() {
    let pool_dir = scratch_dir("two_folders_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let tenants = pool_dir.join("tenants");
    std::fs::create_dir_all(tenants.join("bob")).unwrap();
    if std::fs::create_dir(tenants.join("BOB")).is_err() {
        // Here the two names are one folder.
        let (ok, said) = as_tenant(&pool_dir, "bob", &["capacity", "1000000"]);
        assert!(ok, "{said}");
        return;
    }
    for name in ["bob", "BOB"] {
        let file = pool_dir.join(format!("{name}.txt"));
        std::fs::write(&file, name).unwrap();
        assert!(as_tenant(&pool_dir, name, &["store", file.to_str().unwrap()]).0);
    }
    for (name, other) in [("bob", "BOB"), ("BOB", "bob")] {
        let (ok, said) = as_tenant(&pool_dir, name, &["list"]);
        assert!(ok && said.contains(&format!("{name}.txt")) && !said.contains(&format!("{other}.txt")), "{said}");
    }
    let (ok, said) = as_tenant(&pool_dir, "Bob", &["list"]);
    assert!(!ok && said.contains("'bob'"), "{said}");
    let _ = std::fs::remove_dir_all(&pool_dir);
}

/// A new tenant's name is one that its folder can have on every system.
#[test]
fn a_new_tenant_is_called_what_every_system_can_call_a_folder() {
    let pool_dir = scratch_dir("portable_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);
    for name in ["dot.", "space ", "NUL", "com1.x", "a:b", "a?b", "a\nb"] {
        let (ok, said) = as_tenant(&pool_dir, name, &["list"]);
        assert!(!ok && said.contains("Invalid --tenant") && said.contains("every system"), "{name:?}: {said}");
    }
    for name in ["dot.net", "two words", ".hidden", "nullable", "\u{4e2d}\u{6587}"] {
        let (ok, said) = as_tenant(&pool_dir, name, &["capacity", "1000000"]);
        assert!(ok, "{name:?}: {said}");
    }
    let _ = std::fs::remove_dir_all(&pool_dir);
}

/// Tenants that are new at the same moment, when neither has a folder yet for
/// the other to be told of. Wherever the names are one folder, one of them gets
/// it, and nobody sees a file of another's.
#[test]
fn new_tenants_in_two_spellings_at_once_do_not_share_a_pool() {
    let pool_dir = scratch_dir("race_pool");
    for round in 0..6 {
        let _ = std::fs::remove_dir_all(&pool_dir);
        std::fs::create_dir_all(&pool_dir).unwrap();
        let spellings = ["race", "RACE", "Race", "rACE", "raCe", "RAce"];
        let started: Vec<_> = spellings
            .iter()
            .enumerate()
            .map(|(i, tenant)| {
                let file = pool_dir.join(format!("of_{i}.txt"));
                std::fs::write(&file, tenant).unwrap();
                let mut store = Command::new(nucle_cli_bin());
                store.arg("--pool-dir").arg(&pool_dir).args(["--tenant", tenant, "store"]).arg(&file);
                (i, tenant, store.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::piped()).spawn().unwrap())
            })
            .collect();
        let mut stored = 0;
        for (i, tenant, child) in started {
            let done = child.wait_with_output().unwrap();
            if done.status.success() {
                let (ok, listed) = as_tenant(&pool_dir, tenant, &["list"]);
                assert!(ok && listed.contains(&format!("of_{i}.txt")) && listed.matches("of_").count() == 1, "round {round}, {tenant}: {listed}");
                stored += 1;
            } else {
                let said = String::from_utf8_lossy(&done.stderr);
                assert!(said.contains("another spelling"), "round {round}, {tenant}: {said}");
            }
        }
        assert!(stored > 0, "round {round}: nobody has the folder");
    }
    let _ = std::fs::remove_dir_all(&pool_dir);
}
