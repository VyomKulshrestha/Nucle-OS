//! `nucle agent`: a sentence is done as it is said, or not at all.

use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const README: &str = "# Readme\nLine two.\n";
const PHOTO: [u8; 12] = [0xff, 0xd8, 0xff, 0xe0, 0, 16, b'J', b'F', b'I', b'F', 0, 0xfe];

/// A folder with files in it and no pool yet.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("nucle_cli_agent_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("docs")).unwrap();
    for (name, bytes) in [("readme.txt", README.as_bytes()), ("one.txt", b"the first file"), ("two.txt", b"the second file"), ("my notes.txt", b"notes"), ("docs/plan.md", b"a plan"), ("photo.jpg", &PHOTO)] {
        std::fs::write(dir.join(name), bytes).unwrap();
    }
    dir
}

fn nucle(dir: &Path, args: &[&str]) -> Output {
    let clean = ["NUCLEOS_POOL_DIR", "NUCLEOS_TENANT", "NUCLEOS_POOL_PASSPHRASE"];
    let mut command = Command::new(env!("CARGO_BIN_EXE_nucle-cli"));
    clean.iter().for_each(|name| {
        command.env_remove(name);
    });
    command.current_dir(dir).args(args).output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// What `args` print, and that they succeed.
fn done(dir: &Path, args: &[&str]) -> String {
    let out = nucle(dir, args);
    assert!(out.status.success(), "{args:?}: {}{}", text(&out.stdout), text(&out.stderr));
    text(&out.stdout)
}

/// What `args` say when they fail, and that they do, with exit code 1.
fn refused(dir: &Path, args: &[&str]) -> String {
    let out = nucle(dir, args);
    assert_eq!(out.status.code(), Some(1), "{args:?}: {}{}", text(&out.stdout), text(&out.stderr));
    text(&out.stderr)
}

/// The files in the pool, with their bytes and how many versions they have.
fn pool(dir: &Path) -> BTreeMap<String, (Vec<u8>, usize)> {
    let files: Value = serde_json::from_str(&done(dir, &["--json", "list"])).unwrap();
    files.as_array().unwrap().iter().map(|file| {
        let name = file["filename"].as_str().unwrap();
        let versions: Value = serde_json::from_str(&done(dir, &["--json", "history", name])).unwrap();
        (name.to_string(), (nucle(dir, &["retrieve", name]).stdout, versions.as_array().unwrap().len()))
    }).collect()
}

/// The codec of a stored file and its parity strands.
fn stored(dir: &Path, name: &str) -> (String, u64) {
    let files: Value = serde_json::from_str(&done(dir, &["--json", "list"])).unwrap();
    let file = files.as_array().unwrap().iter().find(|file| file["filename"] == name).unwrap();
    (file["codec"].as_str().unwrap().to_string(), file["parity_strands"].as_u64().unwrap())
}

fn holds(dir: &Path) -> Vec<(String, String)> {
    pool(dir).into_iter().map(|(name, (bytes, _))| (name, text(&bytes))).collect()
}

fn one(name: &str, bytes: &str) -> Vec<(String, String)> {
    vec![(name.to_string(), bytes.to_string())]
}

#[test]
fn a_file_is_stored_with_what_is_in_it() {
    let dir = scratch("store");
    let says = done(&dir, &["agent", "store readme.txt with 3x redundancy"]);
    assert_eq!(holds(&dir), one("readme.txt", README));
    assert!(says.contains(&format!("{} bytes", README.len())) && says.contains("from the file 'readme.txt'") && says.contains("3 parity"), "{says}");

    // As `nucle store` does: a path in the folder is the name, and of one from
    // the root the last part is.
    done(&dir, &["agent", "please save docs/plan.md in the pool."]);
    done(&dir, &["agent", &format!("store \"{}\"", dir.join("one.txt").display())]);
    done(&dir, &["agent", "store \"my notes.txt\" using the yin-yang codec and 4 parity strands"]);
    done(&dir, &["agent", "store", "two.txt", "as", "second.txt", "with", "codec", "fountain"]);
    // The shell takes the quotes away.
    done(&dir, &["agent", "store", "my notes.txt"]);
    let names: Vec<String> = pool(&dir).into_keys().collect();
    assert_eq!(names, ["docs/plan.md", "my notes.txt", "one.txt", "readme.txt", "second.txt"]);
    assert_eq!((stored(&dir, "readme.txt"), stored(&dir, "second.txt")), (("ternary-rotating-cipher".to_string(), 3), ("dna-fountain".to_string(), 2)));
    assert_eq!((stored(&dir, "my notes.txt"), pool(&dir)["my notes.txt"].1), (("ternary-rotating-cipher".to_string(), 2), 2));
    let first: Value = serde_json::from_str(&done(&dir, &["--json", "history", "my notes.txt"])).unwrap();
    assert_eq!(first[0]["codec"], "yin-yang", "{first}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// No file, no store; the sentence is not a file either.
#[test]
fn words_of_the_sentence_are_not_stored_for_the_file() {
    let dir = scratch("words");
    for (sentence, says) in [
        ("save one.txt with the data of the report", "with the data of the report"),
        ("store one.txt data hello", "data hello"),
        ("store one.txt with content from two.txt", "with content from two.txt"),
        ("store none.txt", "none.txt"),
        ("store none.txt with 3x redundancy", "none.txt"),
        ("store docs/", "docs/"),
        ("store last year's medical archive with 3x redundancy", "last year's medical archive"),
        ("write \"hello\" to note.txt", "store the text"),
    ] {
        let why = refused(&dir, &["agent", sentence]);
        assert!(why.contains(says), "{sentence}: {why}");
        assert!(!dir.join(".nucleos").exists(), "{sentence}: {:?}", holds(&dir));
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_text_is_stored_when_it_is_quoted_and_the_sentence_says_so() {
    let dir = scratch("text");
    let says = done(&dir, &["agent", "store the text \"Hello, not a file.\" as note.txt"]);
    assert_eq!(holds(&dir), one("note.txt", "Hello, not a file."));
    assert!(says.contains("18 bytes") && says.contains("text in the sentence"), "{says}");
    // One in the folder with that name is not what is meant.
    for sentence in ["store one.txt data \"typed\"", "save one.txt containing 'typed'", "store one.txt with the text: \"typed\"", "store the content “typed” in one.txt with 3x redundancy"] {
        done(&dir, &["agent", sentence]);
        assert_eq!(pool(&dir)["one.txt"].0, b"typed", "{sentence}");
        done(&dir, &["delete", "one.txt", "--confirm"]);
    }
    let why = refused(&dir, &["agent", "store the text \"typed\""]);
    assert!(why.contains("name"), "{why}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_file_is_shown_if_it_is_text_and_written_where_the_sentence_says() {
    let dir = scratch("retrieve");
    for file in ["readme.txt", "photo.jpg"] {
        done(&dir, &["store", file]);
    }
    let shown = done(&dir, &["agent", "retrieve readme.txt"]);
    assert!(shown.contains(README), "{shown}");
    let why = refused(&dir, &["agent", "retrieve photo.jpg"]);
    assert!(why.contains("12 bytes that are not text") && why.contains("retrieve photo.jpg to "), "{why}");

    let says = done(&dir, &["agent", "retrieve photo.jpg to copy.jpg"]);
    assert_eq!(std::fs::read(dir.join("copy.jpg")).unwrap(), PHOTO);
    assert!(says.contains("copy.jpg") && says.contains("12 bytes"), "{says}");

    // One that is there stays, unless the sentence says otherwise.
    for sentence in ["retrieve readme.txt to copy.jpg", "get readme.txt and save it as copy.jpg"] {
        let why = refused(&dir, &["agent", sentence]);
        assert!(why.contains("'copy.jpg' exists") && why.contains("and replace it"), "{why}");
        assert_eq!(std::fs::read(dir.join("copy.jpg")).unwrap(), PHOTO);
    }
    done(&dir, &["agent", "retrieve readme.txt to copy.jpg and replace it"]);
    assert_eq!(text(&std::fs::read(dir.join("copy.jpg")).unwrap()), README);

    // The pool's own files are not replaced, whatever it says.
    let why = refused(&dir, &["agent", "retrieve readme.txt to .nucleos/state.json and replace it"]);
    assert!(why.contains("a pool is kept in"), "{why}");
    assert_eq!(pool(&dir).len(), 2);
    let why = refused(&dir, &["agent", "retrieve missing.txt"]);
    assert!(why.contains("missing.txt") && why.contains("not found"), "{why}");
    std::fs::remove_dir_all(dir).unwrap();
}

/// It takes every version with it, so it asks for what `nucle delete` asks for.
#[test]
fn a_delete_is_of_the_one_file_that_is_named_and_asks_first() {
    let dir = scratch("delete");
    for file in ["one.txt", "two.txt", "one.txt", "my notes.txt"] {
        done(&dir, &["store", file]);
    }
    let all = pool(&dir);
    assert_eq!(all["one.txt"].1, 2);
    let why = refused(&dir, &["agent", "delete one.txt"]);
    assert!(why.contains("'one.txt' and every stored version") && why.contains("no way back") && why.contains("--confirm"), "{why}");
    for sentence in [
        "don't delete one.txt", "do not delete one.txt", "never remove one.txt", "delete one.txt and two.txt", "delete one.txt, two.txt", "delete everything",
        "delete all files", "delete *.txt", "delete my notes.txt", "delete the old one.txt", "delete version 1 of one.txt", "delete one.txt unless two.txt is there",
        "delete missing.txt", "delete", "delete one", "delete one.txt then store it again", "one.txt delete", "read one.txt and delete it", "delete all but one.txt",
        "undo delete one.txt", "delete the copy of one.txt", "store one.txt and delete two.txt",
    ] {
        let why = refused(&dir, &["agent", sentence, "--confirm"]);
        assert!(!why.is_empty(), "{sentence}");
        assert_eq!(pool(&dir), all, "{sentence}: {why}");
    }
    // The word confirms where it stands by itself at the end, and is a part of
    // the name or the text that it belongs to.
    for words in [vec!["delete one.txt--confirm"], vec!["delete", "one.txt--confirm"], vec!["delete \"one.txt --confirm\""], vec!["delete one.txt --confirm now"], vec!["delete --confirm one.txt"], vec!["delete one.txt -- confirm"]] {
        let why = refused(&dir, &[&["agent"], words.as_slice()].concat());
        assert_eq!(pool(&dir), all, "{words:?}: {why}");
    }
    let says = done(&dir, &["agent", "delete one.txt", "--confirm"]);
    assert!(says.contains("2 version(s)"), "{says}");
    done(&dir, &["agent", "remove \"my notes.txt\" and all its versions --confirm"]);
    assert_eq!(pool(&dir).into_keys().collect::<Vec<_>>(), ["two.txt"]);
    std::fs::remove_dir_all(dir).unwrap();
}

/// A sentence and a command mean the same file, however its path is written.
#[test]
fn a_file_is_found_by_any_spelling_of_its_path() {
    let dir = scratch("spelling");
    // Windows has one more.
    let spellings: &[&str] = if cfg!(windows) { &["docs/plan.md", "./docs/plan.md", "docs//plan.md", "docs\\plan.md", ".\\docs\\plan.md"] } else { &["docs/plan.md", "./docs/plan.md", "docs//plan.md"] };
    for (i, path) in spellings.iter().enumerate() {
        std::fs::write(dir.join("docs/plan.md"), format!("plan {i}")).unwrap();
        // One by a sentence, the next by a command.
        if i % 2 == 0 { done(&dir, &["agent", &format!("store {path}")]) } else { done(&dir, &["store", path]) };
        assert_eq!(pool(&dir), BTreeMap::from([("docs/plan.md".to_string(), (format!("plan {i}").into_bytes(), i + 1))]), "{path}");
    }
    let versions = spellings.len();
    for (i, path) in spellings.iter().enumerate() {
        let last = format!("plan {}", versions - 1);
        assert!(done(&dir, &["agent", &format!("retrieve {path}")]).contains(&last), "{path}");
        done(&dir, &["agent", &format!("retrieve \"{path}\" to copy{i}.md")]);
        assert_eq!(std::fs::read_to_string(dir.join(format!("copy{i}.md"))).unwrap(), last);
        done(&dir, &["agent", &format!("migrate {path} to {}", ["hedges", "ternary"][i % 2])]);
        assert_eq!(pool(&dir)["docs/plan.md"].1, versions + i + 1, "{path}");
    }
    // A name that is given for the file is one of them as well.
    done(&dir, &["agent", "store one.txt as ./docs//one.txt"]);
    done(&dir, &["agent", "store the text \"new\" as docs/./one.txt"]);
    assert_eq!(pool(&dir)["docs/one.txt"], (b"new".to_vec(), 2));
    for (path, left) in [("./docs/one.txt", 1), (spellings[spellings.len() - 1], 0)] {
        let says = done(&dir, &["agent", &format!("delete {path}"), "--confirm"]);
        assert!(says.contains("'docs/"), "{says}");
        assert_eq!(pool(&dir).len(), left);
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The version from before stays, so nothing is asked.
#[test]
fn a_migration_is_to_all_that_the_sentence_names() {
    let dir = scratch("migrate");
    done(&dir, &["store", "one.txt"]);
    for (sentence, codec, parity) in [
        ("migrate one.txt to yin-yang with 4x redundancy", "yin-yang", 4),
        ("migrate one.txt to 3x redundancy", "yin-yang", 3),
        ("migrate one.txt to the hedges codec", "hedges", 3),
        ("migrate one.txt to codec ternary with 5x redundancy", "ternary-rotating-cipher", 5),
    ] {
        done(&dir, &["agent", sentence]);
        assert_eq!(stored(&dir, "one.txt"), (codec.to_string(), parity), "{sentence}");
    }
    assert_eq!(pool(&dir)["one.txt"], (b"the first file".to_vec(), 5));
    let all = pool(&dir);
    for sentence in ["migrate one.txt", "migrate one.txt to 3.5x redundancy", "migrate one.txt to codec morse", "migrate one.txt to 3x redundancy and 4x redundancy", "migrate everything to yin-yang", "migrate one.txt to yin-yang or hedges", "migrate missing.txt to yin-yang"] {
        refused(&dir, &["agent", sentence]);
        assert_eq!(pool(&dir), all, "{sentence}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// What was understood is said, and what was not.
#[test]
fn a_sentence_is_not_half_done() {
    let dir = scratch("half");
    for file in ["one.txt", "two.txt"] {
        done(&dir, &["store", file]);
    }
    let all = pool(&dir);
    for (sentence, says) in [
        ("store readme.txt and photo.jpg", vec!["store the file 'readme.txt'", "'photo.jpg'"]),
        ("store readme.txt and delete one.txt", vec!["store the file 'readme.txt'", "and delete one.txt"]),
        ("store my notes.txt", vec!["\"my notes.txt\"", "in quotes"]),
        ("store report final.txt", vec!["\"report final.txt\"", "in quotes"]),
        ("store readme.txt for ten years", vec!["store the file 'readme.txt'", "for ten years"]),
        ("store readme.txt with 3x redundancy unless it is there", vec!["3 parity strands", "unless it is there"]),
        ("store readme.txt with 2.5x redundancy", vec!["2.5x"]),
        ("store readme.txt with codec morse", vec!["morse", "yin-yang"]),
        ("store \"readme.txt", vec!["quote"]),
        ("don't store readme.txt", vec!["\"don't\""]),
        ("retrieve one.txt without its last line", vec!["\"without\""]),
        ("retrieve one.txt and two.txt", vec!["'one.txt'", "'two.txt'"]),
        ("retrieve version 1 of one.txt", vec!["version 1 of"]),
        ("clear the pool", vec!["could not understand"]),
        ("search for one and delete it", vec!["and delete it"]),
        ("pool status of one.txt", vec!["could not understand"]),
        ("juggle bananas", vec!["could not understand"]),
    ] {
        let why = refused(&dir, &["agent", sentence]);
        for part in says {
            assert!(why.contains(part), "{sentence}: {part} is not in: {why}");
        }
        assert_eq!(pool(&dir), all, "{sentence}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// A question is answered if it can be, and nothing is done for it.
#[test]
fn a_question_does_nothing() {
    let dir = scratch("asks");
    done(&dir, &["store", "readme.txt"]);
    let all = pool(&dir);
    for sentence in [
        "delete readme.txt?", "delete readme.txt ?", "delete \"readme.txt\"?", "delete readme.txt?!", "delete readme.txt? please", "can you delete readme.txt?", "store one.txt?",
        "store the text 'x' as x.txt?", "migrate readme.txt to yin-yang?", "retrieve readme.txt to out.txt?",
    ] {
        let why = refused(&dir, &["agent", sentence, "--confirm"]);
        assert!(why.contains("question mark"), "{sentence}: {why}");
        assert_eq!(pool(&dir), all, "{sentence}");
        assert!(!dir.join("out.txt").exists(), "{sentence}");
    }
    for sentence in ["pool status?", "what files are in the pool?", "find readme?", "can you read readme.txt?"] {
        done(&dir, &["agent", sentence]);
    }
    // In quotes it belongs to a name or a text.
    done(&dir, &["agent", "store the text 'why?' as x.txt"]);
    assert_eq!(pool(&dir)["x.txt"].0, b"why?");
    std::fs::remove_dir_all(dir).unwrap();
}

/// Looking at a pool makes none, and waits for nobody.
#[test]
fn a_question_changes_nothing() {
    let dir = scratch("question");
    for sentence in ["pool status", "list files", "search for text files", "show me the pool status", "what files are in the pool?"] {
        assert!(refused(&dir, &["agent", sentence]).contains("there is no pool at"), "{sentence}");
        assert!(!dir.join(".nucleos").exists(), "{sentence}");
    }
    done(&dir, &["agent", "help"]);
    assert!(!dir.join(".nucleos").exists());
    done(&dir, &["store", "readme.txt"]);
    let state = std::fs::read(dir.join(".nucleos/state.json")).unwrap();
    for sentence in ["pool status", "list files", "search for readme", "retrieve missing.txt", "store none.txt", "delete missing.txt"] {
        nucle(&dir, &["agent", sentence, "--confirm"]);
        assert_eq!(std::fs::read(dir.join(".nucleos/state.json")).unwrap(), state, "{sentence}");
    }
    // Another process is changing the pool.
    let lock = std::fs::OpenOptions::new().write(true).open(dir.join(".nucleos/.lock")).unwrap();
    lock.lock().unwrap();
    for sentence in ["pool status", "list files", "search for readme", "retrieve readme.txt"] {
        done(&dir, &["--wait", "0", "agent", sentence]);
    }
    let why = refused(&dir, &["--wait", "0", "agent", "store one.txt"]);
    assert!(why.contains("another process") && why.contains("nothing was changed"), "{why}");
    let out = nucle(&dir, &["--wait", "0", "--json", "agent", "store one.txt"]);
    let value: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(value["ok"] == false && value["error"]["message"].as_str().unwrap().contains("another process"), "{value}");
    drop(lock);
    assert_eq!(std::fs::read(dir.join(".nucleos/state.json")).unwrap(), state);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_search_is_for_what_the_sentence_names() {
    let dir = scratch("search");
    for file in ["readme.txt", "photo.jpg", "docs/plan.md", "my notes.txt"] {
        done(&dir, &["store", file]);
    }
    let found = |sentence: &str| {
        let says = done(&dir, &["agent", sentence]);
        (["readme.txt", "photo.jpg", "docs/plan.md", "my notes.txt"].into_iter().filter(|name| says.contains(name)).collect::<Vec<_>>(), says)
    };
    for sentence in ["search for text files", "find all text files"] {
        assert_eq!(found(sentence).0, ["readme.txt", "docs/plan.md", "my notes.txt"], "{}", found(sentence).1);
    }
    assert_eq!(found("find pictures").0, ["photo.jpg"]);
    assert_eq!(found("search for readme files").0, ["readme.txt"]);
    assert_eq!(found("find type:jpg").0, ["photo.jpg"]);
    // Nothing has that name, and what comes instead is no match.
    let (_, says) = found("find invoices");
    assert!(says.contains("No file has 'invoices' in its name") && !says.contains("matching"), "{says}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn json_is_json_whatever_becomes_of_the_sentence() {
    let dir = scratch("json");
    let json = |args: &[&str]| -> Value {
        let out = nucle(&dir, &[&["--json", "agent"], args].concat());
        let value: Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{args:?}: {e}: {}{}", text(&out.stdout), text(&out.stderr)));
        assert_eq!(value["ok"], out.status.success(), "{args:?}: {value}");
        assert!(out.status.success() || out.status.code() == Some(1), "{args:?}");
        assert_eq!(value["ok"], value["error"].is_null(), "{args:?}: {value}");
        assert!(out.stderr.is_empty(), "{args:?}: {}", text(&out.stderr));
        value
    };
    let stored = json(&["store readme.txt with 3x redundancy"]);
    assert_eq!((&stored["ok"], &stored["command"]), (&true.into(), &"store readme.txt with 3x redundancy".into()));
    let step = &stored["steps"][0];
    assert_eq!((&step["tool"], &step["ok"], &step["arguments"]["filename"], &step["arguments"]["redundancy"]), (&"store_file".into(), &true.into(), &"readme.txt".into(), &"3".into()));
    assert_eq!(json(&["retrieve readme.txt"])["steps"][0]["data"], README);
    for sentence in ["pool status", "list files", "search for text files", "help", "migrate readme.txt to yin-yang", "retrieve readme.txt to out.txt"] {
        assert_eq!(json(&[sentence])["ok"], true, "{sentence}");
    }
    for sentence in ["", "juggle bananas", "store none.txt", "retrieve missing.txt", "delete readme.txt", "store readme.txt and one.txt", "migrate missing.txt to yin-yang", "retrieve readme.txt to out.txt", "store \"readme.txt"] {
        let value = json(&[sentence]);
        assert!(!value["error"]["message"].as_str().unwrap().is_empty(), "{value}");
    }
    assert_eq!(json(&[])["ok"], false);
    // A step that failed is told apart from a sentence that was not understood.
    assert_eq!((json(&["store none.txt"])["steps"].as_array().unwrap().len(), json(&["juggle bananas"])["steps"].as_array().unwrap().len()), (1, 0));
    assert_eq!(json(&["delete readme.txt", "--confirm"])["ok"], true);

    // Nor does a pool that cannot be opened or saved end in plain text.
    done(&dir, &["--pool-key", "secret", "encrypt-pool"]);
    for sentence in ["pool status", "store readme.txt", "retrieve readme.txt"] {
        assert!(json(&[sentence])["error"]["message"].as_str().unwrap().contains("encrypted"), "{sentence}");
    }
    std::fs::remove_dir_all(dir).unwrap();
}

/// The words a shell makes of a line, with quotes of either kind around some.
fn words(line: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = line.trim_start();
    while let Some(first) = rest.chars().next().filter(|&c| c != '#') {
        let (word, after) = if matches!(first, '"' | '\'') { rest[1..].split_once(first).unwrap() } else { rest.split_once(' ').unwrap_or((rest, "")) };
        words.push(word.to_string());
        rest = after.trim_start();
    }
    words
}

/// What the README quotes as a sentence for the agent is one.
#[test]
fn the_sentences_in_the_readme_are_understood() {
    let readme = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap().join("README.md")).unwrap();
    let about = readme.split("(`nucle_agent`)\n").nth(1).unwrap().split("\n#").next().unwrap();
    let sentences: Vec<&str> = about.split('"').skip(1).step_by(2).collect();
    assert!(sentences.len() >= 2, "{about}");
    for sentence in sentences {
        assert!(nucle_agent::planner::Planner::plan(sentence).is_ok(), "{sentence}: {:?}", nucle_agent::planner::Planner::plan(sentence));
    }
}

/// Every line with `nucle agent` in a page, and those that `nucle agent` itself
/// prints, one after the other.
#[test]
fn the_examples_run_as_printed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let dir = scratch("printed");
    let mut pages = vec![("nucle agent".to_string(), done(&dir, &["agent"]))];
    for page in std::iter::once(root.join("README.md")).chain(std::fs::read_dir(root.join("docs")).unwrap().map(|entry| entry.unwrap().path())) {
        if page.extension().is_some_and(|ext| ext == "md") {
            pages.push((page.display().to_string(), std::fs::read_to_string(&page).unwrap()));
        }
    }
    let mut ran = Vec::new();
    for (page, text) in &pages {
        let dir = scratch("printed_page");
        for line in text.lines().map(str::trim).filter(|line| line.starts_with("nucle agent ")) {
            let words = words(line);
            let args: Vec<&str> = words[1..].iter().map(String::as_str).collect();
            let out = nucle(&dir, &args);
            assert!(out.status.success() && !self::text(&out.stdout).contains('✗'), "{page}: {line}: {}{}", self::text(&out.stdout), self::text(&out.stderr));
            if line.contains("store readme.txt with") {
                assert_eq!(pool(&dir)["readme.txt"].0, README.as_bytes(), "{page}: {line}");
            }
            ran.push(line.to_string());
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
    assert!(ran.iter().any(|line| line.contains("store readme.txt with 3x redundancy")) && ran.len() >= 6, "{ran:?}");
    std::fs::remove_dir_all(dir).unwrap();
}
