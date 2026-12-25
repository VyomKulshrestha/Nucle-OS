//! What the REST-based vendor adapters (`twist`, `idt`, `illumina`) share: a
//! `ureq::Agent`, and what they take for an answer.
//!
//! Every request has a connect/total timeout, so an unreachable or hung
//! vendor endpoint fails a `submit`/`status` call rather than blocking the
//! caller forever -- `Provider`'s interface is synchronous, so there is no
//! outer async timeout layer to rely on instead.

use crate::provider::NotStarted;
use serde::de::DeserializeOwned;
use std::time::Duration;
use ureq::http::{header::LOCATION, Response};

/// An agent that follows no redirect. A request holds credentials and may be
/// an order, and goes where the config says and nowhere else: another server's
/// answer says nothing about the order, and that server may be one the config
/// would not be allowed to name.
pub fn new_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(5)))
        .max_redirects(0)
        // `read_answer` looks at every status itself.
        .max_redirects_will_error(false)
        .http_status_as_error(false)
        .build()
        .into()
}

/// What came of a request.
type Outcome = Result<Response<ureq::Body>, ureq::Error>;

/// Why a request did not get the answer it was sent for.
#[derive(Debug)]
pub(crate) struct Failure {
    why: String,
    /// The vendor may have done what was asked all the same.
    may_be_done: bool,
}

impl From<Failure> for String {
    fn from(failure: Failure) -> String {
        failure.why
    }
}

/// The JSON of a 2xx answer to `request`, which was sent to `url`. Anything
/// else is a failure.
pub(crate) fn read_answer<T: DeserializeOwned>(request: &str, url: &str, outcome: Outcome) -> Result<T, Failure> {
    let failure = |why: String, may_be_done: bool| Failure { why: format!("{request} at {url} {why}"), may_be_done };
    let mut answer = outcome.map_err(|e| failure(format!("failed: {e}"), was_sent(&e)))?;
    let status = answer.status();
    if status.is_redirection() {
        let to = match answer.headers().get(LOCATION) {
            Some(location) => format!("a redirect to '{}'", String::from_utf8_lossy(location.as_bytes()).escape_debug()),
            None => "a redirect that names no location".to_string(),
        };
        // Some servers send whoever placed an order on to a page about it.
        return Err(failure(format!("was answered {status}, {to}, and redirects are not followed; the config must name the address that answers itself"), true));
    }
    if !status.is_success() {
        return Err(failure(format!("was answered {status}"), !status.is_client_error()));
    }
    answer.body_mut().read_json().map_err(|e| failure(format!("was answered {status}, but not with what it asks for: {e}"), true))
}

/// The id of the job that `order` started at `vendor`: a 2xx that holds one
/// is all that says there is a job.
pub(crate) fn started_job<T: DeserializeOwned>(order: &str, vendor: &str, url: &str, outcome: Outcome, id: impl Fn(T) -> String) -> Result<String, NotStarted> {
    let started = read_answer(order, url, outcome).and_then(|answer| {
        let id = id(answer);
        validate_job_id(&id, vendor).map_err(|why| Failure { why: format!("{order} at {url}: {why}"), may_be_done: true })?;
        Ok(id)
    });
    started.map_err(|failure| match failure.may_be_done {
        true => NotStarted::Unanswered(format!(
            "{}. {vendor} may have taken it all the same. Look for it in your account there, or ask them, before sending it again: it has no id here that `nucle hardware status` could ask for",
            failure.why
        )),
        false => NotStarted::Refused(failure.why),
    })
}

/// Whether the request had, or may have had, left when `error` came up.
fn was_sent(error: &ureq::Error) -> bool {
    use ureq::Error::*;
    match error {
        Http(_) | BadUri(_) | HostNotFound | InvalidProxyUrl | ConnectionFailed | ConnectProxyFailed(_) | Tls(_) | Rustls(_) | Pem(_) | TlsRequired => false,
        Io(e) => e.kind() != std::io::ErrorKind::ConnectionRefused,
        _ => true,
    }
}

pub(crate) fn validate_job_id(id: &str, provider: &str) -> Result<(), String> {
    if id.is_empty() || id.len() > 512 || id.chars().any(char::is_control) {
        return Err(format!("{provider} returned an invalid job identifier"));
    }
    Ok(())
}

pub(crate) fn encode_path_component(value: &str) -> String {
    value
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            _ => format!("%{byte:02X}"),
        })
        .collect()
}
