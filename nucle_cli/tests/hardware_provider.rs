//! CLI-level vendor integration tests. Every network request targets a
//! loopback stand-in; no live vendor host or credential is used.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};

static NEXT_DIR: AtomicUsize = AtomicUsize::new(0);
const PURE_PROGRAM: &str = "../docs/examples/probabilistic_recovery.nsl";
const EFFECTFUL_PROGRAM: &str = "../docs/examples/effect_confirmations.nsl";

#[path = "../../nucle_hardware/tests/support/minknow.rs"]
mod minknow;

fn nucle_cli_bin() -> &'static str {
    env!("CARGO_BIN_EXE_nucle-cli")
}

fn scratch_dir(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "nucle_cli_hardware_provider_{name}_{}_{}",
        std::process::id(),
        NEXT_DIR.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn run_export(
    source: &Path,
    provider: &str,
    config: &Path,
    job_file: &Path,
    credentials: &[(&str, &str)],
    confirm: bool,
) -> Output {
    let mut command = Command::new(nucle_cli_bin());
    command
        .arg("hardware")
        .arg("export")
        .arg(source)
        .arg("--provider")
        .arg(provider)
        .arg("--config")
        .arg(config)
        .arg("--job-file")
        .arg(job_file);
    if confirm {
        command.arg("--confirm");
    }
    for (name, value) in credentials {
        command.env(name, value);
    }
    command.output().expect("failed to spawn nucle-cli export")
}

/// A program that stores one file into a pool for `profile` and asks for the
/// pool's synthesis.
fn write_synthesis_program(dir: &Path, profile: &str) -> PathBuf {
    let path = dir.join("synthesis.nsl");
    let error_rate = if profile == "IDT" { "0.05%" } else { "0.03%" };
    std::fs::write(dir.join("records.csv"), "id,value\n1,42\n2,43\n").unwrap();
    std::fs::write(
        &path,
        format!("pool archive: DnaPool {{ codec: Hedges, redundancy: 3x, profile: {profile} }}\nstore \"records.csv\" into archive\nlet strands: Pool<{profile}, {error_rate}> = synthesise archive via {profile} confirm hardware\n"),
    )
    .unwrap();
    path
}

/// The oligos `nucle hardware order` writes for `source`, as name and
/// sequence.
fn sheet(source: &Path, vendor: &str) -> Vec<(String, String)> {
    let out = source.with_file_name("sheet.csv");
    let ordered = Command::new(nucle_cli_bin()).args(["hardware", "order"]).arg(source).args(["--vendor", vendor, "--out"]).arg(&out).output().unwrap();
    assert!(ordered.status.success(), "{}", String::from_utf8_lossy(&ordered.stderr));
    let text = std::fs::read_to_string(out).unwrap();
    text.lines().skip(1).map(|l| l.split_once(',').map(|(n, s)| (n.to_string(), s.to_string())).unwrap()).collect()
}

/// The oligos in an order's request body, whose list is `list` and whose
/// entries hold their bases in `bases`; the header's come last in a batch and
/// first on a sheet.
fn ordered(body: &str, list: &str, bases: &str) -> Vec<(String, String)> {
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["product"], "oligo pool");
    let sequence = |item: &serde_json::Value| item[bases].as_str().or(item[bases][0].as_str()).unwrap().to_string();
    let mut oligos: Vec<_> = body[list].as_array().unwrap().iter().map(|item| (item["name"].as_str().unwrap().to_string(), sequence(item))).collect();
    oligos.sort_by_key(|(name, _)| !name.starts_with("header_"));
    oligos
}

fn write_sequencing_program(dir: &Path, profile: &str) -> PathBuf {
    let path = dir.join("sequencing.nsl");
    let error_rate = if profile == "Illumina" { "0.35%" } else { "5%" };
    std::fs::write(
        &path,
        format!(
            "pool strands: DnaPool {{ codec: Ternary, redundancy: 3x, profile: Twist }}\nlet reads: Pool<{profile}, {error_rate}> = sequence strands via {profile} confirm hardware\n"
        ),
    )
    .unwrap();
    path
}

fn run_status(config: &Path, job_file: &Path, credentials: &[(&str, &str)]) -> Output {
    let mut command = Command::new(nucle_cli_bin());
    command
        .arg("--json")
        .arg("hardware")
        .arg("status")
        .arg(job_file)
        .arg("--config")
        .arg(config);
    for (name, value) in credentials {
        command.env(name, value);
    }
    command.output().expect("failed to spawn nucle-cli status")
}

fn spawn_json_server(
    requests: usize,
    responder: impl Fn(&str, &str) -> String + Send + 'static,
) -> String {
    let server = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}", server.server_addr());
    std::thread::spawn(move || {
        for _ in 0..requests {
            let mut request = server.recv().unwrap();
            let url = request.url().to_string();
            let mut body = String::new();
            request.as_reader().read_to_string(&mut body).unwrap();
            let response = tiny_http::Response::from_string(responder(&url, &body)).with_header(
                "Content-Type: application/json"
                    .parse::<tiny_http::Header>()
                    .unwrap(),
            );
            request.respond(response).unwrap();
        }
    });
    base_url
}

#[test]
fn unknown_provider_is_rejected_before_any_output_is_created() {
    let dir = scratch_dir("unknown");
    let output = dir.join("batch.json");
    let result = Command::new(nucle_cli_bin())
        .arg("hardware")
        .arg("export")
        .arg(PURE_PROGRAM)
        .arg("--provider")
        .arg("typo-provider")
        .arg("--output")
        .arg(&output)
        .output()
        .unwrap();

    assert!(!result.status.success());
    assert!(!output.exists());
    assert!(String::from_utf8_lossy(&result.stderr)
        .contains("provider 'typo-provider' is not available"));
}

#[test]
fn hardware_capabilities_are_available_without_credentials() {
    let output = Command::new(nucle_cli_bin())
        .arg("--json")
        .arg("hardware")
        .arg("capabilities")
        .arg("idt")
        .output()
        .unwrap();

    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(value["provider"], "idt");
    assert_eq!(value["request_types"], serde_json::json!(["synthesis"]));
    assert_eq!(value["profiles"], serde_json::json!(["IDT"]));
    assert_eq!(value["resumable"], true);
    assert_eq!(value["live_discovery"], false);
}

#[test]
fn idt_rejects_a_twist_profile_before_job_creation_or_network_access() {
    let dir = scratch_dir("idt_profile_mismatch");
    let source = write_synthesis_program(&dir, "Twist");
    let config = dir.join("idt.json");
    let job = dir.join("job.jsonl");
    std::fs::write(
        &config,
        r#"{"provider":"idt","client_id_env":"TEST_IDT_CLIENT_ID","client_secret_env":"TEST_IDT_CLIENT_SECRET","username_env":"TEST_IDT_USERNAME","password_env":"TEST_IDT_PASSWORD","token_url":"https://example.invalid/token","api_base_url":"https://example.invalid","order_path":"/orders","status_path_template":"/orders/{id}"}"#,
    )
    .unwrap();

    let output = run_export(
        &source,
        "idt",
        &config,
        &job,
        &[
            ("TEST_IDT_CLIENT_ID", "dummy-client"),
            ("TEST_IDT_CLIENT_SECRET", "dummy-secret"),
            ("TEST_IDT_USERNAME", "user@example.com"),
            ("TEST_IDT_PASSWORD", "dummy-password"),
        ],
        true,
    );

    assert!(!output.status.success());
    assert!(!job.exists());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("does not accept profile 'Twist'"), "{stderr}");
    assert!(stderr.contains("supported profiles: IDT"), "{stderr}");
}

#[test]
fn vendor_submission_preserves_the_operator_confirmation_gate() {
    let dir = scratch_dir("confirm");
    let config = dir.join("twist.json");
    let job = dir.join("job.jsonl");
    std::fs::write(
        &config,
        r#"{"provider":"twist","base_url":"https://example.invalid","order_path":"/orders","status_path_template":"/orders/{id}","email_env":"TEST_TWIST_EMAIL","api_token_env":"TEST_TWIST_TOKEN"}"#,
    )
    .unwrap();

    let output = run_export(
        Path::new(EFFECTFUL_PROGRAM),
        "twist",
        &config,
        &job,
        &[
            ("TEST_TWIST_EMAIL", "lab@example.com"),
            ("TEST_TWIST_TOKEN", "dummy"),
        ],
        false,
    );
    assert!(!output.status.success());
    assert!(
        !job.exists(),
        "confirmation refusal must happen before job-file creation"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("without --confirm"));
}

#[test]
fn vendor_config_with_unknown_fields_fails_closed() {
    let dir = scratch_dir("unknown_field");
    let config = dir.join("twist.json");
    let job = dir.join("job.jsonl");
    std::fs::write(
        &config,
        r#"{"provider":"twist","base_url":"https://example.invalid","order_path":"/orders","status_path_template":"/orders/{id}","email_env":"TEST_TWIST_EMAIL","api_token_env":"TEST_TWIST_TOKEN","allow_insecure":true}"#,
    )
    .unwrap();

    let output = run_export(
        Path::new(EFFECTFUL_PROGRAM),
        "twist",
        &config,
        &job,
        &[
            ("TEST_TWIST_EMAIL", "lab@example.com"),
            ("TEST_TWIST_TOKEN", "dummy"),
        ],
        true,
    );
    assert!(!output.status.success());
    assert!(!job.exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("unknown field"));
}

#[test]
fn mixed_vendor_batch_is_rejected_before_job_creation_or_network_access() {
    let dir = scratch_dir("mixed_batch");
    let config = dir.join("twist.json");
    let job = dir.join("job.jsonl");
    std::fs::write(
        &config,
        r#"{"provider":"twist","base_url":"https://example.invalid","order_path":"/orders","status_path_template":"/orders/{id}","email_env":"TEST_TWIST_EMAIL","api_token_env":"TEST_TWIST_TOKEN"}"#,
    )
    .unwrap();

    let output = run_export(
        Path::new(EFFECTFUL_PROGRAM),
        "twist",
        &config,
        &job,
        &[
            ("TEST_TWIST_EMAIL", "lab@example.com"),
            ("TEST_TWIST_TOKEN", "dummy"),
        ],
        true,
    );
    assert!(!output.status.success());
    assert!(!job.exists());
    assert!(String::from_utf8_lossy(&output.stderr).contains("supported request types"));
}

#[test]
fn twist_export_and_status_resume_against_a_loopback_server() {
    let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = bodies.clone();
    let base_url = spawn_json_server(2, move |url, body| {
        if url == "/orders" {
            seen.lock().unwrap().push(body.to_string());
            r#"{"id":"twist-123"}"#.to_string()
        } else {
            r#"{"status":"complete"}"#.to_string()
        }
    });
    let dir = scratch_dir("twist");
    let source = write_synthesis_program(&dir, "Twist");
    let config = dir.join("config.json");
    let job = dir.join("job.jsonl");
    std::fs::write(
        &config,
        serde_json::json!({
            "provider": "twist",
            "base_url": base_url,
            "order_path": "/orders",
            "status_path_template": "/orders/{id}",
            "email_env": "TEST_TWIST_EMAIL",
            "api_token_env": "TEST_TWIST_TOKEN"
        })
        .to_string(),
    )
    .unwrap();
    let credentials = [
        ("TEST_TWIST_EMAIL", "lab@example.com"),
        ("TEST_TWIST_TOKEN", "dummy-token"),
    ];

    let submitted = run_export(&source, "twist", &config, &job, &credentials, true);
    assert!(
        submitted.status.success(),
        "{}",
        String::from_utf8_lossy(&submitted.stderr)
    );
    assert!(job.exists());
    let record = std::fs::read_to_string(&job).unwrap();
    assert!(!record.contains("dummy-token"));

    // What was sent is what a sheet for the same program holds.
    let sheet = sheet(&source, "twist");
    assert_eq!(ordered(&bodies.lock().unwrap()[0], "constructs", "sequences"), sheet);
    // And the job file says what that was.
    let entry: serde_json::Value = serde_json::from_str(record.lines().nth(1).unwrap()).unwrap();
    assert_eq!(entry["oligos"], sheet.len());
    assert_eq!(entry["strands_sha256"].as_str().unwrap().len(), 64);

    let status = run_status(&config, &job, &credentials);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(String::from_utf8_lossy(&status.stdout).contains(r#""status": "Complete""#));
}

#[test]
fn idt_export_and_status_resume_against_a_loopback_server() {
    let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = bodies.clone();
    let base_url = spawn_json_server(4, move |url, body| {
        if url == "/token" {
            r#"{"access_token":"fake-bearer"}"#.to_string()
        } else if body.contains("items") {
            seen.lock().unwrap().push(body.to_string());
            r#"{"id":"idt-456"}"#.to_string()
        } else {
            r#"{"status":"shipped"}"#.to_string()
        }
    });
    let dir = scratch_dir("idt");
    let source = write_synthesis_program(&dir, "IDT");
    let config = dir.join("config.json");
    let job = dir.join("job.jsonl");
    std::fs::write(
        &config,
        serde_json::json!({
            "provider": "idt",
            "client_id_env": "TEST_IDT_CLIENT_ID",
            "client_secret_env": "TEST_IDT_CLIENT_SECRET",
            "username_env": "TEST_IDT_USERNAME",
            "password_env": "TEST_IDT_PASSWORD",
            "token_url": format!("{base_url}/token"),
            "api_base_url": base_url,
            "order_path": "/orders",
            "status_path_template": "/orders/{id}"
        })
        .to_string(),
    )
    .unwrap();
    let credentials = [
        ("TEST_IDT_CLIENT_ID", "dummy-client"),
        ("TEST_IDT_CLIENT_SECRET", "dummy-secret"),
        ("TEST_IDT_USERNAME", "user@example.com"),
        ("TEST_IDT_PASSWORD", "dummy-password"),
    ];

    let submitted = run_export(&source, "idt", &config, &job, &credentials, true);
    assert!(
        submitted.status.success(),
        "{}",
        String::from_utf8_lossy(&submitted.stderr)
    );
    assert_eq!(ordered(&bodies.lock().unwrap()[0], "items", "sequence"), sheet(&source, "idt"));
    let status = run_status(&config, &job, &credentials);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(String::from_utf8_lossy(&status.stdout).contains(r#""status": "Complete""#));
}

#[test]
fn illumina_export_and_status_resume_against_a_loopback_server() {
    let bodies = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = bodies.clone();
    let base_url = spawn_json_server(2, move |url, body| {
        seen.lock().unwrap().push((url.to_string(), body.to_string()));
        if url.contains("launch") {
            r#"{"Id":"session-789"}"#.to_string()
        } else {
            r#"{"ExecutionStatus":"Running"}"#.to_string()
        }
    });
    let dir = scratch_dir("illumina");
    let source = write_sequencing_program(&dir, "Illumina");
    let config = dir.join("config.json");
    let job = dir.join("job.jsonl");
    std::fs::write(
        &config,
        serde_json::json!({
            "provider": "illumina",
            "base_url": base_url,
            "access_token_env": "TEST_ILLUMINA_TOKEN",
            "launch_path": "/applications/app-1/launch"
        })
        .to_string(),
    )
    .unwrap();
    let credentials = [("TEST_ILLUMINA_TOKEN", "dummy-token")];

    let submitted = run_export(&source, "illumina", &config, &job, &credentials, true);
    assert!(
        submitted.status.success(),
        "{}",
        String::from_utf8_lossy(&submitted.stderr)
    );
    let status = run_status(&config, &job, &credentials);
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    assert!(String::from_utf8_lossy(&status.stdout).contains(r#""status": "Running""#));
    let sent = bodies.lock().unwrap();
    assert_eq!(sent[0].0, "/applications/app-1/launch");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&sent[0].1).unwrap(), serde_json::json!({ "inputs": [{ "name": "reads" }] }));
    assert_eq!(sent[1].0, "/appsessions/session-789");
}

#[test]
fn nanopore_missing_credential_fails_closed_before_connecting() {
    let dir = scratch_dir("nanopore");
    let config = dir.join("config.json");
    let ca = dir.join("ca.pem");
    let job = dir.join("job.jsonl");
    std::fs::write(
        &ca,
        "-----BEGIN CERTIFICATE-----\nTEST\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    std::fs::write(
        &config,
        serde_json::json!({
            "provider": "nanopore",
            "host": "127.0.0.1",
            "manager_port": 9502,
            "ca_certificate_path": "ca.pem",
            "protocol_identifier": "sequencing/test",
            "auth": { "type": "developer-api-token", "token_env": "TEST_NANOPORE_MISSING_TOKEN" }
        })
        .to_string(),
    )
    .unwrap();

    let output = run_export(
        Path::new(EFFECTFUL_PROGRAM),
        "nanopore",
        &config,
        &job,
        &[],
        true,
    );
    assert!(!output.status.success());
    assert!(
        !job.exists(),
        "credential validation must finish before job-file creation"
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("is not set"));
}

#[test]
fn nanopore_export_and_status_resume_against_a_loopback_minknow() {
    use minknow::{Answers, MinKnow};
    let dir = scratch_dir("nanopore_run");
    let source = write_sequencing_program(&dir, "Nanopore");
    let (config, job) = (dir.join("config.json"), dir.join("job.jsonl"));
    let credentials = [("TEST_NANOPORE_TOKEN", "dummy-token")];
    let configure = |minknow: &MinKnow| {
        std::fs::write(dir.join("ca.pem"), &minknow.certificate).unwrap();
        std::fs::write(
            &config,
            serde_json::json!({
                "provider": "nanopore",
                "host": "127.0.0.1",
                "manager_port": minknow.manager_port,
                "ca_certificate_path": "ca.pem",
                "protocol_identifier": "sequencing/mock",
                "auth": { "type": "developer-api-token", "token_env": "TEST_NANOPORE_TOKEN" }
            })
            .to_string(),
        )
        .unwrap();
    };

    // MinKNOW that names no run has not said that there is one.
    let mute = MinKnow::start(Answers { run_id: "", ..Default::default() });
    configure(&mute);
    let failed = run_export(&source, "nanopore", &config, &job, &credentials, true);
    let why = String::from_utf8_lossy(&failed.stderr).into_owned();
    assert!(!failed.status.success() && why.contains("may be running"), "{why}");
    assert!(!job.exists() && mute.started.lock().unwrap().len() == 1);

    let minknow = MinKnow::start(Answers::default());
    configure(&minknow);
    let submitted = run_export(&source, "nanopore", &config, &job, &credentials, true);
    assert!(submitted.status.success(), "{}", String::from_utf8_lossy(&submitted.stderr));
    let started = minknow.started.lock().unwrap().clone();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].identifier, "sequencing/mock");
    assert_eq!(started[0].user_info.as_ref().unwrap().sample_id.as_deref(), Some("reads"));
    let record = std::fs::read_to_string(&job).unwrap();
    assert!(record.contains("run-123") && !record.contains("dummy-token"), "{record}");

    // As this release wrote it, and as one before version 2 of the file did.
    for record in [record.clone(), record.replacen(r#""version":2"#, r#""version":1"#, 1)] {
        std::fs::write(&job, record).unwrap();
        let status = run_status(&config, &job, &credentials);
        assert!(status.status.success(), "{}", String::from_utf8_lossy(&status.stderr));
        assert!(String::from_utf8_lossy(&status.stdout).contains(r#""status": "Complete""#));
    }
    assert_eq!(*minknow.polled.lock().unwrap(), ["run-123", "run-123"]);
}

/// Orders that would make nothing, or not what the program stores, stop
/// before anything is sent: the server counts what reaches it.
#[test]
fn an_order_with_nothing_to_make_is_not_sent() {
    let dir = scratch_dir("nothing");
    let reached = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = reached.clone();
    let base_url = spawn_json_server(8, move |_, _| {
        count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        r#"{"id":"never"}"#.to_string()
    });
    let config = dir.join("config.json");
    let template = serde_json::json!({
        "provider": "twist", "base_url": base_url, "order_path": "/orders", "status_path_template": "/orders/{id}",
        "email_env": "TEST_TWIST_EMAIL", "api_token_env": "TEST_TWIST_TOKEN"
    });
    std::fs::write(&config, template.to_string()).unwrap();
    // A strand of its Fountain parity has 66% G and C.
    std::fs::write(dir.join("hard.txt"), "count 34305\n").unwrap();
    let pool = |codec: &str| format!("pool archive: DnaPool {{ codec: {codec}, redundancy: 3x, profile: Twist }}\n");
    let cases = [
        // The pool is empty: this used to order the word "strands".
        ("empty.nsl", pool("Hedges") + "let strands: Pool<Twist, 0.03%> = synthesise archive via Twist confirm hardware\n", "stores nothing to synthesize"),
        ("missing.nsl", pool("Hedges") + "store \"missing.csv\" into archive\n", "missing.csv"),
        ("hard.nsl", pool("Fountain") + "store \"hard.txt\" into archive\n", "past Twist's limits"),
    ];
    for (name, program, why) in cases {
        let source = dir.join(name);
        std::fs::write(&source, program).unwrap();
        let job = dir.join(format!("{name}.jsonl"));
        let out = run_export(&source, "twist", &config, &job, &[("TEST_TWIST_EMAIL", "lab@example.com"), ("TEST_TWIST_TOKEN", "dummy")], true);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success(), "{name} was sent");
        assert!(stderr.contains(why), "{name}: {stderr}");
        assert!(!job.exists(), "{name}");
    }
    assert_eq!(reached.load(std::sync::atomic::Ordering::SeqCst), 0);
}
