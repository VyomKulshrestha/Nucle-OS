//! Whom `nucle hardware export` sends to, run whole and without any way to
//! reach a vendor.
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
