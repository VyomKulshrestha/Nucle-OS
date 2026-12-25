//! How a command ends that did not do what it was told: it says why on standard
//! error, and exits with 1. With `--json` a value on standard output says so as
//! well, since a script reads that. The same goes for what was wrong with a pool or
//! an image that could be opened all the same.

use serde::Serialize;
use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

static JSON: AtomicBool = AtomicBool::new(false);
/// What was said of the pool or image that the answer is about.
static NOTICE: Mutex<Option<String>> = Mutex::new(None);

/// Whether the answers of this command are JSON.
pub fn answers_in_json(json: bool) {
    JSON.store(json, Ordering::Relaxed);
}

/// `eprintln!` and the end of the command.
macro_rules! fail {
    ($($why:tt)*) => { $crate::failure::fail(format!($($why)*)) };
}

pub fn fail(why: String) -> ! {
    eprintln!("{why}");
    end_because(&why)
}

/// The same for one that has said why.
pub fn end_because(why: &str) -> ! {
    answer(why);
    std::process::exit(1);
}

/// The answer of a command that failed and has no more to say, with `--json`.
pub fn answer(why: &str) {
    if JSON.load(Ordering::Relaxed) {
        println!("{}", with_notice(with_failure(serde_json::json!({}), why)));
    }
}

/// Warns of what was wrong with the pool or image that was opened. The answer in
/// JSON has it too, as `recovery_notice`: a script does not read warnings.
pub fn warn(notice: &str) {
    eprintln!("Warning: {notice}");
    *NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(notice.to_string());
}

/// Prints the answer of a command in JSON.
pub fn print(answer: &impl Serialize) {
    let noticed = NOTICE.lock().unwrap_or_else(|e| e.into_inner()).is_some();
    let text = if noticed { serde_json::to_string_pretty(&with_notice(serde_json::to_value(answer).unwrap())) } else { serde_json::to_string_pretty(answer) };
    println!("{}", text.unwrap());
}

/// The same on one line.
pub fn print_line(answer: Value) {
    println!("{}", with_notice(answer));
}

fn with_notice(answer: Value) -> Value {
    let Some(notice) = NOTICE.lock().unwrap_or_else(|e| e.into_inner()).clone() else { return answer };
    let mut answer = or_results(answer);
    answer["recovery_notice"] = notice.into();
    answer
}

/// Only an object can say something besides, so a list becomes its `results`.
fn or_results(value: Value) -> Value {
    if value.is_object() { value } else { serde_json::json!({ "results": value }) }
}

/// `value`, the answer of a command that did a part or found something wrong,
/// and that it failed.
pub fn with_failure(value: Value, why: &str) -> Value {
    let mut value = or_results(value);
    value["ok"] = false.into();
    value["error"] = serde_json::json!({ "message": why });
    value
}
