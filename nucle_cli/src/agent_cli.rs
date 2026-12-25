//! `nucle agent`: a command in a sentence.
//!
//! What the sentence asks for is `nucle_agent`'s to read. Here it gets what the
//! command that does the same asks for: `--confirm` for a delete, the rules for
//! files that are written, the pool's lock for a change and none for a look, and
//! an exit code.

use crate::output_file::OutputFile;
use crate::{check_the_key_is_for, must_be_there, note_strands_outside_practice, record_reads, try_change_pool_if, try_open_pool};
use nucle_agent::executor::{exists_already, stored_file, ExecutionReport, Executor, Files, Folder, StepResult};
use nucle_agent::planner::{Plan, Planner};
use nucle_agent::tools::{ToolName, ToolResult};
use nucle_vfs::pool_name::Found;
use nucle_vfs::syscall::NucleOS;
use nucle_vfs::update::PoolAt;
use std::cell::RefCell;
use std::path::Path;

/// The files of the folder that the command runs in, written as every command
/// writes its output.
#[derive(Default)]
struct Here {
    /// The file to store, read before the pool is opened: no one waits for that,
    /// and without the file there is no pool to make.
    to_store: RefCell<Option<(String, Vec<u8>)>>,
}

impl Files for Here {
    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        match self.to_store.take() {
            Some((read, data)) if read == path => Ok(data),
            _ => Folder::current().read(path),
        }
    }

    fn check(&self, path: &str, replace: bool) -> Result<(), String> {
        OutputFile::new(path, true).check()?;
        if !replace && Path::new(path).is_file() {
            return Err(exists_already(path));
        }
        Folder::current().check(path, replace)
    }

    fn write(&self, path: &str, data: &[u8], replace: bool) -> Result<(), String> {
        self.check(path, replace)?;
        OutputFile::new(path, replace).write(data)
    }
}

pub fn cmd_agent(words: &[String], confirm: bool, pool: &PoolAt, json: bool) {
    let (command, confirm) = sentence(words, confirm);
    if command.is_empty() && !json {
        println!("Usage: nucle agent <natural language command>");
        println!("\nIt does what the whole sentence says, or nothing. Examples:");
        println!("  nucle agent store readme.txt with 3x redundancy");
        println!("  nucle agent store readme.txt as notes/readme.txt using the yin-yang codec");
        println!("  nucle agent \"store the text 'hello' as hello.txt\"");
        println!("  nucle agent retrieve readme.txt");
        println!("  nucle agent retrieve readme.txt to copy.txt");
        println!("  nucle agent migrate readme.txt to codec hedges with 4x redundancy");
        println!("  nucle agent search for text files");
        println!("  nucle agent list files");
        println!("  nucle agent pool status");
        println!("  nucle agent delete readme.txt --confirm");
        return;
    }

    let (plan, done) = match Planner::plan(&command) {
        Ok(plan) => {
            let done = run(&plan, confirm, pool);
            (Some(plan), done)
        }
        Err(why) => (None, Err(why)),
    };
    let failed = match &done {
        Ok(report) => report.step_results.iter().find(|step| !step.result.success).map(|step| step.result.message.clone()),
        Err(why) => Some(why.clone()),
    };
    if json {
        let steps = done.as_ref().map(|report| report.step_results.as_slice()).unwrap_or_default();
        let steps: Vec<_> = plan.iter().flat_map(|plan| &plan.steps).zip(steps).map(|(call, step)| {
            let arguments: serde_json::Map<_, _> = call.args.iter().map(|(name, value)| (name.clone(), value.as_str().into())).collect();
            serde_json::json!({ "tool": step.tool, "arguments": arguments, "ok": step.result.success, "message": step.result.message, "data": step.result.data })
        }).collect();
        let value = serde_json::json!({ "ok": failed.is_none(), "command": command, "plan": plan.map(|plan| plan.description), "steps": steps, "error": failed.as_ref().map(|why| serde_json::json!({ "message": why })) });
        println!("{}", serde_json::to_string_pretty(&value).unwrap());
    } else {
        match &done {
            Ok(report) if failed.is_none() => println!("{report}"),
            Ok(report) => eprint!("{report}"),
            Err(why) => eprintln!("Agent error: {why}"),
        }
    }
    if failed.is_some() {
        std::process::exit(1);
    }
}

/// The sentence that `words` are, and whether it confirms: with the flag, or
/// with `--confirm` as a word of its own at the end, for a sentence that is all in
/// quotes. Glued to a name it is a part of the name. A shell takes the
/// quotes off a name with spaces in it, which comes here as one word: it gets
/// them back, unless it is where a sentence begins, or has quotes itself.
fn sentence(words: &[String], confirm: bool) -> (String, bool) {
    let quoted = |(i, word): (usize, &String)| if i > 0 && word.contains(char::is_whitespace) && !word.contains('"') { format!("\"{word}\"") } else { word.clone() };
    let sentence = words.iter().enumerate().map(quoted).collect::<Vec<_>>().join(" ");
    match sentence.trim().strip_suffix("--confirm").filter(|before| before.ends_with(char::is_whitespace)) {
        Some(before) => (before.trim().to_string(), true),
        None => (sentence.trim().to_string(), confirm),
    }
}

/// Runs `plan`. If a step of it fails the pool is not saved, so it is what it
/// was.
fn run(plan: &Plan, confirm: bool, pool: &PoolAt) -> Result<ExecutionReport, String> {
    if let Some(name) = plan.deletes().filter(|_| !confirm) {
        return Err(format!("nothing was deleted: this removes '{name}' and every stored version, and there is no way back; rerun with --confirm"));
    }
    if plan.steps.iter().all(|call| call.tool == ToolName::Help) {
        // It is about no pool.
        return Ok(Executor::execute_with(&mut NucleOS::new(1), plan, &Here::default()));
    }
    if !plan.steps.iter().any(|call| call.tool.changes_pool()) {
        let mut os = try_open_pool(pool.dir, pool.passphrase)?;
        let report = Executor::execute_with(&mut os, plan, &Here::default());
        record_reads(pool, os);
        return Ok(report);
    }
    if !plan.steps.iter().any(|call| call.tool == ToolName::StoreFile) {
        check_the_key_is_for(pool.dir, pool.passphrase)?;
        must_be_there(pool.dir)?;
    }
    let here = Here::default();
    if let Some((call, path)) = plan.steps.iter().find_map(|call| Some((call, call.get_arg("path")?))) {
        match here.read(path) {
            Ok(data) => *here.to_store.borrow_mut() = Some((path.to_string(), data)),
            Err(why) => {
                let step = StepResult { tool: call.tool.as_str().to_string(), result: ToolResult::err(&why) };
                return Ok(ExecutionReport { plan_description: plan.description.clone(), step_results: vec![step], success: false });
            }
        }
    }
    let mut failed = None;
    let done = try_change_pool_if(pool, "Agent error", "nothing was changed", |os| {
        let report = Executor::execute_with(os, plan, &here);
        if let Some(step) = report.step_results.iter().find(|step| !step.result.success) {
            let why = step.result.message.clone();
            failed = Some(report);
            return Err(why);
        }
        for call in plan.steps.iter().filter(|call| call.tool != ToolName::DeleteFile) {
            let Some(Found { name, .. }) = stored_file(os, call) else { continue };
            note_strands_outside_practice(&name, &os.strands_outside_practice(&name));
        }
        Ok((report, true))
    });
    match failed {
        Some(report) => Ok(report),
        None => done.map_err(|why| why.trim_start_matches("Agent error: ").to_string()),
    }
}
