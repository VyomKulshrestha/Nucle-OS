use tiny_http::{Server, Response, Header, Method};
use serde::{Deserialize, Serialize};
use std::io::Read;

use nucle_demo_core::{run_benchmark, run_pipeline_demo, run_shelf_life};

fn main() {
    let host = "127.0.0.1:8080";
    let server = Server::http(host).unwrap();
    println!("NucleScript Playground Server running at http://{}", host);

    // Embed the static HTML directly so that running the binary from any Cwd works
    let index_html = include_str!("../static/index.html");

    for request in server.incoming_requests() {
        match (request.method(), request.url()) {
            (&Method::Get, "/" | "/index.html") => {
                let response = Response::from_string(index_html)
                    .with_header(Header::from_bytes(&b"Content-Type"[..], &b"text/html; charset=utf-8"[..]).unwrap());
                let _ = request.respond(response);
            }
            (&Method::Post, "/analyze") => {
                handle_json(request, |body: AnalyzeRequest| {
                    Ok(nucle_lang::playground::analyze_source(&body.source))
                });
            }
            (&Method::Post, "/benchmark") => {
                handle_json(request, run_benchmark);
            }
            (&Method::Post, "/pipeline-demo") => {
                handle_json(request, run_pipeline_demo);
            }
            (&Method::Post, "/shelf-life") => {
                handle_json(request, run_shelf_life);
            }
            _ => {
                let response = Response::from_string("Not Found")
                    .with_status_code(404);
                let _ = request.respond(response);
            }
        }
    }
}

/// The largest body that is read: more than any program is.
const MOST_BYTES: u64 = 1 << 20;

/// The body of a request, or a status and why it is not taken.
fn read_body(body: &mut dyn Read) -> Result<String, (u16, String)> {
    let mut bytes = Vec::new();
    body.take(MOST_BYTES + 1).read_to_end(&mut bytes).map_err(|e| (400, format!("Error reading body: {e}")))?;
    if bytes.len() as u64 > MOST_BYTES {
        return Err((413, format!("The body is larger than {MOST_BYTES} bytes")));
    }
    String::from_utf8(bytes).map_err(|e| (400, format!("Error reading body: {e}")))
}

/// Read a JSON request body, deserialize it, run `handler`, and write back
/// a JSON response — shared by every endpoint so each handler only
/// deals with its own request/response shape.
fn handle_json<Req, Res>(
    mut request: tiny_http::Request,
    handler: impl FnOnce(Req) -> Result<Res, String>,
) where
    Req: for<'de> Deserialize<'de>,
    Res: Serialize,
{
    let body = match read_body(request.as_reader()) {
        Ok(body) => body,
        Err((status, why)) => {
            let _ = request.respond(Response::from_string(why).with_status_code(status));
            return;
        }
    };

    let parsed: Req = match serde_json::from_str(&body) {
        Ok(r) => r,
        Err(e) => {
            let response = Response::from_string(format!("JSON parse error: {}", e)).with_status_code(400);
            let _ = request.respond(response);
            return;
        }
    };

    match handler(parsed) {
        Ok(result) => {
            let json = serde_json::to_string(&result).unwrap();
            let response = Response::from_string(json)
                .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap());
            let _ = request.respond(response);
        }
        Err(e) => {
            let json = serde_json::json!({ "error": e }).to_string();
            let response = Response::from_string(json)
                .with_status_code(400)
                .with_header(Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..]).unwrap());
            let _ = request.respond(response);
        }
    }
}

#[derive(Deserialize)]
struct AnalyzeRequest {
    source: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body that never ends was read until the memory was full.
    #[test]
    fn a_body_of_any_size_is_not_read() {
        assert_eq!(read_body(&mut &b"{\"source\": \"\"}"[..]).unwrap(), "{\"source\": \"\"}");
        let full = vec![b' '; MOST_BYTES as usize];
        assert_eq!(read_body(&mut &full[..]).unwrap().len(), full.len());
        for (status, mut endless) in [(413, std::io::repeat(b' ')), (413, std::io::repeat(0xff))] {
            assert_eq!(read_body(&mut endless).unwrap_err().0, status);
        }
        assert_eq!(read_body(&mut &[0xffu8][..]).unwrap_err().0, 400);
    }
}
