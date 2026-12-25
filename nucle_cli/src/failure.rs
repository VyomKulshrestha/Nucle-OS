//! How a command ends that did not do what it was told: it says why on standard
//! error, and exits with 1. With `--json` a value on standard output says so as
//! well, since a script reads that.

use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};

static JSON: AtomicBool = AtomicBool::new(false);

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
        println!("{}", with_failure(serde_json::json!({}), why));
    }
}

/// `value`, the answer of a command that did a part or found something wrong,
/// and that it failed. Of a list it becomes `results`.
pub fn with_failure(value: Value, why: &str) -> Value {
    let mut value = if value.is_object() { value } else { serde_json::json!({ "results": value }) };
    value["ok"] = false.into();
    value["error"] = serde_json::json!({ "message": why });
    value
}
