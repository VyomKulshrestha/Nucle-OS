//! Whom `nucle hardware export` sends to and what it takes for an answer, run
//! whole and without any way to reach a vendor.
//!
//! Every command here gets a proxy: a listener on this machine that notes who
//! it was asked to connect to, hangs up, and passes nothing on. The HTTP
//! client has the proxy look the host up and does not go round it, so what
//! would leave for a vendor arrives here and stops. Each test first sees that
//! this holds, with a host name that cannot exist (`.invalid`, RFC 2606),
//! before it uses a real one.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

/// Hosts asked for, as `host:port`, or requests seen, by path.
type Seen = Arc<Mutex<Vec<String>>>;

fn taken(seen: &Seen) -> Vec<String> {
    std::mem::take(&mut *seen.lock().unwrap())
}

/// The proxy's address, and who it was asked for.
fn proxy() -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let asked = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            // Counted whatever it says, and only then dropped, without an
            // answer.
            let mut reader = BufReader::new(stream.unwrap());
            let mut line = String::new();
            let _ = reader.read_line(&mut line);
            asked.lock().unwrap().push(line.split_whitespace().nth(1).unwrap_or("nothing readable").to_ascii_lowercase());
        }
    });
    (address, seen)
}

/// A server that answers every request with `status` and `headers`.
fn server(status: &str, headers: &str, body: &str) -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let seen = Seen::default();
    let requests = seen.clone();
    let answer = format!("HTTP/1.1 {status}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            requests.lock().unwrap().push(read_request(&mut reader));
            reader.into_inner().write_all(answer.as_bytes()).unwrap();
        }
    });
    (address, seen)
}

/// Reads a request to its end and returns its method and path.
fn read_request(reader: &mut impl BufRead) -> String {
    let (mut first, mut length) = (String::new(), 0);
    reader.read_line(&mut first).unwrap();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            length = n.trim().parse().unwrap();
        }
        if line.trim().is_empty() {
            break;
        }
    }
    reader.read_exact(&mut vec![0; length]).unwrap();
    first.split_whitespace().take(2).collect::<Vec<_>>().join(" ")
}

struct Lab {
    dir: PathBuf,
    proxy: String,
    /// Who the proxy was asked for.
    asked: Seen,
    /// Gives out IDT's bearer tokens.
    token_url: String,
    tokens: Seen,
}

impl Lab {
    fn new(name: &str) -> Lab {
        let dir = std::env::temp_dir().join(format!("nucle_cli_vendor_hosts_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("records.csv"), "id,value\n1,42\n").unwrap();
        for profile in ["Twist", "IDT"] {
            std::fs::write(dir.join(format!("{profile}.nsl")), format!("pool archive: DnaPool {{ codec: Hedges, redundancy: 3x, profile: {profile} }}\nstore \"records.csv\" into archive\n")).unwrap();
        }
        std::fs::write(
            dir.join("Illumina.nsl"),
            "pool archive: DnaPool { codec: Hedges, redundancy: 3x, profile: Illumina }\nlet reads: Pool<Illumina, 0.35%> = sequence archive via Illumina confirm hardware\n",
        )
        .unwrap();
        let (proxy, asked) = proxy();
        let (token_server, tokens) = server("200 OK", "", r#"{"access_token":"test-bearer"}"#);
        let lab = Lab { dir, proxy, asked, token_url: format!("{token_server}/token"), tokens };

        // Nothing below may run unless this holds.
        for provider in ["twist", "idt", "illumina"] {
            let out = lab.export(provider, "https://no-such-host.invalid", false);
            assert!(!out.status.success());
            assert_eq!(taken(&lab.asked), ["no-such-host.invalid:443"], "the {provider} client went round the proxy: {}", stderr(&out));
        }
        taken(&lab.tokens);
        lab
    }

    fn nucle(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_nucle-cli"));
        command.current_dir(&self.dir);
        for name in ["ALL_PROXY", "HTTPS_PROXY", "HTTP_PROXY", "all_proxy", "https_proxy", "http_proxy"] {
            command.env(name, &self.proxy);
        }
        // The servers of the test itself are reached directly, and no other.
        command.env("NO_PROXY", "127.0.0.1").env("no_proxy", "127.0.0.1");
        for name in ["TEST_VENDOR_A", "TEST_VENDOR_B", "TEST_VENDOR_C", "TEST_VENDOR_D"] {
            command.env(name, "not-a-credential");
        }
        command
    }

    /// Without a `token_url` IDT's own is used.
    fn write_config(&self, provider: &str, base: &str, token_url: Option<&str>, confirmed: bool) {
        let mut config = match provider {
            "twist" => serde_json::json!({ "base_url": base, "order_path": "/orders", "status_path_template": "/orders/{id}", "email_env": "TEST_VENDOR_A", "api_token_env": "TEST_VENDOR_B" }),
            "idt" => serde_json::json!({ "api_base_url": base, "order_path": "/orders", "status_path_template": "/orders/{id}", "client_id_env": "TEST_VENDOR_A", "client_secret_env": "TEST_VENDOR_B", "username_env": "TEST_VENDOR_C", "password_env": "TEST_VENDOR_D" }),
            "illumina" => serde_json::json!({ "base_url": base, "access_token_env": "TEST_VENDOR_A", "launch_path": "/launch" }),
            other => panic!("{other}"),
        };
        config["provider"] = provider.into();
        if let Some(url) = token_url.filter(|_| provider == "idt") {
            config["token_url"] = url.into();
        }
        if confirmed {
            config["order_format_confirmed"] = true.into();
        }
        std::fs::write(self.dir.join("config.json"), config.to_string()).unwrap();
        let _ = std::fs::remove_file(self.job());
    }

    fn job(&self) -> PathBuf {
        self.dir.join("job.jsonl")
    }

    fn status(&self) -> Output {
        self.nucle().args(["--json", "hardware", "status", "job.jsonl", "--config", "config.json"]).output().unwrap()
    }

    fn submit(&self, provider: &str) -> Output {
        let source = match provider {
            "twist" => "Twist.nsl",
            "idt" => "IDT.nsl",
            _ => "Illumina.nsl",
        };
        self.nucle().args(["hardware", "export", source, "--provider", provider, "--config", "config.json", "--job-file", "job.jsonl", "--confirm"]).output().unwrap()
    }

    fn export(&self, provider: &str, base: &str, confirmed: bool) -> Output {
        self.write_config(provider, base, Some(&self.token_url), confirmed);
        self.submit(provider)
    }
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Every host the rule names, in each spelling of it, with the provider whose
/// config would name it and what the proxy is asked for.
fn vendor_urls() -> Vec<(&'static str, String, String)> {
    let hosts = [
        ("twist", "twistdna.com"),
        ("twist", "twistbioscience.com"),
        ("twist", "twistbioscience-staging.com"),
        ("idt", "idtdna.com"),
        ("illumina", "illumina.com"),
        // BaseSpace for China is on this one.
        ("illumina", "illumina.com.cn"),
        // Not known to be in use; the rule goes by name.
        ("twist", "twistbioscience.cn"),
        ("idt", "idtdna.co.jp"),
    ];
    let spell = |provider: &'static str, host: &str| {
        let api = format!("api.v1.{host}");
        [
            (provider, format!("https://{host}"), format!("{host}:443")),
            (provider, format!("https://{api}"), format!("{api}:443")),
            (provider, format!("https://{}", api.to_ascii_uppercase()), format!("{api}:443")),
            (provider, format!("https://{api}:8443/v2"), format!("{api}:8443")),
        ]
    };
    hosts.into_iter().flat_map(|(provider, host)| spell(provider, host)).collect()
}

#[test]
fn nothing_goes_to_a_vendors_own_host() {
    let lab = Lab::new("refused");
    for (provider, url, _) in vendor_urls() {
        let out = lab.export(provider, &url, false);
        assert!(!out.status.success() && stderr(&out).contains("order_format_confirmed"), "{url}: {}", stderr(&out));
        assert_eq!(taken(&lab.asked), Vec::<String>::new(), "{url} was refused and contacted");
        assert_eq!(taken(&lab.tokens), Vec::<String>::new(), "{url}: a token was fetched for an order that is refused");
        assert!(!lab.job().exists(), "{url}");
    }
    // Nor are the account's name and password, to get a token for it.
    lab.write_config("idt", "https://www.idtdna.com", None, false);
    assert!(stderr(&lab.submit("idt")).contains("order_format_confirmed"));
    assert_eq!(taken(&lab.asked), Vec::<String>::new());
}

/// The same runs with the refusal lifted do set out for the vendor, so the
/// silence above is the refusal's doing.
#[test]
fn a_confirmed_config_does_set_out_for_the_host() {
    let lab = Lab::new("confirmed");
    for (provider, url, host) in vendor_urls() {
        let out = lab.export(provider, &url, true);
        assert!(!out.status.success(), "the proxy answers nothing");
        assert_eq!(taken(&lab.asked), [host], "{url}: {}", stderr(&out));
        assert!(!lab.job().exists(), "{url}: nothing was ordered");
    }
}

/// The rule is about orders. A token for a service of one's own comes from
/// IDT unless the config names another place, as IDT documents, and without
/// it nothing is ordered.
#[test]
fn a_token_comes_from_where_the_config_says() {
    let lab = Lab::new("token");
    let (own, seen) = server("200 OK", "", r#"{"id":"order-1"}"#);
    lab.write_config("idt", &own, None, false);
    let out = lab.submit("idt");
    assert!(!out.status.success(), "the proxy answers nothing");
    assert_eq!(taken(&lab.asked), ["www.idtdna.com:443"]);
    assert_eq!(taken(&seen), Vec::<String>::new());

    let out = lab.export("idt", &own, false);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!((taken(&lab.asked), taken(&lab.tokens).len(), taken(&seen).len()), (Vec::new(), 1, 1));
}

/// A server the rule allows can point to one it does not, and the credentials
/// go with the request. So a redirect is followed nowhere: not for an order,
/// not for IDT's token, not for a job's status.
#[test]
fn a_redirect_does_not_lead_to_a_vendors_host() {
    let lab = Lab::new("redirect");
    for status in ["300 Multiple Choices", "301 Moved Permanently", "302 Found", "303 See Other", "307 Temporary Redirect", "308 Permanent Redirect"] {
        for (provider, vendor) in [("twist", "https://twist-api.twistdna.com/orders"), ("idt", "https://www.idtdna.com/orders"), ("illumina", "https://api.basespace.illumina.com/v2/launch")] {
            let (allowed, seen) = server(status, &format!("Location: {vendor}\r\n"), "");
            let refused = |out: Output, what: &str| {
                assert_eq!(taken(&lab.asked), Vec::<String>::new(), "{provider}, {status}: {what} was led to the vendor");
                assert_eq!(taken(&seen).len(), 1, "{provider}, {status}: {what}");
                let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
                assert!(!out.status.success() && said.contains("redirect") && said.contains(vendor), "{provider}, {status}, {what}: {said}");
            };
            refused(lab.export(provider, &allowed, false), "the order");
            assert!(!lab.job().exists(), "{provider}, {status}");
            if provider == "idt" {
                lab.write_config("idt", &allowed, Some(&format!("{allowed}/token")), false);
                refused(lab.submit("idt"), "the token");
                assert!(!lab.job().exists(), "{status}");
            }

            lab.write_config(provider, &allowed, Some(&lab.token_url), false);
            std::fs::write(lab.job(), job_file(1, provider, "job-1")).unwrap();
            refused(lab.status(), "the status");
        }
    }
}

/// Another server that a redirect points to would have said yes to whatever
/// reached it.
#[test]
fn a_redirect_does_not_pass_for_an_order_taken() {
    let lab = Lab::new("elsewhere");
    let (elsewhere, reached) = server("200 OK", "", r#"{"id":"order-1","Id":"order-1"}"#);
    for provider in ["twist", "idt", "illumina"] {
        let (allowed, _) = server("302 Found", &format!("Location: {elsewhere}/orders\r\n"), "");
        let out = lab.export(provider, &allowed, false);
        assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        assert_eq!(taken(&reached), Vec::<String>::new(), "{provider}");
        assert!(!lab.job().exists());
    }
}

/// Only a 2xx that holds the vendor's id for the order says that there is
/// one. Whatever else comes back is a failure, and leaves no job file.
#[test]
fn an_answer_without_an_order_id_is_a_failure() {
    let lab = Lab::new("answers");
    let id = r#"{"id":"order-1","Id":"order-1"}"#;
    // With what the command says of an order that may exist all the same.
    let answers = [
        ("200 OK", "", true),
        ("200 OK", "{}", true),
        ("200 OK", "[]", true),
        ("200 OK", r#"{"id":"","Id":""}"#, true),
        ("200 OK", r#"{"id":null,"Id":null}"#, true),
        ("200 OK", r#"{"id":"a\nb","Id":"a\nb"}"#, true),
        ("200 OK", "<html>Please sign in</html>", true),
        ("202 Accepted", r#"{"status":"queued"}"#, true),
        ("304 Not Modified", "", true),
        ("401 Unauthorized", id, false),
        ("422 Unprocessable Content", id, false),
        ("500 Internal Server Error", id, true),
        ("503 Service Unavailable", "", true),
    ];
    for provider in ["twist", "idt", "illumina"] {
        for (status, body, maybe) in answers {
            let (service, seen) = server(status, "", body);
            let out = lab.export(provider, &service, false);
            let case = format!("{provider}, {status}, {body}: {}", stderr(&out));
            assert!(!out.status.success(), "{case}");
            assert!(out.stdout.is_empty(), "{case}");
            assert_eq!(taken(&seen).len(), 1, "{case}");
            assert!(!lab.job().exists(), "{case}");
            assert_eq!(stderr(&out).contains("before sending it again"), maybe, "{case}");
        }
        for status in ["200 OK", "201 Created", "202 Accepted"] {
            let (service, _) = server(status, "", id);
            let out = lab.export(provider, &service, false);
            assert!(out.status.success(), "{provider}, {status}: {}", stderr(&out));
            assert!(std::fs::read_to_string(lab.job()).unwrap().contains(r#""resume_token":"order-1""#));
        }
    }
    // Without a token nothing is ordered.
    let (service, seen) = server("200 OK", "", id);
    for (status, body) in [("200 OK", "{}"), ("200 OK", r#"{"access_token":""}"#), ("200 OK", "<html></html>"), ("400 Bad Request", r#"{"access_token":"t"}"#), ("500 Internal Server Error", "")] {
        let (tokens, _) = server(status, "", body);
        lab.write_config("idt", &service, Some(&format!("{tokens}/token")), false);
        let out = lab.submit("idt");
        assert!(!out.status.success() && stderr(&out).contains("token"), "{status}, {body}: {}", stderr(&out));
        assert!(!lab.job().exists() && taken(&seen).is_empty(), "{status}, {body}");
    }
}

/// The jobs taken before a failure can only be found again by their tokens.
#[test]
fn a_later_failure_keeps_the_jobs_taken_before_it() {
    let lab = Lab::new("later");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for answer in ["HTTP/1.1 200 OK\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"id\":\"o1\"}", "HTTP/1.1 422 No\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"] {
            let (mut stream, _) = listener.accept().unwrap();
            read_request(&mut BufReader::new(&stream));
            stream.write_all(answer.as_bytes()).unwrap();
        }
    });
    lab.write_config("twist", &address, None, false);
    std::fs::copy(lab.dir.join("Twist.nsl"), lab.dir.join("Second.nsl")).unwrap();
    let out = lab.nucle().args(["hardware", "export", "Twist.nsl", "Second.nsl", "--provider", "twist", "--config", "config.json", "--job-file", "job.jsonl", "--confirm"]).output().unwrap();
    assert!(!out.status.success());
    assert!(stderr(&out).contains("Second.nsl") && stderr(&out).contains("job.jsonl"), "{}", stderr(&out));
    let kept = std::fs::read_to_string(lab.job()).unwrap();
    assert!(kept.lines().count() == 2 && kept.contains(r#""resume_token":"o1""#), "{kept}");
}

/// A job file as 0.1.98 wrote it, and as this release does.
fn job_file(version: u8, provider: &str, token: &str) -> String {
    let ordered = if version == 1 { String::new() } else { format!(r#","oligos":23,"strands_sha256":"{}""#, "0".repeat(64)) };
    format!(
        "{{\"format\":\"nucle-hardware-job\",\"version\":{version},\"provider\":\"{provider}\"}}\n{{\"source\":\"a.nsl\",\"resume_token\":\"{token}\",\"requests_count\":1,\"effectful_requests_confirmed\":true{ordered}}}\n"
    )
}

/// An order placed with an earlier release is still found.
#[test]
fn a_job_file_of_an_earlier_release_is_resumed() {
    let lab = Lab::new("resumed");
    for (provider, path) in [("twist", "/orders/job-1"), ("idt", "/orders/job-1"), ("illumina", "/appsessions/job-1")] {
        let (service, seen) = server("200 OK", "", r#"{"status":"shipped","ExecutionStatus":"Complete"}"#);
        lab.write_config(provider, &service, Some(&lab.token_url), false);
        for version in [1, 2] {
            std::fs::write(lab.job(), job_file(version, provider, "job-1")).unwrap();
            let out = lab.status();
            let said = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && said.contains("Complete"), "{provider}, version {version}: {said}{}", stderr(&out));
            assert_eq!(taken(&seen), [format!("GET {path}")]);
        }
    }
}

/// A server that takes a request and never answers it.
fn silent() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for stream in listener.incoming() {
            held.push(stream);
        }
    });
    address
}

/// An address that nobody listens at. A port that was free a moment ago can be
/// another test's by now.
fn nobody() -> String {
    "http://127.0.0.1:1".to_string()
}

/// A job was called Failed when its vendor could not be asked, by a network that
/// was down for one. Whoever believes that orders again what is on its way.
#[test]
fn a_vendor_that_cannot_be_asked_says_nothing_of_a_job() {
    let lab = Lab::new("unknown");
    for provider in ["twist", "idt", "illumina"] {
        let mut bases = vec![("nobody there", nobody()), ("no answer", silent())];
        for (status, body) in [
            ("401 Unauthorized", ""), ("403 Forbidden", r#"{"status":"complete"}"#), ("404 Not Found", ""), ("429 Too Many Requests", ""), ("500 Internal Server Error", r#"{"status":"failed","ExecutionStatus":"Aborted"}"#),
            ("503 Service Unavailable", ""), ("200 OK", "<html>complete</html>"), ("200 OK", "{}"), ("200 OK", ""), ("200 OK", r#"{"status":7,"ExecutionStatus":7}"#), ("302 Found", ""),
        ] {
            bases.push((status, server(status, "", body).0));
        }
        let mut tokens = vec![None; bases.len()];
        if provider == "idt" {
            // Without a token IDT is not even asked.
            for (status, body) in [("401 Unauthorized", ""), ("200 OK", "{}")] {
                bases.push((status, server("200 OK", "", r#"{"status":"shipped"}"#).0));
                tokens.push(Some(server(status, "", body).0));
            }
        }
        for ((case, base), token_url) in bases.iter().zip(&tokens) {
            lab.write_config(provider, base, Some(token_url.as_deref().unwrap_or(&lab.token_url)), false);
            let jobs = job_file(2, provider, "job-1");
            std::fs::write(lab.job(), &jobs).unwrap();
            let out = lab.status();
            let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{provider}, {case}: {e}: {}", stderr(&out)));
            assert_eq!((out.status.code(), &answer["status"], &answer["ok"]), (Some(1), &"Unknown".into(), &false.into()), "{provider}, {case}: {answer}");
            assert!(!answer["message"].as_str().unwrap().is_empty() && answer["error"]["message"].as_str().unwrap().contains("not known"), "{provider}, {case}: {answer}");
            assert_eq!(std::fs::read_to_string(lab.job()).unwrap(), jobs, "{provider}, {case}");
            if *case != "no answer" {
                let out = lab.nucle().args(["hardware", "status", "job.jsonl", "--config", "config.json"]).output().unwrap();
                let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), stderr(&out));
                assert!(!out.status.success() && said.contains("not known") && !said.contains("Failed") && !said.contains('✗'), "{provider}, {case}: {said}");
            }
        }
        // What the vendor says is what it is, for each of several jobs.
        let base = server("200 OK", "", r#"{"status":"cancelled","ExecutionStatus":"Aborted"}"#).0;
        lab.write_config(provider, &base, Some(&lab.token_url), false);
        let one = job_file(2, provider, "job-1");
        std::fs::write(lab.job(), format!("{one}{}\n", one.lines().nth(1).unwrap())).unwrap();
        let out = lab.status();
        let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        let states: Vec<&serde_json::Value> = answer["results"].as_array().unwrap().iter().map(|job| &job["status"]).collect();
        assert!(!out.status.success() && states == [&serde_json::Value::from("Failed"), &"Failed".into()], "{provider}: {answer}");
    }
}

/// An order that got no answer is neither placed nor not, and there is no id to
/// ask for.
#[test]
fn an_order_without_an_answer_may_be_placed() {
    let lab = Lab::new("no_answer");
    let submit = |provider: &str, base: &str| {
        lab.write_config(provider, base, Some(&lab.token_url), false);
        let source = match provider {
            "twist" => "Twist.nsl",
            "idt" => "IDT.nsl",
            _ => "Illumina.nsl",
        };
        let out = lab.nucle().args(["--json", "hardware", "export", source, "--provider", provider, "--config", "config.json", "--job-file", "job.jsonl", "--confirm"]).output().unwrap();
        assert!(!out.status.success() && !lab.job().exists(), "{provider}");
        let answer: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap_or_else(|e| panic!("{provider}: {e}: {}", stderr(&out)));
        (answer, stderr(&out))
    };
    for provider in ["twist", "idt", "illumina"] {
        for base in [silent(), server("500 Internal Server Error", "", "").0, server("200 OK", "", "").0] {
            let (answer, said) = submit(provider, &base);
            assert_eq!((&answer["ok"], &answer["status"]), (&false.into(), &"Unknown".into()), "{provider}: {answer}");
            for part in ["may have taken it", "in your account there", "before sending it again"] {
                assert!(said.contains(part) && answer["error"]["message"].as_str().unwrap().contains(part), "{provider}: {said}{answer}");
            }
        }
        for base in [nobody(), server("422 Unprocessable Content", "", "").0] {
            let (answer, said) = submit(provider, &base);
            assert!(answer["status"] == "Failed" && !said.contains("may have taken it"), "{provider}: {said}{answer}");
        }
    }
}
