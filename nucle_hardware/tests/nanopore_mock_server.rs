#[path = "support/minknow.rs"]
mod minknow;

use minknow::{Answers, MinKnow};
use nucle_hardware::{JobStatus, NanoporeAuth, NanoporeConfig, NanoporeProvider, Provider};
use nucle_lang::hardware::{HardwareRequest, RequestType};
use nucle_lang::Effect;

fn provider(minknow: &MinKnow) -> NanoporeProvider {
    NanoporeProvider::new(NanoporeConfig {
        host: "127.0.0.1".to_string(),
        manager_port: minknow.manager_port,
        ca_certificate_pem: minknow.certificate.as_bytes().to_vec(),
        auth: NanoporeAuth::DeveloperApiToken("mock-token".to_string()),
        protocol_identifier: "sequencing/mock".to_string(),
    })
    .unwrap()
}

fn sequencing(name: &str) -> HardwareRequest {
    HardwareRequest {
        effect: Effect::Sequencing,
        target: name.to_string(),
        profile: Some("Nanopore".to_string()),
        confirmation: "hardware".to_string(),
        detail: RequestType::Sequencing { file_name: name.to_string(), profile: "Nanopore".to_string() },
    }
}

#[test]
fn submit_and_resume_status_against_a_local_minknow_grpc_server() {
    let minknow = MinKnow::start(Answers::default());
    let handle = provider(&minknow).submit(&[sequencing("reads"), sequencing("more_reads")]);
    let token = handle
        .resume_token()
        .expect("accepted run must be resumable");

    let started = minknow.started.lock().unwrap();
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].identifier, "sequencing/mock");
    // Names say what the sample is. An argument is an instruction to the
    // protocol's script.
    assert_eq!(started[0].args, Vec::<String>::new());
    assert_eq!(started[0].user_info.as_ref().and_then(|info| info.sample_id.as_deref()), Some("reads,more_reads"));

    let resumed = provider(&minknow).resume(&token).unwrap();
    assert!(matches!(resumed.status(), JobStatus::Complete(_)));
    assert_eq!(*minknow.polled.lock().unwrap(), ["run-123"]);
}

/// Only a run's id says that a run was started.
#[test]
fn an_answer_that_names_no_run_is_a_failure() {
    let failure = |answers: Answers| {
        let minknow = MinKnow::start(answers);
        let handle = provider(&minknow).submit(&[sequencing("reads")]);
        assert_eq!(handle.resume_token(), None);
        let started = minknow.started.lock().unwrap().len();
        // A run that was asked for may be there.
        match (handle.status(), started) {
            (JobStatus::Unknown(why), 1) | (JobStatus::Failed(why), 0) => (why, started),
            other => panic!("{other:?}"),
        }
    };
    for run_id in ["", "run\n1"] {
        let (why, started) = failure(Answers { run_id, ..Default::default() });
        assert!(started == 1 && why.contains("may be running"), "{why}");
    }

    // gRPC has no redirects, and none is followed.
    let elsewhere = MinKnow::start(Answers::default());
    let to = format!("https://127.0.0.1:{}/minknow_api.manager.ManagerService/flow_cell_positions", elsewhere.manager_port);
    let (why, started) = failure(Answers { redirect: Some(to), ..Default::default() });
    assert!(started == 0 && why.contains("307"), "{why}");
    assert!(elsewhere.started.lock().unwrap().is_empty());

    // Not the port it comes to when cut to 16 bits, where the protocol
    // service of this very test listens.
    let (why, started) = failure(Answers { port_offset: 65_536, ..Default::default() });
    assert!(started == 0 && why.contains("port"), "{why}");
}

/// A run goes on whether or not its state can be asked for.
#[test]
fn a_run_whose_state_cannot_be_asked_for_is_not_failed() {
    let minknow = MinKnow::start(Answers::default());
    let token = provider(&minknow).submit(&[sequencing("reads")]).resume_token().unwrap();
    // Another program's port, which speaks no gRPC and hangs up.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || listener.incoming().for_each(drop));
    let mut token: serde_json::Value = serde_json::from_str(&token).unwrap();
    token["position_port"] = port.into();
    match provider(&minknow).resume(&token.to_string()) {
        Ok(handle) => assert!(matches!(handle.status(), JobStatus::Unknown(why) if !why.is_empty())),
        Err(why) => assert!(!why.is_empty()),
    }
}
