//! Proves the hierarchical, path-like namespace: storing under a
//! relative path like "docs/readme.txt" doesn't collide
//! with "downloads/readme.txt", and `nucle list <prefix>` filters by it.
//! Spawns the real, compiled `nucle-cli` binary (`CARGO_BIN_EXE_nucle-cli`).

use std::path::PathBuf;
use std::process::Command;

fn nucle_cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nucle-cli")
}

fn scratch_dir(name: &str) -> PathBuf {
    std::env::temp_dir().join(format!("nucle_cli_namespace_test_{}_{}", name, std::process::id()))
}

#[test]
fn same_leaf_name_under_different_prefixes_stores_and_lists_independently() {
    let pool_dir = scratch_dir("pool");
    let src_dir = scratch_dir("src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(src_dir.join("docs")).unwrap();
    std::fs::create_dir_all(src_dir.join("downloads")).unwrap();
    std::fs::write(src_dir.join("docs/readme.txt"), b"the docs one").unwrap();
    std::fs::write(src_dir.join("downloads/readme.txt"), b"the downloads one").unwrap();

    // Run with the source directory as cwd, so the relative
    // "docs/readme.txt" argument keeps its directory prefix as given.
    for rel in ["docs/readme.txt", "downloads/readme.txt"] {
        let store = Command::new(nucle_cli_bin())
            .current_dir(&src_dir)
            .arg("--pool-dir").arg(&pool_dir)
            .arg("store").arg(rel)
            .arg("--redundancy").arg("1")
            .output()
            .expect("failed to spawn nucle-cli for store");
        assert!(store.status.success(), "store {} failed: {}", rel, String::from_utf8_lossy(&store.stderr));
    }

    let list_docs = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("list").arg("docs/")
        .output()
        .expect("failed to spawn nucle-cli for list");
    assert!(list_docs.status.success());
    let stdout = String::from_utf8_lossy(&list_docs.stdout);
    assert!(stdout.contains("docs/readme.txt"), "list docs/ output: {}", stdout);
    assert!(!stdout.contains("downloads/readme.txt"), "list docs/ should not show downloads/readme.txt: {}", stdout);

    let retrieve_docs = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("retrieve").arg("docs/readme.txt")
        .output()
        .expect("failed to spawn nucle-cli for retrieve");
    assert!(retrieve_docs.status.success());
    assert!(String::from_utf8_lossy(&retrieve_docs.stdout).contains("the docs one"));

    let retrieve_downloads = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("retrieve").arg("downloads/readme.txt")
        .output()
        .expect("failed to spawn nucle-cli for retrieve");
    assert!(retrieve_downloads.status.success());
    assert!(String::from_utf8_lossy(&retrieve_downloads.stdout).contains("the downloads one"));

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

#[test]
fn an_absolute_source_path_still_stores_under_its_bare_leaf_name() {
    let pool_dir = scratch_dir("abs_pool");
    let src_dir = scratch_dir("abs_src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&src_dir).unwrap();
    let abs_source = src_dir.join("bare.txt");
    std::fs::write(&abs_source, b"bare filename test").unwrap();
    assert!(abs_source.is_absolute());

    let store = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("store").arg(&abs_source)
        .arg("--redundancy").arg("1")
        .output()
        .expect("failed to spawn nucle-cli for store");
    assert!(store.status.success());

    // Stored under "bare.txt", not the full absolute path.
    let retrieve = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("retrieve").arg("bare.txt")
        .output()
        .expect("failed to spawn nucle-cli for retrieve");
    assert!(retrieve.status.success(), "retrieve failed: {}", String::from_utf8_lossy(&retrieve.stderr));
    assert!(String::from_utf8_lossy(&retrieve.stdout).contains("bare filename test"));

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

#[test]
fn list_with_no_prefix_shows_everything() {
    let pool_dir = scratch_dir("list_all_pool");
    let src_dir = scratch_dir("list_all_src");
    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::write(src_dir.join("only.txt"), b"only file").unwrap();

    let store = Command::new(nucle_cli_bin())
        .current_dir(&src_dir)
        .arg("--pool-dir").arg(&pool_dir)
        .arg("store").arg("only.txt")
        .arg("--redundancy").arg("1")
        .output()
        .expect("failed to spawn nucle-cli for store");
    assert!(store.status.success());

    let list = Command::new(nucle_cli_bin())
        .arg("--pool-dir").arg(&pool_dir)
        .arg("list")
        .output()
        .expect("failed to spawn nucle-cli for list");
    assert!(list.status.success());
    assert!(String::from_utf8_lossy(&list.stdout).contains("only.txt"));

    let _ = std::fs::remove_dir_all(&pool_dir);
    let _ = std::fs::remove_dir_all(&src_dir);
}

/// A pool directory and a folder with `sub/a.txt` in it, to run `nucle` in.
struct Place {
    dir: PathBuf,
}

impl Place {
    fn new(name: &str) -> Self {
        let dir = scratch_dir(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        Self { dir }
    }

    fn write(&self, content: &str) {
        std::fs::write(self.dir.join("sub").join("a.txt"), content).unwrap();
    }

    /// What it printed, and what it said besides.
    fn run(&self, args: &[&str]) -> (String, String) {
        let out = Command::new(nucle_cli_bin()).current_dir(&self.dir).args(["--pool-dir", "pool"]).args(args).output().unwrap();
        let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
        (text(&out.stdout), text(&out.stderr))
    }

    fn names(&self) -> Vec<String> {
        let files: serde_json::Value = serde_json::from_str(&self.run(&["--json", "list"]).0).unwrap();
        files.as_array().unwrap().iter().map(|file| file["filename"].as_str().unwrap().to_string()).collect()
    }

    /// Gives the files other names in the pool, as an older release did.
    fn rename_in_the_state(&self, renames: &[(&str, &str)]) {
        let path = self.dir.join("pool").join("state.json");
        let mut state = std::fs::read_to_string(&path).unwrap();
        for (from, to) in renames {
            let (from, to) = (serde_json::to_string(from).unwrap(), serde_json::to_string(to).unwrap());
            assert!(state.contains(&from), "{from}");
            state = state.replace(&from, &to);
        }
        // Without the checksum, as releases up to v0.1.97 saved it.
        let unsealed: String = state.lines().filter(|line| !line.trim_start().starts_with("\"sha256\"")).collect::<Vec<_>>().join("\n");
        std::fs::write(&path, unsealed).unwrap();
        // The log has a file by the name it was stored under, or renamed to.
        let path = self.dir.join("pool").join("audit.log");
        let events = std::fs::read_to_string(&path).unwrap();
        let renamed = events.lines().map(|line| {
            let mut event: serde_json::Value = serde_json::from_str(line).unwrap();
            for (from, to) in renames {
                if event["filename"] == *from {
                    event["filename"] = (*to).into();
                }
                event["detail"] = event["detail"].as_str().unwrap().replace(&format!("renamed to '{from}'"), &format!("renamed to '{to}'")).into();
            }
            format!("{event}\n")
        });
        std::fs::write(&path, renamed.collect::<String>()).unwrap();
    }
}

/// `./sub/a.txt` was a file of its own beside `sub/a.txt`, and one that
/// `restore` would not write.
#[test]
fn one_path_written_in_two_ways_is_one_file() {
    let place = Place::new("dots");
    for (i, path) in ["sub/a.txt", "./sub/a.txt", "sub//a.txt", "sub/./a.txt", "sub/../sub/a.txt"].iter().enumerate() {
        place.write(&format!("content {i}"));
        place.run(&["store", path]);
        assert_eq!(place.names(), ["sub/a.txt"], "{path}");
        assert_eq!(place.run(&["retrieve", "sub/a.txt"]).0, format!("content {i}"));
    }
    assert_eq!(place.run(&["retrieve", "./sub/a.txt", "--version", "2"]).0, "content 1");
    // A pool that has the file under the other spelling goes on with that.
    place.rename_in_the_state(&[("sub/a.txt", "./sub/a.txt")]);
    assert_eq!(place.run(&["retrieve", "sub/a.txt"]).0, "content 4");
    place.write("content 5");
    place.run(&["store", "sub/a.txt"]);
    assert_eq!(place.names(), ["./sub/a.txt"]);
    assert_eq!(place.run(&["retrieve", "./sub/a.txt"]).0, "content 5");
    let _ = std::fs::remove_dir_all(&place.dir);
}

/// Two files that an older release kept under two spellings of one path. `store`
/// under the one wrote a version of the other, and `retrieve` of it gave what was
/// there before. The exact name comes first in every command.
#[test]
fn a_name_that_is_there_exactly_is_the_one_that_is_meant() {
    let place = Place::new("exact");
    for (content, name) in [("one", "other.txt"), ("two", "sub/a.txt")] {
        place.write(content);
        place.run(&["store", "sub/a.txt"]);
        place.run(&["rename", "sub/a.txt", name]);
    }
    let odd = if cfg!(windows) { "sub\\a.txt" } else { "./sub/a.txt" };
    place.rename_in_the_state(&[("other.txt", odd)]);
    let content = |name: &str| place.run(&["retrieve", name]).0;
    let versions = |name: &str| place.run(&["--json", "history", name]).0.matches("\"version\"").count();
    assert_eq!((content(odd), content("sub/a.txt")), ("one".to_string(), "two".to_string()));

    for (i, store) in [&["store", odd][..], &["agent", "store", odd], &["agent", &format!("store {odd} as {odd}")]].iter().enumerate() {
        let new = format!("newer {i}");
        place.write(&new);
        place.run(store);
        assert_eq!((content(odd), content("sub/a.txt")), (new.clone(), "two".to_string()), "{store:?}");
        assert!(place.run(&["agent", "retrieve", odd]).0.contains(&new), "{store:?}");
        assert_eq!((versions(odd), versions("sub/a.txt")), (i + 2, 1), "{store:?}");
    }
    place.run(&["migrate", odd, "--codec", "hedges"]);
    place.run(&["agent", &format!("migrate {odd} to yin-yang")]);
    assert_eq!((versions(odd), versions("sub/a.txt")), (6, 1));
    place.write("three");
    place.run(&["store", "sub/a.txt"]);
    // Neither is there by this one, so it is the usual spelling.
    assert_eq!((content(odd), content("sub/a.txt"), content("sub//a.txt")), ("newer 2".to_string(), "three".to_string(), "three".to_string()));
    place.run(&["delete", odd, "--confirm"]);
    assert_eq!(place.names(), ["sub/a.txt"]);
    let _ = std::fs::remove_dir_all(&place.dir);
}

/// A pool of an older release can have two files under two spellings of a path.
/// `delete in/a.txt`, given twice, took the second one away as well.
#[test]
fn a_command_that_changes_a_file_does_not_take_another_for_it() {
    let two = |name: &str| {
        let place = Place::new(name);
        for (content, name) in [("one", "other.txt"), ("two", "sub/a.txt")] {
            place.write(content);
            place.run(&["store", "sub/a.txt"]);
            place.run(&["rename", "sub/a.txt", name]);
        }
        place.rename_in_the_state(&[("other.txt", "sub//a.txt")]);
        place
    };
    let refused = |place: &Place, args: &[&str], parts: &[&str]| {
        let before = std::fs::read(place.dir.join("pool").join("state.json")).unwrap();
        let out = Command::new(nucle_cli_bin()).current_dir(&place.dir).args(["--pool-dir", "pool"]).args(args).output().unwrap();
        let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(!out.status.success() && parts.iter().all(|part| said.contains(part)), "{args:?}: {said}");
        assert!(std::fs::read(place.dir.join("pool").join("state.json")).unwrap() == before, "{args:?}: {said}");
    };
    let changes = |name: &'static str| -> Vec<Vec<String>> {
        let sentence = |text: String| vec!["agent".to_string(), text, "--confirm".to_string()];
        let words = |words: &[&str]| words.iter().map(ToString::to_string).collect::<Vec<_>>();
        vec![
            words(&["delete", name, "--confirm"]),
            words(&["rename", name, "new.txt"]),
            words(&["migrate", name, "--codec", "hedges"]),
            words(&["extend-fountain", name, "--droplets", "5"]),
            sentence(format!("delete {name}")),
            sentence(format!("migrate {name} to hedges")),
        ]
    };

    // Neither is called that, and both can be meant.
    let place = two("either");
    for args in changes("./sub/a.txt") {
        refused(&place, &args.iter().map(String::as_str).collect::<Vec<_>>(), &["'sub/a.txt'", "'sub//a.txt'", "exact"]);
    }
    // The one that was called that is gone.
    for gone in [&["delete", "sub/a.txt", "--confirm"][..], &["rename", "sub/a.txt", "moved.txt"], &["agent", "delete sub/a.txt", "--confirm"]] {
        let place = two("gone");
        place.run(gone);
        for name in ["sub/a.txt", "./sub/a.txt"] {
            for args in changes(name) {
                refused(&place, &args.iter().map(String::as_str).collect::<Vec<_>>(), &["'sub//a.txt'", "exact"]);
            }
        }
        // To read it, any spelling will do. By its own name it can be changed.
        assert_eq!(place.run(&["retrieve", "sub/a.txt"]).0, "one");
        place.run(&["migrate", "sub//a.txt", "--codec", "hedges"]);
        place.run(&["delete", "sub//a.txt", "--confirm"]);
        assert!(!place.names().contains(&"sub//a.txt".to_string()));
        let _ = std::fs::remove_dir_all(&place.dir);
    }
    let _ = std::fs::remove_dir_all(&place.dir);
}

/// A path that leaves the folder is called by its last part, like one from the
/// root. It was kept whole, and `restore` would not write such a file.
#[test]
fn a_file_from_outside_is_called_by_the_last_part_of_its_path() {
    let place = Place::new("outside");
    let inside = |args: &[&str]| {
        let out = Command::new(nucle_cli_bin()).current_dir(place.dir.join("sub")).args(["--pool-dir", "../pool"]).args(args).output().unwrap();
        (out.status.success(), format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)))
    };
    let done = |args: &[&str]| {
        let (ok, said) = inside(args);
        assert!(ok, "{args:?}: {said}");
        said
    };
    std::fs::write(place.dir.join("report.bin"), "from above").unwrap();
    std::fs::write(place.dir.join("other.bin"), "another").unwrap();
    // Only Windows takes a path through a folder that is not there.
    std::fs::create_dir_all(place.dir.join("sub/x")).unwrap();
    assert!(done(&["store", "../report.bin"]).contains("'report.bin'"));
    done(&["store", "x/../../other.bin"]);
    done(&["agent", "store ../report.bin"]);
    done(&["agent", "store ../report.bin as ../../named.bin"]);
    assert_eq!(place.names(), ["named.bin", "other.bin", "report.bin"]);
    // Another file could be meant by that path, so nothing is done to this one.
    for args in [&["delete", "../report.bin", "--confirm"][..], &["retrieve", "../report.bin"], &["agent", "delete ../report.bin", "--confirm"]] {
        let (ok, said) = inside(args);
        assert!(!ok && said.contains("not found") && said.contains("the pool has 'report.bin'"), "{args:?}: {said}");
    }

    for (new, name) in [("/abs.txt", "abs.txt"), ("../up.txt", "up.txt"), ("a/../../b.txt", "b.txt"), ("./c.txt", "c.txt")] {
        done(&["rename", "named.bin", new]);
        assert_eq!(place.names().iter().find(|other| !["other.bin", "report.bin"].contains(&other.as_str())).unwrap(), name, "{new}");
        done(&["rename", name, "named.bin"]);
    }
    for new in [".", "..", "../..", "/", "", "a/..", "./"] {
        let (ok, said) = inside(&["rename", "named.bin", new]);
        assert!(!ok && said.contains("Rename failed"), "{new:?}: {said}");
        if !new.is_empty() {
            let (ok, said) = inside(&["agent", &format!("store the text \"x\" as \"{new}\"")]);
            assert!(!ok, "{new:?}: {said}");
        }
    }
    assert_eq!(place.names(), ["named.bin", "other.bin", "report.bin"]);

    // A name that an older release kept is a name.
    place.rename_in_the_state(&[("other.bin", "../old.bin")]);
    std::fs::write(place.dir.join("old.bin"), "newer").unwrap();
    assert!(done(&["retrieve", "../old.bin"]).contains("another"));
    done(&["store", "../old.bin"]);
    done(&["migrate", "../old.bin", "--codec", "hedges"]);
    assert_eq!(place.names(), ["../old.bin", "named.bin", "report.bin"]);
    done(&["bootstrap", "export", "all.fasta"]);
    done(&["restore", "all.fasta", "--out", "back"]);
    assert_eq!(std::fs::read(place.dir.join("sub").join("back").join("_up").join("old.bin")).unwrap(), b"newer");
    done(&["rename", "../old.bin", "old.bin"]);
    assert_eq!(place.names(), ["named.bin", "old.bin", "report.bin"]);
    let _ = std::fs::remove_dir_all(&place.dir);
}

/// The archive header has room for 255 bytes of a name. `rename` took a longer
/// one, and then the whole pool could not be exported any more.
#[test]
fn a_name_is_not_longer_than_the_archive_header_can_hold() {
    let place = Place::new("long");
    place.write("content");
    place.run(&["store", "sub/a.txt"]);
    place.run(&["store", "sub/a.txt"]);
    let refused = |args: &[&str]| {
        let out = Command::new(nucle_cli_bin()).current_dir(&place.dir).args(["--pool-dir", "pool"]).args(args).output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(!out.status.success() && said.contains("255 bytes"), "{args:?}: {said}");
    };
    // By bytes: these are 128 letters, and 256 bytes.
    let (long, wide, longest) = ("n".repeat(256), "\u{e9}".repeat(128), "m".repeat(255));
    for name in [&long, &wide] {
        refused(&["rename", "sub/a.txt", name]);
        refused(&["agent", &format!("store sub/a.txt as \"{name}\"")]);
        refused(&["agent", &format!("store the text \"x\" as \"{name}\"")]);
    }
    assert_eq!(place.names(), ["sub/a.txt"]);
    // A path of a program is kept under its pool's name.
    let folder = "f".repeat(120);
    std::fs::create_dir_all(place.dir.join(&folder).join(&folder)).unwrap();
    for (leaf, ok) in [("1234567.txt", true), ("12345678.txt", false)] {
        let path = format!("{folder}/{folder}/{leaf}");
        std::fs::write(place.dir.join(&folder).join(&folder).join(leaf), "x").unwrap();
        std::fs::write(place.dir.join("p.nsl"), format!("pool p: DnaPool {{ codec: Hedges, redundancy: 2x, profile: Twist }}\nstore \"{path}\" into p\n")).unwrap();
        assert_eq!(format!("p/{path}").len() <= 255, ok);
        if ok { drop(place.run(&["run", "p.nsl"])) } else { refused(&["run", "p.nsl"]) }
        if ok { drop(place.run(&["store", &path])) }
    }
    place.run(&["rename", "sub/a.txt", &longest]);
    assert_eq!(place.run(&["retrieve", &longest]).0, "content");
    place.run(&["bootstrap", "export", "all.fasta"]);
    for more in [&[][..], &["--force"]] {
        place.run(&[&["restore", "all.fasta", "--out", "back"], more].concat());
        assert_eq!(std::fs::read(place.dir.join("back").join(&longest)).unwrap(), b"content", "{more:?}");
    }

    // One that an older release took is exported around, and gets a name.
    place.rename_in_the_state(&[(&longest, &long)]);
    let out = Command::new(nucle_cli_bin()).current_dir(&place.dir).args(["--pool-dir", "pool", "bootstrap", "export", "rest.fasta"]).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(!out.status.success() && said.contains(&long) && said.contains("nucle") && said.contains("rename"), "{said}");
    let listed: serde_json::Value = serde_json::from_str(&place.run(&["--json", "bootstrap", "inspect", "rest.fasta"]).0).unwrap();
    assert!(listed.to_string().contains("1234567.txt") && !listed.to_string().contains(&long), "{listed}");
    refused(&["migrate", &long, "--codec", "hedges"]);
    place.run(&["rename", &long, "short.txt"]);
    place.run(&["bootstrap", "export", "again.fasta"]);
    assert_eq!(place.run(&["retrieve", "short.txt"]).0, "content");
    let _ = std::fs::remove_dir_all(&place.dir);
}

/// Windows takes both separators, so `store sub\a.txt` and `store sub/a.txt`
/// are of one file. They were two in the pool, and `retrieve` of the one gave
/// what had been stored before the other.
#[cfg(windows)]
#[test]
fn both_separators_are_one_name_on_windows() {
    let place = Place::new("separators");
    place.write("older");
    place.run(&["store", "sub\\a.txt"]);
    place.write("newer");
    place.run(&["store", "sub/a.txt"]);
    assert_eq!(place.names(), ["sub/a.txt"]);
    for name in ["sub\\a.txt", "sub/a.txt", ".\\sub\\a.txt"] {
        assert_eq!(place.run(&["retrieve", name]).0, "newer", "{name}");
        assert!(place.run(&["history", name]).0.contains('2'), "{name}");
    }
    assert!(place.run(&["list", "sub\\"]).0.contains("sub/a.txt"));
    place.run(&["migrate", "sub\\a.txt", "--codec", "hedges"]);
    place.run(&["rename", "sub\\a.txt", "other\\b.txt"]);
    assert_eq!(place.names(), ["other/b.txt"]);
    place.run(&["delete", "other\\b.txt", "--confirm"]);
    assert!(place.names().is_empty());
    let _ = std::fs::remove_dir_all(&place.dir);
}

/// The pools older releases made on Windows stay readable, also one that has a
/// file under each spelling.
#[cfg(windows)]
#[test]
fn a_pool_with_backslashes_in_its_names_is_read_and_written() {
    let place = Place::new("backslashes");
    place.write("first");
    place.run(&["store", "sub/a.txt"]);
    place.rename_in_the_state(&[("sub/a.txt", "sub\\a.txt")]);
    for name in ["sub\\a.txt", "sub/a.txt"] {
        assert_eq!(place.run(&["retrieve", name]).0, "first", "{name}");
    }
    assert!(place.run(&["list", "sub/"]).0.contains("sub\\a.txt"));
    place.write("second");
    place.run(&["store", "sub/a.txt"]);
    assert_eq!(place.names(), ["sub\\a.txt"]);
    assert_eq!(place.run(&["retrieve", "sub/a.txt"]).0, "second");

    // Two files that one path means: each is the one it is called, and the
    // other is named.
    place.write("third");
    std::fs::copy(place.dir.join("sub").join("a.txt"), place.dir.join("sub").join("c.txt")).unwrap();
    place.run(&["store", "sub/c.txt"]);
    place.rename_in_the_state(&[("sub/c.txt", "sub/a.txt")]);
    for (name, content, other) in [("sub\\a.txt", "second", "sub/a.txt"), ("sub/a.txt", "third", "sub\\a.txt")] {
        let (printed, said) = place.run(&["retrieve", name]);
        assert_eq!(printed, content, "{name}");
        assert!(said.contains(&format!("'{other}'")), "{said}");
    }
    let _ = std::fs::remove_dir_all(&place.dir);
}
