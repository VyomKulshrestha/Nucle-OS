//! # ReAct Agent Planner
//!
//! Implements a rule-based ReAct (Reason + Act) loop:
//!
//! ```text
//! Input → Parse → Reason → Select Tool → Build ToolCall → Execute → Observe
//! ```
//!
//! No external LLM dependency: a sentence is read by rules, word for word. A
//! plan is made only if every word of it has been understood. Otherwise the
//! error says what has been, and what has not, and nothing is guessed: not a
//! file's name, nor what is to be in it.

use crate::sentence::{Part, Sentence};
use crate::tools::{ToolName, ToolCall};
use nucle_vfs::migrate::SUPPORTED_CODECS;
use nucle_vfs::pool_files::stored_name;
use nucle_vfs::syscall::{CodecKind, CODECS};
use std::fmt;

// ---------------------------------------------------------------------------
// Plan
// ---------------------------------------------------------------------------

/// A plan is a sequence of tool calls to execute.
#[derive(Debug, Clone)]
pub struct Plan {
    /// Human-readable description of what this plan does.
    pub description: String,
    /// Ordered list of tool calls to execute.
    pub steps: Vec<ToolCall>,
}

impl Plan {
    /// Create an empty plan.
    pub fn new(description: &str) -> Self {
        Self {
            description: description.to_string(),
            steps: Vec::new(),
        }
    }

    /// Add a step to the plan.
    pub fn step(mut self, call: ToolCall) -> Self {
        self.steps.push(call);
        self
    }

    /// Number of steps.
    pub fn len(&self) -> usize {
        self.steps.len()
    }

    /// The first file that the plan deletes, if it does.
    pub fn deletes(&self) -> Option<&str> {
        self.steps.iter().find(|call| call.tool == ToolName::DeleteFile).map(|call| call.get_arg("filename").unwrap_or_default())
    }

    /// Whether the plan is empty.
    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

impl fmt::Display for Plan {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "Plan: {}", self.description)?;
        for (i, step) in self.steps.iter().enumerate() {
            writeln!(f, "  {}. {}", i + 1, step)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Planner
// ---------------------------------------------------------------------------

/// The ReAct planner: translates natural language commands into plans.
pub struct Planner;

/// The things that can be done, and the words a sentence asks for them with.
const VERBS: [(Wish, &[&str]); 5] = [
    (Wish::Store, &["store", "save", "write", "encode", "upload"]),
    (Wish::Retrieve, &["retrieve", "read", "get", "load", "decode", "download"]),
    (Wish::Search, &["search", "find", "query", "look"]),
    (Wish::Delete, &["delete", "remove", "rm", "erase"]),
    (Wish::Migrate, &["migrate"]),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wish {
    Store,
    Retrieve,
    Search,
    Delete,
    Migrate,
}

fn wish(word: &str) -> Option<Wish> {
    VERBS.iter().find(|(_, words)| words.contains(&word)).map(|(wish, _)| *wish)
}

/// What can come before a wish and changes nothing about it. "Can I" is a
/// question.
const POLITE: &[&[&str]] = &[
    &["please"], &["kindly"], &["now"], &["let's"], &["can", "you"], &["could", "you"], &["would", "you"], &["will", "you"],
    &["i", "want", "to"], &["i", "need", "to"], &["i", "would", "like", "to"], &["i'd", "like", "to"],
];
/// And what can come after it.
const POLITE_AT_THE_END: &[&str] = &["please", "now", "thanks"];

/// Words for what a quoted text is.
const TEXT: &[&str] = &["text", "data", "content", "contents", "words", "message"];

/// The Reed-Solomon parity strands per stripe of a store that does not say.
const PARITY: usize = 2;

impl Planner {
    /// Plan a natural language command.
    ///
    /// Returns a Plan with one or more tool calls, or an error if
    /// the command couldn't be understood, all of it.
    pub fn plan(input: &str) -> Result<Plan, String> {
        let mut said = Sentence::new(input)?;
        if said.is_done() {
            return Err("empty command".into());
        }
        if let Some(no) = said.rest().iter().filter_map(Part::word).find(|word| is_a_no(word)) {
            return Err(format!("nothing was done: the sentence has \"{no}\" in it, and only what to do is understood, not what to leave. Put it in quotes if it belongs to a name or a text"));
        }
        if let Some(plan) = Self::about_the_pool(&said) {
            return Ok(plan);
        }
        while POLITE.iter().any(|phrase| said.skip_phrase(phrase)) {}
        let wish = said.word(0).and_then(|word| wish(&word)).ok_or_else(|| {
            format!("could not understand command: '{input}'. Begin with store, retrieve, search, delete or migrate and one file, or say pool status, list files or help")
        })?;
        said.go_on(1);
        let asks = said.asks();
        let plan = match wish {
            Wish::Store => Self::plan_store(said),
            Wish::Retrieve => Self::plan_retrieve(said),
            Wish::Search => Self::plan_search(said),
            Wish::Delete => Self::plan_delete(said),
            Wish::Migrate => Self::plan_migrate(said),
        }?;
        if asks && plan.steps.iter().any(|call| call.tool.changes_pool() || call.get_arg("output").is_some()) {
            return Err(format!("nothing was done: the sentence has a question mark, so it asks. Without it this is done: {}", plan.description));
        }
        Ok(plan)
    }

    /// The plan of a sentence that names no file: every word of it is one that
    /// such a sentence can have, and one says which it is.
    fn about_the_pool(said: &Sentence) -> Option<Plan> {
        const ANY: &[&str] = &["please", "can", "could", "you", "i", "me", "us", "show", "get", "print", "give", "tell", "the", "a", "of", "for", "in", "is", "are", "what", "what's", "how", "how's", "my", "our", "dna", "storage", "all", "now"];
        let about = |about: &[&str], also: &[&str]| {
            let words: Option<Vec<String>> = said.rest().iter().map(Part::word).collect();
            words.is_some_and(|words| words.iter().any(|word| about.contains(&word.as_str())) && words.iter().all(|word| [about, also, ANY].iter().any(|known| known.contains(&word.as_str()))))
        };
        if about(&["list", "ls", "dir", "files"], &["pool", "every", "file", "stored", "there", "which", "have", "do", "names"]) {
            return Some(Plan::new("List all files").step(ToolCall::new(ToolName::ListFiles)));
        }
        if about(&["status", "info", "stats", "stat", "statistics", "pool", "health"], &[]) {
            return Some(Plan::new("Get pool status").step(ToolCall::new(ToolName::PoolStatus)));
        }
        if about(&["help", "tools", "commands"], &["list", "ls", "available", "there", "which"]) || about(&["do"], &["what", "can", "you"]) {
            return Some(Plan::new("Show help").step(ToolCall::new(ToolName::Help)));
        }
        None
    }

    /// Plan a store operation: of a file, under its own name or another, or of
    /// a text that stands in quotes and is said to be one.
    fn plan_store(mut said: Sentence) -> Result<Plan, String> {
        let text = |said: &mut Sentence| {
            said.if_it_is(|said| {
                said.skip(&["the", "this"]);
                said.skip(TEXT).then(|| said.quoted())?
            })
        };
        let mut typed = text(&mut said);
        let named = if typed.is_none() { Some(file(&mut said, "store a file")?) } else { None };
        let mut name = None;
        let mut more = Written::default();
        let wish = |typed: &Option<String>, path: Option<&str>, name: Option<&str>| {
            let what = match (typed, path) {
                (Some(text), _) => format!("store a text of {} bytes", text.len()),
                (None, path) => format!("store the file '{}'", path.unwrap_or_default()),
            };
            let name = if typed.is_some() { name.or(path) } else { name.filter(|name| path != Some(name)) };
            name.map_or(what.clone(), |name| format!("{what} as '{name}'"))
        };
        loop {
            let as_what = |said: &mut Sentence, words: &[&str]| {
                said.if_it_is(|said| {
                    said.skip(&["and"]);
                    said.skip(words).then_some(())?;
                    said.if_it_is(|said| {
                        said.skip(&["the"]);
                        said.skip(&["name"]).then_some(())
                    });
                    said.file()
                })
            };
            let into: &[&str] = if typed.is_some() { &["as", "under", "to", "in", "into"] } else { &["as", "under"] };
            if name.is_none() {
                if let Some(given) = as_what(&mut said, into) {
                    name = Some(one_file(given)?);
                    continue;
                }
            }
            if typed.is_none() {
                typed = said.if_it_is(|said| {
                    said.skip(&["and"]);
                    if said.skip(&["containing", "saying", "holding"]) {
                        return said.quoted().or_else(|| text(said));
                    }
                    said.skip(&["with"]);
                    text(said)
                });
                if typed.is_some() {
                    continue;
                }
            }
            if !more.read(&mut said, &["with", "using", "in", "at", "by"]).map_err(|but| not_done(&wish(&typed, named.as_deref(), name.as_deref()), &but))? {
                break;
            }
        }
        // A text is stored under the one name that the sentence has.
        let (filename, path) = match (&typed, named, name) {
            (Some(_), Some(one), None) | (Some(_), None, Some(one)) => (one, None),
            (Some(_), Some(one), Some(other)) => return Err(not_done(&wish(&typed, None, Some(&other)), &format!("It names '{one}' too; a text is stored under one name."))),
            (Some(_), None, None) => {
                let (wish, hint) = (wish(&typed, None, None), "It needs a name: end with, say, as note.txt");
                all_read(&said, &wish, hint)?;
                return Err(not_done(&wish, hint));
            }
            (None, file, name) => {
                let path = file.unwrap_or_default();
                (name.unwrap_or_else(|| stored_name(&path).to_string()), Some(path))
            }
        };
        let redundancy = more.redundancy.unwrap_or(PARITY);
        let wish = wish(&typed, path.as_deref(), Some(&filename)) + &more.in_words();
        let also = said.rest().iter().filter_map(Part::word).any(|word| TEXT.contains(&word.as_str())) || path.as_ref().is_some_and(|path| !path.contains('.'));
        let hint = format!("To store a text, put it in quotes and say so: store the text \"...\" as {}", if filename.contains('.') { &filename } else { "note.txt" });
        let hint = if typed.is_none() && also { &hint } else { name_hint(&said) };
        all_read(&said, &wish, hint)?;

        let mut call = ToolCall::new(ToolName::StoreFile).arg("filename", &filename);
        call = match (&typed, &path) {
            (Some(text), _) => call.arg("data", text),
            (None, path) => call.arg("path", path.as_deref().unwrap_or_default()),
        };
        call = call.arg("redundancy", &redundancy.to_string());
        if let Some(codec) = more.codec {
            call = call.arg("codec", codec);
        }
        let with = more.codec.map_or(String::new(), |codec| format!(" and codec '{codec}'"));
        Ok(Plan::new(&format!("Store '{filename}' with {redundancy} parity strands per stripe{with}")).step(call))
    }

    /// Plan a retrieve operation, to show the file or to write it to another.
    fn plan_retrieve(mut said: Sentence) -> Result<Plan, String> {
        let filename = file(&mut said, "retrieve a file")?;
        let (mut output, mut replace) = (None, false);
        loop {
            if in_the_pool(&mut said, &["from", "in", "of"]) || said.skip(POLITE_AT_THE_END) {
                continue;
            }
            if output.is_none() {
                let to = said.if_it_is(|said| {
                    said.skip(&["and"]);
                    if said.skip(&["save", "write", "store", "put"]) {
                        said.skip(&["it"]).then_some(())?;
                    }
                    said.skip(&["to", "into", "as", "in"]).then_some(())?;
                    said.file()
                });
                if let Some(to) = to {
                    output = Some(one_file(to)?);
                    continue;
                }
            } else if !replace {
                replace = said
                    .if_it_is(|said| {
                        said.skip(&["and"]);
                        said.skip(&["replace", "replacing", "overwrite", "overwriting"]).then_some(())?;
                        said.skip(&["it"]);
                        Some(())
                    })
                    .is_some();
                if replace {
                    continue;
                }
            }
            break;
        }
        let mut wish = format!("retrieve '{filename}'");
        let mut call = ToolCall::new(ToolName::RetrieveFile).arg("filename", &filename);
        if let Some(output) = &output {
            wish += &format!(" to the file '{output}'");
            call = call.arg("output", output);
        }
        if replace {
            wish += " and replace that";
            call = call.arg("replace", "true");
        }
        all_read(&said, &wish, name_hint(&said))?;
        let to = output.map_or(String::new(), |output| format!(" to '{output}'"));
        Ok(Plan::new(&format!("Retrieve '{filename}'{to}")).step(call))
    }

    /// Plan a search operation. Any words can be searched for, but not the ones
    /// that ask for something else.
    fn plan_search(mut said: Sentence) -> Result<Plan, String> {
        said.skip(&["me"]);
        said.skip(&["for", "up"]);
        said.drop_last(POLITE_AT_THE_END);
        let another = (0..said.rest().len()).find(|&at| said.word(at).is_some_and(|word| ["and", "then"].contains(&word.as_str())) && (1..3).any(|on| said.word(at + on).is_some_and(|word| wish(&word).is_some())));
        if let Some(at) = another {
            let mut rest = said.clone();
            rest.go_on(at);
            let query = said.unread();
            let query = query.strip_suffix(&rest.unread()).unwrap_or(&query).trim();
            return Err(not_done(&format!("search for '{query}'"), &format!("Not understood: \"{}\". One thing at a time.", rest.unread())));
        }
        let only_quoted = match said.rest() {
            [Part::Quoted(text)] => Some(text.clone()),
            _ => None,
        };
        let query = only_quoted.unwrap_or_else(|| said.unread());
        if query.trim().is_empty() || said.rest().iter().all(|part| part.word().is_some_and(|word| ["all", "any", "the", "my", "file", "files"].contains(&word.as_str()))) {
            return Err(not_done("search the pool", "It does not say for what. To see every file, say: list files"));
        }
        Ok(Plan::new(&format!("Search for '{query}'"))
            .step(ToolCall::new(ToolName::SearchFiles)
                .arg("query", &query)
                .arg("top_k", "5")))
    }

    /// Plan a delete operation: of one file, with its versions, which is all
    /// that a delete can be of.
    fn plan_delete(mut said: Sentence) -> Result<Plan, String> {
        let filename = file(&mut said, "delete a file")?;
        loop {
            let versions = said.if_it_is(|said| {
                said.skip(&["and", "with", "including"]);
                said.skip(&["all", "every"]).then_some(())?;
                said.skip(&["its", "the", "of"]);
                said.skip(&["stored"]);
                said.skip(&["version", "versions"]).then_some(())
            });
            if versions.is_none() && !in_the_pool(&mut said, &["from", "in"]) && !said.skip(POLITE_AT_THE_END) {
                break;
            }
        }
        all_read(&said, &format!("delete '{filename}'"), "")?;
        Ok(Plan::new(&format!("Delete '{filename}'"))
            .step(ToolCall::new(ToolName::DeleteFile)
                .arg("filename", &filename)))
    }

    /// Plan a migrate operation.
    fn plan_migrate(mut said: Sentence) -> Result<Plan, String> {
        let filename = file(&mut said, "migrate a file")?;
        let mut more = Written::default();
        while more.read(&mut said, &["to", "with", "using", "in", "at", "by"]).map_err(|but| not_done(&format!("migrate '{filename}'"), &but))? {}
        all_read(&said, &format!("migrate '{filename}'{}", more.in_words()), "")?;

        let mut call = ToolCall::new(ToolName::MigrateFile)
            .arg("filename", &filename);
        if let Some(r) = more.redundancy {
            call = call.arg("redundancy", &r.to_string());
        }
        if let Some(c) = more.codec {
            call = call.arg("codec", c);
        }

        let desc = match (more.redundancy, more.codec) {
            (Some(r), Some(c)) => format!("Migrate '{}' to {} parity strands per stripe and codec '{}'", filename, r, c),
            (Some(r), None) => format!("Migrate '{}' to {} parity strands per stripe", filename, r),
            (None, Some(c)) => format!("Migrate '{}' to codec '{}'", filename, c),
            (None, None) => {
                return Err(format!(
                    "could not determine what to migrate '{}' to -- say a redundancy (e.g. '5x') or a codec (e.g. 'codec yin-yang')",
                    filename
                ))
            }
        };

        Ok(Plan::new(&desc).step(call))
    }
}

/// How a sentence can say a file is to be written.
#[derive(Debug, Default)]
struct Written {
    redundancy: Option<usize>,
    codec: Option<&'static str>,
}

impl Written {
    /// Reads one more thing about it, after one of the words of `before` or
    /// without. Whether there was one; `Err` says why it is one that cannot be.
    fn read(&mut self, said: &mut Sentence, before: &[&str]) -> Result<bool, String> {
        if in_the_pool(said, &["in", "into", "to", "on"]) || said.skip(POLITE_AT_THE_END) {
            return Ok(true);
        }
        let mut on = said.clone();
        on.skip(&["and"]);
        on.skip(before);
        if let Some(amount) = amount(&mut on)? {
            if let Some(other) = self.redundancy.replace(amount) {
                return Err(format!("It says {other} parity strands and {amount}; say one."));
            }
        } else if let Some(name) = codec(&mut on)? {
            if let Some(other) = self.codec.replace(name) {
                return Err(format!("It names two codecs, {other} and {name}; say one."));
            }
        } else {
            return Ok(false);
        }
        *said = on;
        Ok(true)
    }

    fn in_words(&self) -> String {
        let parity = self.redundancy.map(|n| format!("{n} parity strands per stripe"));
        let codec = self.codec.map(|name| format!("codec {name}"));
        match (parity, codec) {
            (Some(parity), Some(codec)) => format!(" with {parity} and {codec}"),
            (Some(one), None) | (None, Some(one)) => format!(" with {one}"),
            (None, None) => String::new(),
        }
    }
}

/// How much parity comes next: "3x", "3x redundancy", "redundancy 3",
/// "parity of 3" or "3 parity strands". `Err` for a number that is none.
fn amount(said: &mut Sentence) -> Result<Option<usize>, String> {
    const WHAT: &[&str] = &["redundancy", "parity"];
    let mut on = said.clone();
    on.skip(&["a", "the"]);
    let before = on.skip(WHAT);
    if before {
        on.skip(&["of", "level"]);
    }
    let Some(word) = on.word(0) else { return Ok(None) };
    let digits = word.trim_end_matches(['x', '×']);
    let times = digits.len() < word.len();
    if !digits.starts_with(|c: char| c.is_ascii_digit() || matches!(c, '-' | '+' | '.')) || !digits.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | ',')) {
        return Ok(None);
    }
    on.go_on(1);
    let after = !before && on.skip(WHAT);
    if after {
        on.skip(&["strand", "strands"]);
    }
    if !(times || before || after) {
        return Ok(None);
    }
    *said = on;
    digits.parse().map(Some).map_err(|_| format!("'{word}' is no number of parity strands; say a whole one, such as 3x redundancy."))
}

/// Which codec comes next: "codec yin-yang", "the yin-yang codec" or
/// "yin-yang". `Err` for one there is not.
///
/// "ternary", "fountain" and "yinyang" are what a person would type; the plan
/// has the names that files are stored with
/// (`nucle_vfs::migrate::SUPPORTED_CODECS`).
fn codec(said: &mut Sentence) -> Result<Option<&'static str>, String> {
    let named = |word: &str| -> Option<&'static str> {
        let kind = CodecKind::from_codec_name(&word.replace('_', "-"))?;
        SUPPORTED_CODECS.iter().copied().find(|name| CodecKind::from_codec_name(name) == Some(kind))
    };
    let mut on = said.clone();
    on.skip(&["the"]);
    let first = on.skip(&["codec"]);
    let Some(word) = on.word(0) else { return Ok(None) };
    on.go_on(1);
    let last = !first && on.skip(&["codec"]);
    match named(&word) {
        Some(name) => {
            *said = on;
            Ok(Some(name))
        }
        None if first || last => Err(format!("There is no codec '{word}'; expected {CODECS}.")),
        None => Ok(None),
    }
}

/// Goes past "in the pool", "from dna storage" and the like.
fn in_the_pool(said: &mut Sentence, before: &[&str]) -> bool {
    said.if_it_is(|said| {
        said.skip(before).then_some(())?;
        said.skip(&["the", "my"]);
        said.skip_all(&["dna", "storage", "pool"]).then_some(())
    })
    .is_some()
}

/// The file that a sentence is to name next.
fn file(said: &mut Sentence, wish: &str) -> Result<String, String> {
    if let Some(name) = said.file() {
        return one_file(name);
    }
    let rest = said.unread();
    Err(match said.file_ahead() {
        Some((name, to_there)) => {
            let the = if to_there.contains('"') { String::new() } else { format!(" If \"{to_there}\" is one name, put it in quotes.") };
            let before = to_there.strip_suffix(name).unwrap_or(&to_there).trim();
            not_done(wish, &format!("Not understood: \"{before}\" before '{name}'.{the}"))
        }
        None if rest.is_empty() => not_done(wish, "It does not say which."),
        None => not_done(wish, &format!("No file is named in \"{rest}\". {A_NAME}")),
    })
}

/// What makes a word the name of a file.
const A_NAME: &str = "A name has a dot or a slash in it, or stands in quotes.";

/// That, if the rest of a sentence is of another file but names none.
fn name_hint(said: &Sentence) -> &'static str {
    let of_a_file = said.word(0).is_some_and(|word| ["to", "into", "as", "under"].contains(&word.as_str()));
    if of_a_file && said.file_ahead().is_none() { A_NAME } else { "" }
}

fn one_file(name: Result<String, String>) -> Result<String, String> {
    match name {
        Ok(name) if name.trim().is_empty() => Err("nothing was done: a name in quotes is empty".to_string()),
        Ok(name) => Ok(name),
        Err(pattern) => Err(format!("nothing was done: '{pattern}' is a pattern, and a command is for one file. Put it in quotes if it is a name")),
    }
}

/// Whether all of the sentence has been understood, which is `wish`.
fn all_read(said: &Sentence, wish: &str, hint: &str) -> Result<(), String> {
    if said.is_done() {
        return Ok(());
    }
    let another = said.rest().iter().filter_map(Part::word).any(|word| self::wish(&word).is_some());
    let why = match said.file_ahead() {
        _ if another => " One thing at a time.".to_string(),
        Some((name, _)) => format!(" It names '{name}' too; one file at a time."),
        None => String::new(),
    };
    let hint = if hint.is_empty() { String::new() } else { format!(" {hint}") };
    Err(not_done(wish, &format!("Not understood: \"{}\".{why}{hint}", said.unread())))
}

fn not_done(wish: &str, but: &str) -> String {
    format!("nothing was done. Understood: {wish}. {but}")
}

/// A word that turns a sentence round.
fn is_a_no(word: &str) -> bool {
    ["not", "no", "never", "without", "nothing", "none", "cannot", "dont", "cant", "avoid"].contains(&word) || word.ends_with("n't")
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_plan_store_basic() {
        let plan = Planner::plan("store readme.txt").unwrap();
        assert_eq!(plan.steps.len(), 1);
        assert_eq!(plan.steps[0].tool, ToolName::StoreFile);
        assert_eq!(plan.steps[0].get_arg("filename"), Some("readme.txt"));
    }

    #[test]
    fn test_plan_store_with_redundancy() {
        let plan = Planner::plan("store data.bin with 4x redundancy").unwrap();
        assert_eq!(plan.steps[0].get_arg("redundancy"), Some("4"));
    }

    #[test]
    fn test_plan_store_quoted_filename() {
        let plan = Planner::plan("save \"my file.txt\"").unwrap();
        assert_eq!(plan.steps[0].get_arg("filename"), Some("my file.txt"));
    }

    #[test]
    fn test_plan_retrieve() {
        let plan = Planner::plan("retrieve readme.txt").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::RetrieveFile);
        assert_eq!(plan.steps[0].get_arg("filename"), Some("readme.txt"));
    }

    #[test]
    fn test_plan_search() {
        let plan = Planner::plan("search for readme files").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::SearchFiles);
    }

    #[test]
    fn test_plan_delete() {
        let plan = Planner::plan("delete old_data.csv").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::DeleteFile);
        assert_eq!(plan.steps[0].get_arg("filename"), Some("old_data.csv"));
    }

    #[test]
    fn test_plan_status() {
        let plan = Planner::plan("pool status").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::PoolStatus);
    }

    #[test]
    fn test_plan_list() {
        let plan = Planner::plan("list files").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::ListFiles);
    }

    #[test]
    fn test_plan_unknown() {
        assert!(Planner::plan("juggle bananas").is_err());
    }

    #[test]
    fn test_plan_help_uses_the_help_tool_not_pool_status() {
        // Regression guard: this used to silently call PoolStatus instead
        // of showing real help text.
        let plan = Planner::plan("help").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::Help);
    }

    #[test]
    fn test_plan_migrate_redundancy_only() {
        let plan = Planner::plan("migrate readme.txt to 5x redundancy").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::MigrateFile);
        assert_eq!(plan.steps[0].get_arg("filename"), Some("readme.txt"));
        assert_eq!(plan.steps[0].get_arg("redundancy"), Some("5"));
        assert_eq!(plan.steps[0].get_arg("codec"), None);
    }

    #[test]
    fn test_plan_migrate_codec_only_with_alias() {
        let plan = Planner::plan("migrate readme.txt to codec ternary").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::MigrateFile);
        assert_eq!(plan.steps[0].get_arg("filename"), Some("readme.txt"));
        assert_eq!(plan.steps[0].get_arg("codec"), Some("ternary-rotating-cipher"));
        assert_eq!(plan.steps[0].get_arg("redundancy"), None);
    }

    #[test]
    fn test_plan_migrate_fountain_alias() {
        let plan = Planner::plan("migrate readme.txt to codec fountain").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::MigrateFile);
        assert_eq!(plan.steps[0].get_arg("codec"), Some("dna-fountain"));
    }

    #[test]
    fn test_plan_migrate_redundancy_and_codec() {
        let plan = Planner::plan("migrate readme.txt to codec yin-yang with 4x redundancy").unwrap();
        assert_eq!(plan.steps[0].get_arg("codec"), Some("yin-yang"));
        assert_eq!(plan.steps[0].get_arg("redundancy"), Some("4"));
    }

    #[test]
    fn test_plan_migrate_to_hedges() {
        let plan = Planner::plan("migrate scans.tar to codec hedges").unwrap();
        assert_eq!(plan.steps[0].tool, ToolName::MigrateFile);
        assert_eq!(plan.steps[0].get_arg("codec"), Some("hedges"));
        assert!(nucle_vfs::migrate::SUPPORTED_CODECS.contains(&"hedges"));
    }

    #[test]
    fn test_plan_migrate_with_no_target_is_an_error() {
        assert!(Planner::plan("migrate readme.txt").is_err());
    }

    #[test]
    fn test_extract_redundancy() {
        let redundancy = |said: &str| Planner::plan(&format!("store a.txt {said}")).unwrap().steps[0].get_arg("redundancy").unwrap().to_string();
        assert_eq!(redundancy("3x redundancy"), "3");
        assert_eq!(redundancy("with parity 5"), "5");
        assert_eq!(redundancy(""), "2"); // default
    }

    #[test]
    fn a_sentence_is_one_call_with_all_that_it_says() {
        for (sentence, call) in [
            ("store readme.txt with 3x redundancy", r#"store_file(filename="readme.txt", path="readme.txt", redundancy="3")"#),
            ("Could you please store the file Notes/Readme.TXT in the pool!", r#"store_file(filename="Notes/Readme.TXT", path="Notes/Readme.TXT", redundancy="2")"#),
            ("save 'last year's report.pdf' as 2025.pdf, using the fountain codec and 4 parity strands", r#"store_file(filename="2025.pdf", path="last year's report.pdf", redundancy="4", codec="dna-fountain")"#),
            ("store a.txt with codec yin-yang-screened and redundancy of 5, please.", r#"store_file(filename="a.txt", path="a.txt", redundancy="5", codec="yin-yang-screened")"#),
            ("store the text \"delete b.txt, not c.txt\" as a.txt in dna", r#"store_file(filename="a.txt", data="delete b.txt, not c.txt", redundancy="2")"#),
            ("store a.txt data: \"x\" with 0x redundancy", r#"store_file(filename="a.txt", data="x", redundancy="0")"#),
            ("write the message 'it's done' to a.txt", r#"store_file(filename="a.txt", data="it's done", redundancy="2")"#),
            ("get a.txt from the pool", r#"retrieve_file(filename="a.txt")"#),
            ("read a.txt and write it to \"b c.txt\", replacing it", r#"retrieve_file(filename="a.txt", output="b c.txt", replace="true")"#),
            ("remove \"my file\" with all its versions", r#"delete_file(filename="my file")"#),
            ("migrate a.txt to the yinyang codec with 4x redundancy", r#"migrate_file(filename="a.txt", redundancy="4", codec="yin-yang")"#),
            ("migrate a.txt to 3 parity strands", r#"migrate_file(filename="a.txt", redundancy="3")"#),
            ("look for tax and payroll files please", r#"search_files(query="tax and payroll files", top_k="5")"#),
            ("search for \"files to delete, and store\"", r#"search_files(query="files to delete, and store", top_k="5")"#),
            ("can you show me the pool status", "pool_status()"),
            ("What files are in the pool?", "list_files()"),
            ("what can you do", "help()"),
            ("Please, I would like to delete a.txt now", r#"delete_file(filename="a.txt")"#),
        ] {
            let plan = Planner::plan(sentence).unwrap_or_else(|why| panic!("{sentence}: {why}"));
            assert_eq!(plan.steps.iter().map(ToString::to_string).collect::<Vec<_>>(), [call], "{sentence}");
        }
    }

    #[test]
    fn a_question_is_no_wish() {
        for sentence in ["can i delete a.txt?", "should you delete a.txt", "would you like to delete a.txt?", "why delete a.txt", "who would delete a.txt", "to delete a.txt"] {
            assert!(Planner::plan(sentence).unwrap_err().starts_with("could not understand command"), "{sentence}");
        }
    }

    /// Sentences out of the words that matter, at random. Few of them are
    /// planned, and a plan leaves out nothing of its sentence: no file, no
    /// number, no codec, no second wish, and no word that was not understood.
    #[test]
    fn a_plan_leaves_out_nothing_of_the_sentence() {
        const WORDS: &[&str] = &[
            "store", "save", "retrieve", "delete", "migrate", "a.txt", "a.txt", "b.txt", "\"c d\"", "the", "file", "and", "to", "as", "with", "in", "from", "3x", "redundancy", "4", "parity", "codec", "yin-yang", "hedges", "text",
            "data", "it", "replace", "all", "its", "versions", "pool", "please", "not", "don't", "old", "but", "or", "2.5x", "*.txt", "status", "?",
        ];
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = |below: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 16) as usize % below
        };
        let mut planned = 0;
        for i in 0..200_000 {
            // Every other one begins as a sentence does.
            let start = if i % 2 == 0 { vec![WORDS[next(5)], "a.txt"] } else { Vec::new() };
            let words: Vec<&str> = start.into_iter().chain((0..next(7)).map(|_| WORDS[next(WORDS.len())])).collect();
            let sentence = words.join(" ");
            let Ok(plan) = Planner::plan(&sentence) else { continue };
            planned += 1;
            let [call] = &plan.steps[..] else { panic!("{sentence}: {plan}") };
            let has = |word: &str| words.contains(&word);
            assert!(!["not", "don't", "old", "but", "or", "2.5x", "*.txt"].iter().any(|word| has(word)), "{sentence}: {call}");
            assert!(!has("?") || !call.tool.changes_pool() && call.get_arg("output").is_none(), "{sentence}: {call}");
            let wishes = words.iter().filter(|word| wish(word).is_some()).count();
            assert!(wishes == 1 || wishes == 2 && call.tool == ToolName::RetrieveFile && has("save") && has("it") || wishes == 0 && !call.tool.changes_pool(), "{sentence}: {call}");
            assert_eq!(call.tool == ToolName::DeleteFile, has("delete"), "{sentence}: {call}");
            let named: std::collections::BTreeSet<&str> = words.iter().filter(|word| word.contains(['.', '"'])).map(|word| word.trim_matches('"')).collect();
            let used: std::collections::BTreeSet<&str> = ["filename", "path", "data", "output"].iter().filter_map(|arg| call.get_arg(arg)).collect();
            assert_eq!(named, used, "{sentence}: {call}");
            for (word, arg, value) in [("3x", "redundancy", "3"), ("4", "redundancy", "4"), ("yin-yang", "codec", "yin-yang"), ("hedges", "codec", "hedges"), ("replace", "replace", "true")] {
                assert!(!has(word) || call.get_arg(arg) == Some(value), "{sentence}: {call}");
            }
        }
        assert!(planned > 2_000, "only {planned} sentences were planned");
    }

    #[test]
    fn test_plan_display() {
        let plan = Planner::plan("store test.txt").unwrap();
        let display = format!("{}", plan);
        assert!(display.contains("Plan:"));
        assert!(display.contains("store_file"));
    }
}
