//! End-to-end HTTP JSON-RPC checks for static MCP resources and prompts.
#![cfg(unix)]

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, BufReader};

fn parse_jsonrpc_body(body: &str) -> serde_json::Value {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(body) {
        return v;
    }
    for line in body.lines() {
        if let Some(rest) = line.strip_prefix("data:") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(trimmed) {
                    return v;
                }
            }
        }
    }
    panic!("could not parse JSON-RPC response from body:\n{body}");
}

#[tokio::test]
async fn resources_and_prompts_serve_over_mcp_http() {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ookcite-mcp"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("OOKCITE_") {
            command.env_remove(name);
        }
    }
    let mut server = command
        .args(["serve", "--bind", "127.0.0.1:0"])
        .env("OOKCITE_MCP_HTTP_AUTH", "none")
        .env("NO_PROXY", "127.0.0.1")
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();

    let mut said = BufReader::new(server.stderr.take().unwrap()).lines();
    let url = loop {
        let line = tokio::time::timeout(Duration::from_secs(5), said.next_line())
            .await
            .expect("server timed out before printing listen URL")
            .unwrap()
            .expect("server exited before printing listen URL");
        if let Some(address) = line
            .split_whitespace()
            .find(|word| word.starts_with("http://"))
        {
            break address.to_string();
        }
    };

    let client = reqwest::Client::new();
    let post = |version: &str, mut payload: serde_json::Value| {
        let client = client.clone();
        let url = url.clone();
        let version = version.to_string();
        async move {
            let mut req = client
                .post(&url)
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", &version);
            if version == "2026-07-28" {
                if let Some(method) = payload["method"].as_str() {
                    req = req.header("mcp-method", method);
                    if method == "resources/read" {
                        if let Some(uri) = payload["params"]["uri"].as_str() {
                            req = req.header("mcp-name", uri);
                        }
                    } else if method == "prompts/get" {
                        if let Some(name) = payload["params"]["name"].as_str() {
                            req = req.header("mcp-name", name);
                        }
                    }
                }
                if let Some(params) = payload
                    .get_mut("params")
                    .and_then(serde_json::Value::as_object_mut)
                {
                    params.insert(
                        "_meta".to_string(),
                        serde_json::json!({
                            "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                            "io.modelcontextprotocol/clientCapabilities": {},
                        }),
                    );
                }
            }
            let resp = req.json(&payload).send().await.unwrap();
            let status = resp.status();
            let body = resp.text().await.unwrap();
            (status, parse_jsonrpc_body(&body))
        }
    };

    // resources/list under 2026-07-28 carries ttlMs and cacheScope.
    let (status, listed) = post(
        "2026-07-28",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "resources/list",
            "params": {}
        }),
    )
    .await;
    assert_eq!(status, 200, "{listed}");
    let resources = listed["result"]["resources"].as_array().unwrap();
    assert_eq!(resources.len(), 4);
    assert_eq!(listed["result"]["ttlMs"], 0);
    assert_eq!(listed["result"]["cacheScope"], "public");

    // resources/read returns valid CodeMeta JSON-LD.
    let (status, read) = post(
        "2026-07-28",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "resources/read",
            "params": {"uri": "ookcite://citation/codemeta"}
        }),
    )
    .await;
    assert_eq!(status, 200, "{read}");
    let codemeta_text = read["result"]["contents"][0]["text"].as_str().unwrap();
    let codemeta: serde_json::Value = serde_json::from_str(codemeta_text).unwrap();
    assert_eq!(codemeta["@context"], "https://w3id.org/codemeta/3.0");
    assert_eq!(codemeta["name"], "ookcite-mcp");

    // Unknown URI returns a JSON-RPC error.
    let (status, missing) = post(
        "2025-06-18",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": {"uri": "ookcite://does-not-exist"}
        }),
    )
    .await;
    assert_eq!(status, 200, "{missing}");
    assert_eq!(missing["error"]["code"], -32002);

    // prompts/list & prompts/get work under 2026-07-28.
    let (status, prompts) = post(
        "2026-07-28",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "prompts/list",
            "params": {}
        }),
    )
    .await;
    assert_eq!(status, 200, "{prompts}");
    assert_eq!(
        prompts["result"]["prompts"][0]["name"],
        "cite_and_badge_project"
    );
    assert_eq!(prompts["result"]["ttlMs"], 0);
    assert_eq!(prompts["result"]["cacheScope"], "public");

    let (status, prompt) = post(
        "2026-07-28",
        serde_json::json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "prompts/get",
            "params": {
                "name": "cite_and_badge_project",
                "arguments": {
                    "project_name": "scimap",
                    "style": "chicago-author-date"
                }
            }
        }),
    )
    .await;
    assert_eq!(status, 200, "{prompt}");
    let prompt_text = prompt["result"]["messages"][0]["content"]["text"]
        .as_str()
        .unwrap();
    assert!(prompt_text.contains("scimap"));
    assert!(prompt_text.contains("chicago-author-date"));
    assert!(prompt_text.contains("ookcite-badge-light.svg"));

    let _ = server.kill().await;
    drop(said);
}
