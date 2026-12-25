//! What a vendor's word for the state of an order means.
//!
//! Neither Twist nor IDT documents the words publicly, so what is known is a few
//! that can only mean one thing. They are looked for as whole words: "incomplete"
//! has "complete" in it, and "not shipped" is no "shipped". An order is only taken
//! for finished if nothing in what the vendor says is unknown. Otherwise it goes
//! on, and the vendor's words are given as they are.

use crate::provider::JobStatus;

/// How a word for a failure begins: "cancelled", "canceled", "cancelling".
const FAILED: &[&str] = &["cancel", "fail", "error", "reject", "declin", "refus", "denied", "abort", "expired", "void", "terminat"];
const DONE: &[&str] = &["complete", "completed", "shipped", "delivered", "fulfilled"];
const GOING_ON: &[&str] = &[
    "pending", "received", "submitted", "accepted", "approved", "queued", "open", "new", "started", "running", "progress", "processing", "production", "manufacturing", "synthesis", "synthesizing",
];
/// Words that turn the next one round.
const NO: &[&str] = &["not", "no", "non", "never", "without", "0"];
/// Words that change nothing.
const FILLERS: &[&str] = &["order", "orders", "your", "the", "item", "items", "oligo", "oligos", "pool", "status", "is", "in", "was", "has", "have", "been", "all", "fully", "successfully", "and"];

/// The words in small letters: `NotShipped`, `not_shipped` and `Not shipped` have
/// the same two, and so do `QCFailed` and `QC failed`.
fn words(status: &str) -> Vec<String> {
    let mut words = vec![String::new()];
    let mut before = ' ';
    let mut chars = status.chars().peekable();
    while let Some(c) = chars.next() {
        let begins = c.is_uppercase() && (!before.is_uppercase() || chars.peek().is_some_and(|next| next.is_lowercase()));
        if !c.is_alphanumeric() || begins {
            words.push(String::new());
        }
        if c.is_alphanumeric() {
            words.last_mut().expect("there is one").extend(c.to_lowercase());
        }
        before = c;
    }
    words.retain(|word| !word.is_empty());
    words
}

/// What `status`, which `vendor` gives an order, says of it.
pub(crate) fn of_order(vendor: &str, status: &str) -> JobStatus {
    let said = format!("{vendor} order status: {status}");
    let words = words(status);
    let has = |known: &[&str]| words.iter().any(|word| known.contains(&word.as_str()));
    let only = |known: &[&str]| has(known) && words.iter().all(|word| known.contains(&word.as_str()) || FILLERS.contains(&word.as_str()));
    // "no errors", and "error free" where that is all there is after it.
    let is_no_failure = |at: usize| at > 0 && NO.contains(&words[at - 1].as_str()) || words[at + 1..] == ["free"];
    if (0..words.len()).any(|at| FAILED.iter().any(|stem| words[at].starts_with(stem)) && !is_no_failure(at)) {
        JobStatus::Failed(said)
    } else if only(DONE) {
        JobStatus::Complete(said)
    } else if only(GOING_ON) {
        JobStatus::Running
    } else {
        JobStatus::RunningAs(said)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vendors_words_are_read_whole() {
        let is = |status: &str| match of_order("Twist", status) {
            JobStatus::Complete(said) if said.contains(status) => "complete",
            JobStatus::Failed(said) if said.contains(status) => "failed",
            JobStatus::RunningAs(said) if said.contains(status) => "running as",
            JobStatus::Running => "running",
            other => panic!("{status}: {other:?}"),
        };
        for (status, expected) in [
            ("Complete", "complete"), ("completed", "complete"), ("SHIPPED", "complete"), ("Order shipped", "complete"), ("order_delivered", "complete"), ("Fulfilled", "complete"),
            ("All items have been shipped", "complete"), ("shipped and delivered", "complete"),
            ("not shipped", "running as"), ("NotShipped", "running as"), ("not_shipped", "running as"), ("Incomplete", "running as"), ("unfulfilled", "running as"), ("undelivered", "running as"),
            ("to be shipped", "running as"), ("Will be shipped on Monday", "running as"), ("partially shipped", "running as"), ("ready to be delivered", "running as"),
            ("shipped 3 of 10", "running as"), ("delivered?", "complete"), ("not complete", "running as"), ("awaiting shipment", "running as"), ("completed: no", "running as"),
            ("cancelled", "failed"), ("Canceled by customer", "failed"), ("QC failed", "failed"), ("failed, not shipped", "failed"), ("not shipped: payment error", "failed"), ("complete with errors", "failed"),
            ("shipping error", "failed"), ("OrderRejected", "failed"), ("no errors", "running as"), ("not cancelled", "running as"), ("error-free", "running as"), ("terror", "running as"),
            ("QCFailed", "failed"), ("cancelling", "failed"), ("Cancellation requested", "failed"), ("Denied", "failed"), ("errored", "failed"), ("Error: free shipping", "failed"),
            ("OligoQCFailedAtStep2", "failed"), ("PaymentDeclined", "failed"), ("refusal", "failed"), ("QCPassed", "running as"), ("order is error free", "running as"), ("non-failing", "running as"),
            ("quote expires on 5 May", "running as"), ("DNAShipped", "running as"), ("ORDER_SHIPPED", "complete"),
            ("in_progress", "running"), ("In production", "running"), ("Order received", "running"), ("PROCESSING", "running"),
            ("on hold", "running as"), ("", "running as"), ("42", "running as"), ("expédié", "running as"),
        ] {
            assert_eq!(is(status), expected, "{status:?}");
        }
    }
}
