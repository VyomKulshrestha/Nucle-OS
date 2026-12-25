//! # Pipeline Executor
//!
//! Executes planned tool calls through the NucleOS VFS layer.
//! The executor is the bridge between the agent's plan and the
//! actual DNA storage operations.
//!
//! ```text
//! Plan → Executor → NucleOS (VFS) → Result
//! ```
//!
//! What a plan names outside the pool goes through [`Files`]: the file that is
//! stored, and the one that a retrieved file is written to.

use crate::tools::{tools_help, ToolName, ToolCall, ToolResult};
use crate::planner::{Plan, Planner};
use nucle_vfs::migrate::SUPPORTED_CODECS;
use nucle_vfs::pool_files::{is_pool_file, stored_name};
use nucle_vfs::pool_name::{self, Found};
use nucle_vfs::syscall::{CodecKind, NucleOS};
use std::fmt;
use std::io::Write;
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// Files outside the pool
// ---------------------------------------------------------------------------

/// The files on the disk that a plan reads and writes.
pub trait Files {
    /// The bytes of the file at `path`.
    fn read(&self, path: &str) -> Result<Vec<u8>, String>;

    /// Whether [`Self::write`] could write there, for a plan to ask before it
    /// does the work. One that exists is only replaced with `replace`.
    fn check(&self, path: &str, replace: bool) -> Result<(), String>;

    /// Writes the file at `path`.
    fn write(&self, path: &str, data: &[u8], replace: bool) -> Result<(), String>;
}

/// The files by their path from one folder.
#[derive(Debug, Clone)]
pub struct Folder(pub PathBuf);

impl Folder {
    /// The folder that the program runs in.
    pub fn current() -> Self {
        Folder(PathBuf::new())
    }
}

/// What a file that is in the way is answered with.
pub fn exists_already(path: &str) -> String {
    format!("'{path}' exists already and was not replaced; end the sentence with \"and replace it\" to replace it")
}

impl Files for Folder {
    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        let at = self.0.join(path);
        if at.is_dir() {
            return Err(format!("'{path}' is a folder; name one file in it"));
        }
        nucle_vfs::input::read(at).map_err(|e| format!("could not read the file '{path}': {e}"))
    }

    fn check(&self, path: &str, replace: bool) -> Result<(), String> {
        let at = self.0.join(path);
        if is_pool_file(&at) {
            return Err(format!("'{path}' is one of the files a pool is kept in; write to another file"));
        }
        if at.is_dir() {
            return Err(format!("'{path}' is a folder; name a file in it"));
        }
        if !replace && at.exists() { Err(exists_already(path)) } else { Ok(()) }
    }

    fn write(&self, path: &str, data: &[u8], replace: bool) -> Result<(), String> {
        self.check(path, replace)?;
        let mut open = std::fs::OpenOptions::new();
        let open = if replace { open.write(true).create(true).truncate(true) } else { open.write(true).create_new(true) };
        open.open(self.0.join(path)).and_then(|mut file| file.write_all(data)).map_err(|e| match e.kind() {
            std::io::ErrorKind::AlreadyExists => exists_already(path),
            _ => format!("could not write '{path}': {e}"),
        })
    }
}

// ---------------------------------------------------------------------------
// Execution Result
// ---------------------------------------------------------------------------

/// Result of executing an entire plan.
#[derive(Debug, Clone)]
pub struct ExecutionReport {
    /// The plan that was executed.
    pub plan_description: String,
    /// Results for each step.
    pub step_results: Vec<StepResult>,
    /// Whether all steps succeeded.
    pub success: bool,
}

/// Result of a single step in the plan.
#[derive(Debug, Clone)]
pub struct StepResult {
    /// The tool that was called.
    pub tool: String,
    /// The tool's result.
    pub result: ToolResult,
}

impl fmt::Display for ExecutionReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let icon = if self.success { "✓" } else { "✗" };
        writeln!(f, "[{}] {}", icon, self.plan_description)?;
        for (i, step) in self.step_results.iter().enumerate() {
            writeln!(f, "  Step {}: [{}] {}", i + 1, step.tool, step.result)?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Executor
// ---------------------------------------------------------------------------

/// The stored file that a tool call is about, under the name the pool has it by
/// or will have.
pub fn stored_file(os: &NucleOS, call: &ToolCall) -> Option<Found> {
    let name = call.get_arg("filename")?;
    if call.tool != ToolName::StoreFile {
        return Some(pool_name::named(&os.catalog, name));
    }
    // A file is known by its whole path, if the pool has one under that.
    let path = call.get_arg("path").filter(|path| stored_name(path) == name);
    Some(pool_name::for_store(&os.catalog, path.unwrap_or(name)))
}

/// Executes plans against a NucleOS instance.
pub struct Executor;

impl Executor {
    /// Execute a plan against the given NucleOS instance, with the files of
    /// the folder the program runs in.
    pub fn execute(os: &mut NucleOS, plan: &Plan) -> ExecutionReport {
        Self::execute_with(os, plan, &Folder::current())
    }

    /// Execute a plan against the given NucleOS instance, with `files` for
    /// those it names outside the pool.
    ///
    /// The steps after one that failed are not done, and their results say so: a
    /// plan can store a file under a new name and then delete the old one. What
    /// the steps before it did stays done.
    pub fn execute_with(os: &mut NucleOS, plan: &Plan, files: &dyn Files) -> ExecutionReport {
        let mut step_results = Vec::new();
        let mut failed = None;

        for (i, call) in plan.steps.iter().enumerate() {
            let result = match failed {
                Some(step) => ToolResult::err(&format!("not done, because step {step} failed")),
                None => Self::execute_tool(os, call, files),
            };
            if !result.success && failed.is_none() {
                failed = Some(i + 1);
            }
            step_results.push(StepResult {
                tool: call.tool.as_str().to_string(),
                result,
            });
        }

        ExecutionReport {
            plan_description: plan.description.clone(),
            step_results,
            success: failed.is_none(),
        }
    }

    /// Execute a single tool call. The stored file it names is the one the pool
    /// has under any spelling of its path, as for the commands.
    fn execute_tool(os: &mut NucleOS, call: &ToolCall, files: &dyn Files) -> ToolResult {
        let found = match (call.tool, call.get_arg("filename")) {
            (ToolName::DeleteFile | ToolName::MigrateFile, Some(name)) => match pool_name::to_change(os, name) {
                Ok(found) => found,
                Err(why) => return ToolResult::err(&why),
            },
            _ => match stored_file(os, call) {
                Some(found) => found,
                None => return Self::execute_named(os, call, files),
            },
        };
        let mut call = call.clone();
        call.args.iter_mut().filter(|(name, _)| name.as_str() == "filename").for_each(|(_, value)| value.clone_from(&found.name));
        let mut result = Self::execute_named(os, &call, files);
        if let Some(note) = found.note() {
            result.message += &format!(" ({note})");
        }
        result
    }

    fn execute_named(os: &mut NucleOS, call: &ToolCall, files: &dyn Files) -> ToolResult {
        match call.tool {
            ToolName::StoreFile => Self::exec_store(os, call, files),
            ToolName::RetrieveFile => Self::exec_retrieve(os, call, files),
            ToolName::SearchFiles => Self::exec_search(os, call),
            ToolName::PoolStatus => Self::exec_status(os),
            ToolName::DeleteFile => Self::exec_delete(os, call),
            ToolName::ListFiles => Self::exec_list(os),
            ToolName::MigrateFile => Self::exec_migrate(os, call),
            ToolName::Help => Self::exec_help(),
        }
    }

    /// Execute store_file tool, on the file at `path` or the text in `data`.
    fn exec_store(os: &mut NucleOS, call: &ToolCall, files: &dyn Files) -> ToolResult {
        let store = |os: &mut NucleOS| {
            let filename = call.require_arg("filename")?;
            let redundancy = number(call, "redundancy")?.unwrap_or(2);
            let codec = match call.get_arg("codec") {
                Some(name) => CodecKind::from_codec_name(name).ok_or_else(|| format!("unknown codec '{name}'; expected one of {}", SUPPORTED_CODECS.join(", ")))?,
                None => CodecKind::Ternary,
            };
            let (data, from) = match (call.get_arg("path"), call.get_arg("data")) {
                (Some(path), None) => (files.read(path)?, format!("the file '{path}'")),
                (None, Some(text)) => (text.as_bytes().to_vec(), "the text in the sentence".to_string()),
                (None, None) => return Err("missing required argument: path or data".to_string()),
                (Some(_), Some(_)) => return Err("path and data are both given; a store is of one of them".to_string()),
            };
            Ok((os.dna_write_with_codec(filename, &data, redundancy, codec)?, from))
        };
        match store(os) {
            Ok((result, from)) => ToolResult::ok_with_data(
                &format!("{result}, from {from}"),
                &format!(
                    "file_id={}, strands={}, parity={}",
                    result.file_id, result.data_strand_count, result.parity_strand_count
                ),
            ),
            Err(e) => ToolResult::err(&e),
        }
    }

    /// Execute retrieve_file tool. The bytes are written to `output`, or are the
    /// result's data if they are text.
    fn exec_retrieve(os: &mut NucleOS, call: &ToolCall, files: &dyn Files) -> ToolResult {
        let retrieve = |os: &mut NucleOS| {
            let filename = call.require_arg("filename")?;
            let output = call.get_arg("output");
            let replace = match call.get_arg("replace") {
                None | Some("false") => false,
                Some("true") => true,
                Some(other) => return Err(format!("replace is '{other}'; expected true or false")),
            };
            if let Some(path) = output {
                files.check(path, replace)?;
            }
            let data = os.dna_read(filename)?;
            if let Some(path) = output {
                files.write(path, &data, replace)?;
                return Ok(ToolResult::ok(&format!("Retrieved '{filename}' ({} bytes) and wrote it to '{path}'", data.len())));
            }
            let size = data.len();
            match String::from_utf8(data) {
                Ok(text) if !text.contains('\0') => Ok(ToolResult::ok_with_data(&format!("Retrieved '{filename}' ({size} bytes)"), &text)),
                _ => {
                    let leaf = filename.rsplit(['/', '\\']).next().unwrap_or(filename);
                    Err(format!("'{filename}' is {size} bytes that are not text and cannot be shown; say where to write it, such as: retrieve {} to {}", quoted(filename), quoted(&format!("copy-of-{leaf}"))))
                }
            }
        };
        let mut result = retrieve(os).unwrap_or_else(|e: String| ToolResult::err(&e));
        if call.get_arg("filename").is_some_and(|name| os.may_be_older(name)) {
            // It is shown or written, and is not what the sentence asks for.
            result.success = false;
            result.message += ". That is older than what was stored last under the name, or can be, which was lost with a damaged state of the pool. To settle it, store it again";
        }
        result
    }

    /// Execute search_files tool.
    fn exec_search(os: &mut NucleOS, call: &ToolCall) -> ToolResult {
        let query = match call.require_arg("query") {
            Ok(q) => q,
            Err(e) => return ToolResult::err(&e),
        };
        let top_k = match number(call, "top_k") {
            Ok(top_k) => top_k.unwrap_or(5),
            Err(e) => return ToolResult::err(&e),
        };

        let (found, says) = Self::matching(os, query);
        if found.is_empty() {
            return ToolResult::ok(&says);
        }
        let shown = if found.len() > top_k { format!("the first {top_k} of {}", found.len()) } else { found.len().to_string() };
        let output: String = found.iter().take(top_k).enumerate().map(|(i, (_, shown))| format!("  {}. {shown}\n", i + 1)).collect();
        ToolResult::ok_with_data(&format!("{says}: {shown}"), &output)
    }

    /// The files that `query` is for, each with its name and how to show it, and
    /// in which way they are: those of a kind, those with its words in their
    /// names, and if there are none all of them, ranked by a resemblance that is
    /// not of meaning.
    fn matching(os: &NucleOS, query: &str) -> (Vec<(String, String)>, String) {
        let results = os.dna_search(query, usize::MAX);
        let ranked: Vec<(String, String)> = results.iter().map(|found| (found.meta.as_ref().map_or(String::new(), |meta| meta.filename.to_lowercase()), found.to_string())).collect();
        if ranked.is_empty() && os.dna_list("").is_empty() {
            return (ranked, "No files stored".to_string());
        }
        if query.split_whitespace().any(|word| ["name:", "type:", "size:"].iter().any(|filter| word.starts_with(filter))) {
            let says = if ranked.is_empty() { "No matching files found".to_string() } else { format!("Files that fit '{query}'") };
            return (ranked, says);
        }
        let lower = query.to_lowercase();
        let words: Vec<&str> = lower.split_whitespace().map(|word| word.trim_matches('"')).collect();
        let files = words.iter().any(|word| ["file", "files"].contains(word));
        let terms: Vec<&str> = words.iter().copied().filter(|word| !["file", "files", "all", "any", "the", "a", "my", "named", "called"].contains(word)).collect();
        if let [term] = terms[..] {
            if let Some((_, kind, extensions)) = KINDS.iter().find(|(words, ..)| words.contains(&term) && (files || term.ends_with('s'))) {
                let found: Vec<_> = ranked.into_iter().filter(|(name, _)| name.rsplit_once('.').is_some_and(|(_, extension)| extensions.contains(&extension))).collect();
                let which = extensions.iter().map(|extension| format!(".{extension}")).collect::<Vec<_>>().join(", ");
                let says = if found.is_empty() { format!("No file is of the kind {kind} by its name ({which})") } else { format!("Files that by their names are {kind}s ({which})") };
                return (found, says);
            }
        }
        if terms.is_empty() {
            return (ranked, "All files".to_string());
        }
        let said = terms.join(" ");
        let (with, without): (Vec<_>, Vec<_>) = ranked.into_iter().partition(|(name, _)| terms.iter().all(|term| name.contains(term)));
        if !with.is_empty() {
            return (with, format!("Files with '{said}' in their names"));
        }
        (without, format!("No file has '{said}' in its name. The nearest by the look of name, type and size, which says nothing of what is in them"))
    }

    /// Execute pool_status tool.
    fn exec_status(os: &mut NucleOS) -> ToolResult {
        let status = os.dna_stat();
        ToolResult::ok_with_data(
            &format!("{} files, {} strands", status.file_count, status.total_strands),
            &format!("{}", status),
        )
    }

    /// Execute delete_file tool.
    fn exec_delete(os: &mut NucleOS, call: &ToolCall) -> ToolResult {
        let filename = match call.require_arg("filename") {
            Ok(f) => f,
            Err(e) => return ToolResult::err(&e),
        };

        match os.dna_delete(filename) {
            Ok(result) => ToolResult::ok(
                &format!("Deleted '{}' ({} strands across {} version(s))", result.filename, result.strands_removed, result.versions_removed),
            ),
            Err(e) => ToolResult::err(&e),
        }
    }

    /// Execute migrate_file tool.
    fn exec_migrate(os: &mut NucleOS, call: &ToolCall) -> ToolResult {
        let filename = match call.require_arg("filename") {
            Ok(f) => f,
            Err(e) => return ToolResult::err(&e),
        };

        let redundancy = match number(call, "redundancy") {
            Ok(redundancy) => redundancy,
            Err(e) => return ToolResult::err(&e),
        };
        let codec = call.get_arg("codec");

        match nucle_vfs::migrate::migrate_object(os, filename, redundancy, codec) {
            Ok(manifest) => ToolResult::ok_with_data(
                &format!("Migrated '{}' successfully", filename),
                &format!(
                    "archive_id={}, codec={}, redundancy={}, profile={}",
                    manifest.archive_id, manifest.codec, manifest.redundancy, manifest.profile
                ),
            ),
            Err(e) => ToolResult::err(&e),
        }
    }

    /// Execute help tool -- lists every tool and its parameters. Doesn't
    /// touch the VFS at all, unlike every other tool, but goes through the
    /// same Plan/Executor pipeline as everything else rather than a
    /// separate short-circuit, since PoolStatus/ListFiles already establish
    /// the precedent of a tool needing no arguments.
    fn exec_help() -> ToolResult {
        ToolResult::ok_with_data("Available tools", &tools_help())
    }

    /// Execute list_files tool.
    fn exec_list(os: &mut NucleOS) -> ToolResult {
        let status = os.dna_stat();

        if status.files.is_empty() {
            return ToolResult::ok("No files stored");
        }

        let mut output = format!("{} files:\n", status.file_count);
        for fi in &status.files {
            output.push_str(&format!(
                "  {} ({} B, {}d+{}p strands, {:.1}×)\n",
                fi.filename, fi.size, fi.data_strands, fi.parity_strands, fi.redundancy
            ));
        }

        ToolResult::ok_with_data(
            &format!("{} files in pool", status.file_count),
            &output,
        )
    }

    // -----------------------------------------------------------------------
    // Convenience: plan + execute in one call
    // -----------------------------------------------------------------------

    /// Parse a natural language command, plan it, and execute it, unless it
    /// deletes: no one is there to be asked, so [`Self::run_with`] has to be told.
    pub fn run(os: &mut NucleOS, command: &str) -> Result<ExecutionReport, String> {
        Self::run_with(os, command, &Folder::current(), false)
    }

    /// The same with `files` for those that the command names outside the pool,
    /// and with `confirm` for a command that may delete a file, which takes every
    /// version of it.
    pub fn run_with(os: &mut NucleOS, command: &str, files: &dyn Files, confirm: bool) -> Result<ExecutionReport, String> {
        let plan = Planner::plan(command)?;
        if let Some(name) = plan.deletes().filter(|_| !confirm) {
            return Err(format!("nothing was deleted: this removes '{name}' and every stored version, and there is no way back; confirm it with Executor::run_with"));
        }
        Ok(Self::execute_with(os, &plan, files))
    }
}

/// The words for a kind of file, what to call it, and the extensions of it.
const KINDS: [(&[&str], &str, &[&str]); 2] = [
    (&["text"], "text file", &["txt", "md", "log", "csv"]),
    (&["image", "images", "picture", "pictures", "photo", "photos"], "image", &["jpg", "jpeg", "png", "gif", "bmp"]),
];

/// A number among the arguments of a call. One that is none is an error, and
/// not what the tool does without it.
fn number(call: &ToolCall, name: &str) -> Result<Option<usize>, String> {
    call.get_arg(name).map(|value| value.parse().map_err(|_| format!("{name} is '{value}'; expected a whole number"))).transpose()
}

/// A name as a sentence has to have it.
fn quoted(name: &str) -> String {
    if name.contains(char::is_whitespace) || !name.contains(['.', '/']) { format!("\"{name}\"") } else { name.to_string() }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_execute_store_and_retrieve() {
        let mut os = NucleOS::new(10);

        // Store
        let report = Executor::run(&mut os, "store \"test.txt\" data \"hello world\"").unwrap();
        assert!(report.success);

        // Retrieve
        let report = Executor::run(&mut os, "retrieve test.txt").unwrap();
        assert!(report.success);
    }

    /// A folder on the disk with a file in it.
    fn folder(name: &str) -> Folder {
        let dir = std::env::temp_dir().join(format!("nucle_agent_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "from the disk").unwrap();
        Folder(dir)
    }

    #[test]
    fn a_plan_reads_and_writes_the_files_of_its_folder() {
        let (mut os, folder) = (NucleOS::new(10), folder("reads"));
        let mut run = |command: &str| {
            let report = Executor::run_with(&mut os, command, &folder, false).unwrap();
            (report.success, report.step_results[0].result.message.clone())
        };
        assert!(run("store a.txt").1.ends_with("from the file 'a.txt'"));
        assert!(run("retrieve a.txt to b.txt").0);
        assert_eq!(std::fs::read(folder.0.join("b.txt")).unwrap(), b"from the disk");
        for (command, says) in [("retrieve a.txt to b.txt", "'b.txt' exists already"), ("store missing.txt", "could not read the file 'missing.txt'"), ("retrieve a.txt to none/b.txt", "could not write 'none/b.txt'")] {
            let (done, message) = run(command);
            assert!(!done && message.contains(says), "{command}: {message}");
        }
        std::fs::remove_dir_all(folder.0).unwrap();
    }

    /// A store that fails, and then a delete of the original.
    #[test]
    fn nothing_is_done_after_a_step_that_failed() {
        let (mut os, folder) = (NucleOS::new(10), folder("stops"));
        os.dna_write("old.txt", b"the only copy", 2).unwrap();
        let store = |path: &str| ToolCall::new(ToolName::StoreFile).arg("filename", path).arg("path", path);
        let delete = ToolCall::new(ToolName::DeleteFile).arg("filename", "old.txt");
        let plan = Plan::new("Move").step(store("a.txt")).step(store("missing.txt")).step(delete.clone()).step(ToolCall::new(ToolName::ListFiles));
        let report = Executor::execute_with(&mut os, &plan, &folder);
        assert!(!report.success);
        assert_eq!(report.step_results.iter().map(|step| step.result.success).collect::<Vec<_>>(), [true, false, false, false]);
        assert_eq!(report.step_results.iter().map(|step| step.tool.as_str()).collect::<Vec<_>>(), ["store_file", "store_file", "delete_file", "list_files"]);
        for step in &report.step_results[2..] {
            assert_eq!(step.result.message, "not done, because step 2 failed");
        }
        assert_eq!(os.dna_read("old.txt").unwrap(), b"the only copy");
        // In the other order both are done.
        assert!(Executor::execute_with(&mut os, &Plan::new("Move").step(store("a.txt")).step(delete), &folder).success);
        assert!(os.dna_read("old.txt").is_err());
        std::fs::remove_dir_all(folder.0).unwrap();
    }

    /// No one is in front of a library call to be asked.
    #[test]
    fn a_sentence_deletes_only_if_the_caller_says_so() {
        let mut os = NucleOS::new(10);
        os.dna_write("a.txt", b"kept", 2).unwrap();
        for refused in [Executor::run(&mut os, "delete a.txt"), Executor::run_with(&mut os, "delete a.txt", &Folder::current(), false)] {
            let why = refused.unwrap_err();
            assert!(why.contains("'a.txt' and every stored version") && why.contains("run_with"), "{why}");
        }
        assert_eq!(os.dna_read("a.txt").unwrap(), b"kept");
        // Anything else needs no such word, and a delete that has it is done.
        assert!(Executor::run_with(&mut os, "retrieve a.txt", &Folder::current(), false).unwrap().success);
        assert!(Executor::run_with(&mut os, "delete a.txt", &Folder::current(), true).unwrap().success);
        assert!(os.dna_read("a.txt").is_err());
    }

    /// A program that makes its own calls is told what is wrong with them. They
    /// went on with what the tool does without the argument.
    #[test]
    fn an_argument_that_is_wrong_is_an_error() {
        let mut os = NucleOS::new(10);
        os.dna_write("a.txt", b"as it was", 2).unwrap();
        let store = || ToolCall::new(ToolName::StoreFile).arg("filename", "a.txt");
        let migrate = || ToolCall::new(ToolName::MigrateFile).arg("filename", "a.txt");
        for (call, says) in [
            (store().arg("data", "x").arg("redundancy", "3x"), "redundancy is '3x'"),
            (store().arg("data", "x").arg("codec", "morse"), "unknown codec 'morse'"),
            (store(), "path or data"),
            (store().arg("data", "x").arg("path", "a.txt"), "path and data are both given"),
            (migrate().arg("redundancy", "-1"), "redundancy is '-1'"),
            (ToolCall::new(ToolName::SearchFiles).arg("query", "a").arg("top_k", "all"), "top_k is 'all'"),
            (ToolCall::new(ToolName::RetrieveFile).arg("filename", "a.txt").arg("output", "a.txt").arg("replace", "yes"), "replace is 'yes'"),
        ] {
            let report = Executor::execute(&mut os, &Plan::new("").step(call.clone()));
            assert!(!report.success && report.step_results[0].result.message.contains(says), "{call}: {report}");
        }
        assert_eq!(os.dna_history("a.txt").len(), 1);
        assert_eq!(os.dna_read("a.txt").unwrap(), b"as it was");
    }

    #[test]
    fn test_execute_status() {
        let mut os = NucleOS::new(10);
        let report = Executor::run(&mut os, "pool status").unwrap();
        assert!(report.success);
    }

    #[test]
    fn test_execute_list_empty() {
        let mut os = NucleOS::new(10);
        let report = Executor::run(&mut os, "list files").unwrap();
        assert!(report.success);
        assert!(report.step_results[0].result.message.contains("No files"));
    }

    #[test]
    fn test_execute_store_list_delete() {
        let mut os = NucleOS::new(10);

        // Store directly via NucleOS for reliable data
        os.dna_write("notes.txt", b"my notes", 0).unwrap();

        // List
        let report = Executor::run(&mut os, "list files").unwrap();
        let data = report.step_results[0].result.data.as_ref().unwrap();
        assert!(data.contains("notes.txt"), "list should contain notes.txt, got: {}", data);

        // Delete
        let report = Executor::run_with(&mut os, "delete notes.txt", &Folder::current(), true).unwrap();
        assert!(report.success);

        // List again — empty
        let report = Executor::run(&mut os, "list files").unwrap();
        assert!(report.step_results[0].result.message.contains("No files"));
    }

    #[test]
    fn test_execute_search() {
        let mut os = NucleOS::new(10);
        Executor::run(&mut os, "store readme.txt data \"hello\"").unwrap();

        let report = Executor::run(&mut os, "search readme").unwrap();
        assert!(report.success);
    }

    #[test]
    fn test_execute_retrieve_nonexistent() {
        let mut os = NucleOS::new(10);
        let report = Executor::run(&mut os, "retrieve missing.txt").unwrap();
        assert!(!report.success);
    }

    #[test]
    fn test_execution_report_display() {
        let mut os = NucleOS::new(10);
        let report = Executor::run(&mut os, "status").unwrap();
        let display = format!("{}", report);
        assert!(display.contains("✓"));
    }

    #[test]
    fn test_execute_help_lists_tools_not_pool_status() {
        // Regression guard: the "help" command used to silently execute
        // PoolStatus instead of real help text.
        let mut os = NucleOS::new(10);
        let report = Executor::run(&mut os, "help").unwrap();
        assert!(report.success);
        assert_eq!(report.step_results[0].tool, "help");
        let data = report.step_results[0].result.data.as_ref().unwrap();
        assert!(data.contains("store_file"));
        assert!(data.contains("migrate_file"));
    }

    #[test]
    fn test_execute_migrate_redundancy() {
        let mut os = NucleOS::new(10);
        os.dna_write("notes.txt", b"agent migrate test data", 2).unwrap();

        let report = Executor::run(&mut os, "migrate notes.txt to 5x redundancy").unwrap();
        assert!(report.success, "migrate failed: {:?}", report.step_results[0].result);

        // The file must still be readable after migration.
        let report = Executor::run(&mut os, "retrieve notes.txt").unwrap();
        assert!(report.success);
    }

    #[test]
    fn test_execute_migrate_nonexistent_file_fails() {
        let mut os = NucleOS::new(10);
        let report = Executor::run(&mut os, "migrate missing.txt to 3x redundancy").unwrap();
        assert!(!report.success);
    }

    #[test]
    fn test_store_with_redundancy() {
        let mut os = NucleOS::new(10);

        // Use direct NucleOS API to verify ECC integration
        os.dna_write("backup.dat", b"important backup data", 4).unwrap();

        let status = os.dna_stat();
        assert!(status.parity_strands > 0, "should have parity strands with redundancy=4");
        assert!(status.redundancy > 1.0);
    }
}
