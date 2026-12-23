//! Every example program the pages tell a reader to run is in the repository.

use std::fs;
use std::path::{Path, PathBuf};

fn pages(dir: &Path, found: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if !name.starts_with('.') && !name.starts_with("target") && name != "node_modules" {
                pages(&path, found);
            }
        } else if name.ends_with(".md") {
            found.push(path);
        }
    }
}

/// The word after each `marker`, up to a character no name holds.
fn names_after<'a>(text: &'a str, marker: &'a str) -> impl Iterator<Item = &'a str> {
    text.split(marker).skip(1).map(|rest| rest.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).next().unwrap())
}

#[test]
fn every_example_a_page_names_exists() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let mut found = Vec::new();
    for dir in ["docs", "scripts", "nucle_ecc", "nucle_codec", "nucle_vfs"] {
        pages(&root.join(dir), &mut found);
    }
    found.push(root.join("README.md"));

    let mut named = 0;
    for page in &found {
        let text = fs::read_to_string(page).unwrap();
        for (command, _) in text.match_indices("cargo run").map(|(at, _)| text[at..].split_once('\n').unwrap_or((&text[at..], ""))) {
            for (package, example) in names_after(command, "-p ").zip(names_after(command, "--example ")) {
                named += 1;
                assert!(
                    root.join(package).join("examples").join(format!("{example}.rs")).is_file(),
                    "{} says to run {package}'s example {example}, which is not there",
                    page.display()
                );
            }
        }
        for package in ["nucle_ecc", "nucle_codec", "nucle_vfs"] {
            for example in names_after(&text, &format!("{package}/examples/")) {
                named += 1;
                assert!(
                    root.join(package).join("examples").join(format!("{example}.rs")).is_file(),
                    "{} names {package}/examples/{example}.rs, which is not there",
                    page.display()
                );
            }
        }
    }
    assert!(named >= 6, "only {named} examples found in the pages; is the search still right?");
}
