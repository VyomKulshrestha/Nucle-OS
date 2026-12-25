//! In-browser build of the NucleScript Playground.
//!
//! Exposes the same operations as `nucle_playground`'s HTTP endpoints
//! (`/analyze`, `/benchmark`, `/pipeline-demo`, `/shelf-life`), as plain
//! JSON-string-in/JSON-string-out functions, so the frontend can call
//! straight into WASM instead of `fetch()`-ing a server. The response shape
//! matches the server exactly (including `{"error": "..."}` on failure) so
//! the same JS rendering code works against either backend.

use wasm_bindgen::prelude::*;

#[wasm_bindgen(start)]
pub fn init() {
    console_error_panic_hook::set_once();
}

#[derive(serde::Deserialize)]
struct AnalyzeRequest {
    source: String,
}

#[wasm_bindgen]
pub fn analyze(request_json: &str) -> String {
    let req: AnalyzeRequest = match serde_json::from_str(request_json) {
        Ok(r) => r,
        Err(e) => return error_json(&format!("JSON parse error: {}", e)),
    };
    let report = nucle_lang::playground::analyze_source(&req.source);
    serde_json::to_string(&report).unwrap_or_else(|e| error_json(&e.to_string()))
}

#[wasm_bindgen]
pub fn benchmark(request_json: &str) -> String {
    run_json(request_json, nucle_demo_core::run_benchmark)
}

#[wasm_bindgen]
pub fn pipeline_demo(request_json: &str) -> String {
    run_json(request_json, nucle_demo_core::run_pipeline_demo)
}

#[wasm_bindgen]
pub fn shelf_life(request_json: &str) -> String {
    run_json(request_json, nucle_demo_core::run_shelf_life)
}

fn run_json<Req, Res>(request_json: &str, handler: impl FnOnce(Req) -> Result<Res, String>) -> String
where
    Req: for<'de> serde::Deserialize<'de>,
    Res: serde::Serialize,
{
    let parsed: Req = match serde_json::from_str(request_json) {
        Ok(r) => r,
        Err(e) => return error_json(&format!("JSON parse error: {}", e)),
    };
    match handler(parsed) {
        Ok(result) => serde_json::to_string(&result).unwrap_or_else(|e| error_json(&e.to_string())),
        Err(e) => error_json(&e),
    }
}

fn error_json(message: &str) -> String {
    serde_json::json!({ "error": message }).to_string()
}

#[cfg(test)]
mod tests {
    /// The checker looks up what was counted and measured before, since nothing
    /// is simulated in a browser: it says the same there as on the command line.
    #[test]
    fn the_browser_warns_of_a_store_that_is_not_expected_back() {
        for (codec, says) in [("Fountain", "when they were counted at 10x coverage"), ("Ternary", "of the strands are lost or read wrong")] {
            let source = format!("pool p: DnaPool {{ codec: {codec}, redundancy: 2x, profile: Nanopore }}\nsimulate store \"a.bin\" into p {{ coverage: 10x }}\n");
            let report = super::analyze(&serde_json::json!({ "source": source }).to_string());
            assert!(report.contains("E-STORE-UNLIKELY-RECOVERY") && report.contains(says), "{codec}: {report}");
        }
    }
}
