//! Proves encryption at rest end to end through the real CLI: a stored
//! file survives `encrypt-pool` -> reopen-with-passphrase -> `decrypt-pool`,
//! a plain (no `--pool-key`) invocation is refused once encrypted, a
//! wrong passphrase is refused clearly, the on-disk `state.json` no
//! longer contains the plaintext filename once encrypted, and
//! `NUCLEOS_POOL_PASSPHRASE` works as well as `--pool-key`. Spawns the
//! real, compiled `nucle-cli` binary (`CARGO_BIN_EXE_nucle-cli`).

use std::path::PathBuf;
use std::process::Command;

fn nucle_cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nucle-cli")
}

fn scratch_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("nucle_cli_encrypt_test_{}_{}", name, std::process::id()))
}

#[test]
fn a_stored_file_survives_encrypt_then_decrypt_round_trip() {
    let pool_dir = scratch_dir("roundtrip_pool");
    let src_dir = scratch_dir("roundtrip_src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&src_dir).unwrap();

    let file = src_dir.join("secret.txt");
    std::fs::write(&file, b"a very sensitive payload").unwrap();

    let store = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("store").arg(&file)
        .arg("--redundancy").arg("1")
        .output()
        .expect("failed to spawn nucle-cli for store");
    assert!(store.status.success());

    let encrypt = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--pool-key").arg("correct horse battery staple")
        .arg("encrypt-pool")
        .output()
        .expect("failed to spawn nucle-cli for encrypt-pool");
    assert!(encrypt.status.success(), "stderr: {}", String::from_utf8_lossy(&encrypt.stderr));

    // The raw on-disk file no longer contains the plaintext filename.
    let raw = std::fs::read(pool_dir.join("state.json")).unwrap();
    let raw_str = String::from_utf8_lossy(&raw);
    assert!(!raw_str.contains("secret.txt"));

    let retrieve = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--pool-key").arg("correct horse battery staple")
        .arg("retrieve").arg("secret.txt")
        .output()
        .expect("failed to spawn nucle-cli for retrieve");
    assert!(retrieve.status.success());
    assert!(String::from_utf8_lossy(&retrieve.stdout).contains("a very sensitive payload"));

    let decrypt = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--pool-key").arg("correct horse battery staple")
        .arg("decrypt-pool")
        .output()
        .expect("failed to spawn nucle-cli for decrypt-pool");
    assert!(decrypt.status.success());

    // A plain retrieve (no --pool-key) works again after decrypting.
    let plain_retrieve = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("retrieve").arg("secret.txt")
        .output()
        .expect("failed to spawn nucle-cli for plain retrieve");
    assert!(plain_retrieve.status.success());
    assert!(String::from_utf8_lossy(&plain_retrieve.stdout).contains("a very sensitive payload"));

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

#[test]
fn a_plain_invocation_is_refused_once_the_pool_is_encrypted() {
    let pool_dir = scratch_dir("refuse_plain_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);

    Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--pool-key").arg("a passphrase")
        .arg("encrypt-pool")
        .output()
        .expect("failed to spawn nucle-cli for encrypt-pool");

    let plain = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("pool")
        .output()
        .expect("failed to spawn nucle-cli for plain pool status");
    assert!(!plain.status.success());
    assert!(String::from_utf8_lossy(&plain.stderr).contains("is encrypted"));

    let _ = std::fs::remove_dir_all(&pool_dir);
}

#[test]
fn a_wrong_passphrase_is_refused_clearly() {
    let pool_dir = scratch_dir("wrong_passphrase_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);

    Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--pool-key").arg("the real passphrase")
        .arg("encrypt-pool")
        .output()
        .expect("failed to spawn nucle-cli for encrypt-pool");

    let wrong = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("--pool-key").arg("definitely not it")
        .arg("pool")
        .output()
        .expect("failed to spawn nucle-cli with the wrong passphrase");
    assert!(!wrong.status.success());
    assert!(String::from_utf8_lossy(&wrong.stderr).contains("wrong passphrase"));

    let _ = std::fs::remove_dir_all(&pool_dir);
}

#[test]
fn encrypt_pool_without_a_passphrase_is_a_clear_error() {
    let pool_dir = scratch_dir("no_passphrase_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);

    let result = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("encrypt-pool")
        .output()
        .expect("failed to spawn nucle-cli for encrypt-pool with no passphrase");
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("requires a passphrase"));

    let _ = std::fs::remove_dir_all(&pool_dir);
}

#[test]
fn the_env_var_works_as_well_as_the_flag() {
    let pool_dir = scratch_dir("env_var_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);

    let encrypt = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("encrypt-pool")
        .env("NUCLEOS_POOL_PASSPHRASE", "from the environment")
        .output()
        .expect("failed to spawn nucle-cli for encrypt-pool via env var");
    assert!(encrypt.status.success(), "stderr: {}", String::from_utf8_lossy(&encrypt.stderr));

    let status = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("pool")
        .env("NUCLEOS_POOL_PASSPHRASE", "from the environment")
        .output()
        .expect("failed to spawn nucle-cli for pool status via env var");
    assert!(status.status.success());
    assert!(String::from_utf8_lossy(&status.stdout).contains("yes"));

    let _ = std::fs::remove_dir_all(&pool_dir);
}

/// An export is the pool's files as plain DNA, whatever its state file is.
#[test]
fn exporting_an_encrypted_pool_says_the_strands_are_plain() {
    let pool_dir = scratch_dir("export_pool");
    let _ = std::fs::remove_dir_all(&pool_dir);
    std::fs::create_dir_all(&pool_dir).unwrap();
    std::fs::write(pool_dir.join("secret.txt"), "a very sensitive payload").unwrap();
    let nucle = |args: &[&str]| {
        let out = Command::new(nucle_cli_bin()).args(["--pool-dir", "pool"]).args(args).current_dir(&pool_dir).output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    nucle(&["store", "secret.txt"]);
    assert!(!nucle(&["bootstrap", "export", "plain.fasta"]).contains("encrypted"));
    nucle(&["--pool-key", "open sesame", "encrypt-pool"]);
    let said = nucle(&["--pool-key", "open sesame", "bootstrap", "export", "open.fasta"]);
    assert!(said.contains("encrypted") && said.contains("open.fasta"), "{said}");
    let read = |name: &str| std::fs::read_to_string(pool_dir.join(name)).unwrap();
    assert_eq!(read("open.fasta"), read("plain.fasta"));
    let locked = Command::new(nucle_cli_bin()).args(["--pool-dir", "pool", "bootstrap", "export", "locked.fasta"]).current_dir(&pool_dir).output().unwrap();
    assert!(!locked.status.success() && !pool_dir.join("locked.fasta").exists());
}

const KEY: &str = "correct horse battery staple";

/// Runs `nucle` with the pool's key: whether it succeeded, and all it said.
fn with_key(pool_dir: &std::path::Path, args: &[&str]) -> (bool, String) {
    let out = Command::new(nucle_cli_bin()).arg("--pool-dir").arg(pool_dir).args(["--pool-key", KEY]).args(args).output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(!said.is_empty(), "{args:?} said nothing: {}", out.status);
    (out.status.success(), said)
}

/// A pool under `dir` that holds `name` with this content.
fn pool_with(dir: &std::path::Path, pool: &str, name: &str, content: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join(name), content).unwrap();
    let out = Command::new(nucle_cli_bin()).current_dir(dir).args(["--pool-dir", pool, "store", name]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    dir.join(pool)
}

/// Whoever can write to the directory could put a pool of their own in the
/// place of the encrypted one, and the owner's key opened it with half a
/// sentence of warning. A state that is not encrypted has not been written with
/// the key.
#[test]
fn a_plain_state_put_into_an_encrypted_pool_is_refused() {
    let dir = scratch_dir("planted");
    let _ = std::fs::remove_dir_all(&dir);
    let owner = pool_with(&dir, "owner", "secret.txt", "the owner's");
    let stranger = pool_with(&dir, "stranger", "planted.txt", "a stranger's");
    assert!(with_key(&owner, &["encrypt-pool"]).0);
    let (state, copy) = (owner.join("state.json"), owner.join("state.json.previous"));
    let (good, good_copy, planted) = (std::fs::read(&state).unwrap(), std::fs::read(&copy).unwrap(), std::fs::read(stranger.join("state.json")).unwrap());
    // In the place of the state, with its copy as it was and gone; of the copy,
    // with the state gone; and of both.
    for (state_is, copy_is) in [(Some(&planted), Some(&good_copy)), (Some(&planted), None), (None, Some(&planted)), (Some(&planted), Some(&planted))] {
        let put = |path: &PathBuf, bytes: Option<&Vec<u8>>| bytes.map_or_else(|| drop(std::fs::remove_file(path)), |bytes| std::fs::write(path, bytes).unwrap());
        put(&state, state_is);
        put(&copy, copy_is);
        let file = dir.join("secret.txt");
        for command in [
            &["list"][..], &["retrieve", "planted.txt"], &["store", file.to_str().unwrap()], &["delete", "planted.txt", "--confirm"], &["scan"], &["decrypt-pool"], &["bootstrap", "export", "out.fasta"],
        ] {
            let (ok, said) = with_key(&owner, command);
            assert!(!ok && said.contains("is not encrypted") && !said.contains("a stranger's") && !said.contains("planted.txt ("), "{command:?}: {said}");
        }
        assert_eq!(std::fs::read(&state).ok().as_ref(), state_is, "a refused command changed the state");
        assert_eq!(std::fs::read(&copy).ok().as_ref(), copy_is, "a refused command changed the copy");
    }
    // The owner's own state opens as before.
    std::fs::write(&state, &good).unwrap();
    std::fs::write(&copy, &good_copy).unwrap();
    let (ok, said) = with_key(&owner, &["retrieve", "secret.txt"]);
    assert!(ok && said.contains("the owner's") && !said.contains("Warning"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The files of a directory with their bytes, but for what says nothing.
fn contents(dir: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Default::default() };
    entries.map(|entry| entry.unwrap().path()).filter(|path| path.is_file()).map(|path| (path.clone(), std::fs::read(path).unwrap())).collect()
}

/// Who removes the key files too can put a plain pool in the place of the
/// encrypted one. It was read with a note, and what the owner stored after that
/// went to the disk in plain text. Whoever gives `--pool-key` means a pool that
/// is encrypted.
#[test]
fn a_key_for_a_pool_that_is_not_encrypted_is_refused_and_nothing_is_touched() {
    let dir = scratch_dir("key_for_plain");
    let _ = std::fs::remove_dir_all(&dir);
    let pool = pool_with(&dir, "pool", "a.txt", "alpha");
    assert!(with_key(&pool, &["encrypt-pool"]).0);
    let planted = pool_with(&dir, "stranger", "a.txt", "a stranger's");
    for name in ["key.json", "key.json.previous", "state.json.previous"] {
        std::fs::remove_file(pool.join(name)).unwrap();
    }
    std::fs::copy(planted.join("state.json"), pool.join("state.json")).unwrap();
    std::fs::write(dir.join("p.nsl"), "pool c: DnaPool { codec: Hedges, redundancy: 3x, profile: Twist }\nstore \"a.txt\" into c\n").unwrap();
    let (file, program, out) = (dir.join("a.txt"), dir.join("p.nsl"), dir.join("out"));
    let [file, program, out] = [&file, &program, &out].map(|path| path.to_str().unwrap());
    let commands: &[&[&str]] = &[
        &["store", file], &["retrieve", "a.txt"], &["retrieve", "a.txt", "-o", out], &["list"], &["--json", "list"], &["pool"], &["history", "a.txt"], &["search", "a"], &["scan"],
        &["rename", "a.txt", "b.txt"], &["delete", "a.txt", "--confirm"], &["migrate", "a.txt", "--codec", "hedges"], &["capacity"], &["capacity", "100000"], &["audit"],
        &["confirm-users", "--add", "me"], &["decrypt-pool"], &["bootstrap", "export", out], &["shelf-life", "--stored", "a.txt"], &["run", program], &["agent", "list files"],
        &["agent", "store", file], &["serve", "--port", "19196"],
    ];
    let (before, new) = (contents(&pool), dir.join("new"));
    for command in commands {
        for pool in [&pool, &new] {
            let (ok, said) = with_key(pool, command);
            assert!(!ok && said.contains("not encrypted") && said.contains("replaced") && said.contains("leave out --pool-key") && said.contains("encrypt-pool"), "{command:?}: {said}");
            assert!(!said.contains("a stranger's") && !said.contains("a.txt ("), "{command:?}: {said}");
        }
        assert_eq!(contents(&pool), before, "{command:?} changed the pool");
        assert!(!new.exists() && !dir.join("out").exists(), "{command:?} wrote something");
    }

    // The variable may stand for several pools.
    let with_variable = |pool: &std::path::Path, args: &[&str]| {
        let out = Command::new(nucle_cli_bin()).env("NUCLEOS_POOL_PASSPHRASE", KEY).arg("--pool-dir").arg(pool).args(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    for args in [&["retrieve", "a.txt"][..], &["--json", "list"], &["store", file], &["audit"]] {
        let (ok, printed, said) = with_variable(&planted, args);
        assert!(ok && said.contains("Warning") && said.contains("not encrypted") && said.contains("replaced"), "{args:?}: {said}");
        assert!(!printed.contains("Warning"), "{args:?}: {printed}");
    }
    // Both ways on, and commands that no pool is used in.
    assert!(with_key(&planted, &["encrypt-pool"]).0 && with_key(&planted, &["list"]).0);
    assert!(with_key(&new, &["encrypt-pool"]).0 && with_key(&new, &["store", file]).0);
    assert!(with_key(&dir.join("none"), &["check", program]).0 && with_key(&dir.join("none"), &["encode", file]).0);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A release up to v0.1.98 that was cut off in `encrypt-pool` left the key and a
/// plain state, and no word of it. The refusal says what to do, and that does it.
#[test]
fn a_pool_an_older_release_left_half_encrypted_is_finished_on_the_owners_word() {
    let dir = scratch_dir("finish");
    let _ = std::fs::remove_dir_all(&dir);
    let pool = pool_with(&dir, "pool", "a.txt", "alpha");
    let plain = std::fs::read(pool.join("state.json")).unwrap();
    assert!(with_key(&pool, &["encrypt-pool"]).0);
    std::fs::write(pool.join("state.json"), &plain).unwrap();
    let (ok, said) = with_key(&pool, &["retrieve", "a.txt"]);
    assert!(!ok && said.contains("`nucle encrypt-pool --finish`"), "{said}");
    let (ok, said) = with_key(&pool, &["encrypt-pool", "--finish"]);
    assert!(ok && said.contains("1 file(s)"), "{said}");
    let (ok, said) = with_key(&pool, &["retrieve", "a.txt"]);
    assert!(ok && said.contains("alpha") && !said.contains("Warning"), "{said}");
    assert!(!std::fs::read(pool.join("state.json")).unwrap().windows(5).any(|bytes| bytes == b"a.txt"));
    let (ok, said) = with_key(&pool, &["encrypt-pool", "--finish"]);
    assert!(!ok && said.contains("nothing to finish"), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Without `key.json` and its copy nothing opens an encrypted pool. It was said
/// that the state does not parse, at line 1 column 1.
#[test]
fn a_missing_key_is_said_to_be_missing() {
    let dir = scratch_dir("no_key");
    let _ = std::fs::remove_dir_all(&dir);
    let pool = pool_with(&dir, "pool", "a.txt", "alpha");
    assert!(with_key(&pool, &["encrypt-pool"]).0);
    for key in ["key.json", "key.json.previous"] {
        std::fs::remove_file(pool.join(key)).unwrap();
    }
    let without = |args: &[&str]| {
        let out = Command::new(nucle_cli_bin()).arg("--pool-dir").arg(&pool).args(args).output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    let file = dir.join("a.txt");
    let before = std::fs::read(pool.join("state.json")).unwrap();
    for args in [&["list"][..], &["store", file.to_str().unwrap()], &["encrypt-pool"]] {
        for (ok, said) in [with_key(&pool, args), without(args)] {
            if args[0] == "encrypt-pool" && said.contains("requires a passphrase") {
                continue;
            }
            assert!(!ok && said.contains("key.json") && said.contains("missing") && !said.contains("does not parse"), "{args:?}: {said}");
        }
    }
    assert_eq!(std::fs::read(pool.join("state.json")).unwrap(), before);
    assert!(!pool.join("key.json").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
