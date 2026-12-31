//! The key that a client hands to the server at its start.

use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// The server without any setting of the machine that runs the test.
fn server() -> tokio::process::Command {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ookcite-mcp"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("OOKCITE_") {
            command.env_remove(name);
        }
    }
    command
}

/// What the server answers to the same tool call, made `calls` times over
/// one session. The API knows the key, or it does not.
async fn answers(known: bool, calls: i64) -> Vec<String> {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .and(header("authorization", "Bearer ookc_presented"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authenticated": known,
            "plan": if known { "Free" } else { "Anonymous" },
            "lookups_remaining": 19,
            "lookups_limit": if known { 60 } else { 20 }
        })))
        .expect(1)
        .mount(&api)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/styles/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "ieee", "title": "IEEE", "category": "Numeric"}
        ])))
        .mount(&api)
        .await;

    let mut running = server()
        .env("OOKCITE_API", api.uri())
        .env("OOKCITE_API_KEY", "ookc_presented")
        .env("NO_PROXY", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut to_server = running.stdin.take().unwrap();
    let mut from_server = BufReader::new(running.stdout.take().unwrap()).lines();
    let mut ask = vec![
        serde_json::json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "key-test", "version": "0"}
            }
        }),
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    ];
    ask.extend((1..=calls).map(|id| {
        serde_json::json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {"name": "search_styles", "arguments": {"query": "ieee"}}
        })
    }));
    let mut said = Vec::new();
    for message in ask {
        to_server
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        while message["id"].is_i64() {
            let line = tokio::time::timeout(Duration::from_secs(20), from_server.next_line())
                .await
                .expect("the server does not answer")
                .unwrap()
                .expect("the server ended");
            let answer: serde_json::Value = serde_json::from_str(&line).unwrap();
            if answer["id"] == message["id"] {
                if let Some(blocks) = answer["result"]["content"].as_array() {
                    let texts: Vec<_> = blocks.iter().filter_map(|b| b["text"].as_str()).collect();
                    said.push(texts.join("\n"));
                }
                break;
            }
        }
    }
    said
}

/// The API answers such a key like no key, so the user has to hear it.
#[tokio::test]
async fn every_answer_names_a_key_that_the_api_does_not_know() {
    let said = answers(false, 2).await;
    assert_eq!(said.len(), 2);
    for answer in said {
        assert!(answer.contains("IEEE"), "{answer}");
        assert!(answer.contains("does not accept the key"), "{answer}");
        assert!(!answer.contains("ookc_presented"), "{answer}");
    }
}

#[tokio::test]
async fn an_answer_for_a_known_key_stays_as_it_is() {
    for answer in answers(true, 2).await {
        assert!(answer.contains("IEEE"), "{answer}");
        assert!(!answer.contains("the key"), "{answer}");
    }
}

#[tokio::test]
async fn a_reference_without_a_value_stops_the_server() {
    let output = server()
        .env("OOKCITE_API_KEY", "${OOKCITE_API_KEY}")
        .stdin(Stdio::null())
        .output()
        .await
        .unwrap();
    let said = String::from_utf8(output.stderr).unwrap();
    assert!(!output.status.success(), "{said}");
    assert!(
        said.contains("OOKCITE_API_KEY holds the text of the client configuration"),
        "{said}"
    );
}

/// Without a default the client would hand over the reference itself.
#[test]
fn the_shipped_configuration_also_works_without_a_key() {
    let configuration: serde_json::Value =
        serde_json::from_str(include_str!("../.mcp.json")).unwrap();
    let settings = &configuration["mcpServers"]["ookcite"]["env"];
    assert_eq!(settings["OOKCITE_API_KEY"], "${OOKCITE_API_KEY:-}");
}

async fn anonymous_calls(requests: Vec<serde_json::Value>) -> Vec<(Vec<String>, bool)> {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/styles/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "ieee", "title": "IEEE", "category": "Numeric"}
        ])))
        .mount(&api)
        .await;

    let mut running = server()
        .env("OOKCITE_API", api.uri())
        .env("OOKCITE_PROVIDERS", "off")
        .env("NO_PROXY", "127.0.0.1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut to_server = running.stdin.take().unwrap();
    let mut from_server = BufReader::new(running.stdout.take().unwrap()).lines();
    let mut ask = vec![
        serde_json::json!({
            "jsonrpc": "2.0", "id": 0, "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": {"name": "anon-test", "version": "0"}
            }
        }),
        serde_json::json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
    ];
    ask.extend(requests);
    let mut said = Vec::new();
    for message in ask {
        to_server
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        while message["id"].is_i64() {
            let line = tokio::time::timeout(Duration::from_secs(20), from_server.next_line())
                .await
                .expect("the server does not answer")
                .unwrap()
                .expect("the server ended");
            let answer: serde_json::Value = serde_json::from_str(&line).unwrap();
            if answer["id"] == message["id"] {
                if message["id"] != 0 {
                    let blocks: Vec<String> = answer["result"]["content"]
                        .as_array()
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| item["text"].as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default();
                    let is_error = answer["result"]["isError"].as_bool().unwrap_or(false);
                    said.push((blocks, is_error));
                }
                break;
            }
        }
    }
    said
}

#[tokio::test]
async fn anonymous_session_prompts_on_first_call_and_periodically_thereafter() {
    let calls: Vec<_> = (1..=6)
        .map(|id| {
            serde_json::json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": {"name": "search_styles", "arguments": {"query": "ieee"}}
            })
        })
        .collect();
    let said = anonymous_calls(calls).await;
    assert_eq!(said.len(), 6);
    let signup = ookcite_mcp::pricing_contract::OOKCITE_SIGNUP_URL;
    for (idx, (blocks, is_error)) in said.iter().enumerate() {
        let joined = blocks.join("\n");
        assert!(!is_error, "call {}: {joined}", idx + 1);
        assert!(joined.contains("IEEE"), "call {}: {joined}", idx + 1);
        if idx == 0 || idx == 5 {
            assert!(
                joined.contains(signup),
                "call {} should carry free-account prompt: {joined}",
                idx + 1
            );
            assert!(
                joined.contains("verify_references"),
                "call {} should name batch verify_references benefit: {joined}",
                idx + 1
            );
        } else {
            assert!(
                !joined.contains(signup),
                "call {} should stay quiet between reminders: {joined}",
                idx + 1
            );
        }
    }
}

#[tokio::test]
async fn anonymous_verify_references_requires_key_without_duplicate_prompt() {
    let said = anonymous_calls(vec![serde_json::json!({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {
            "name": "verify_references",
            "arguments": {"dois": ["10.1038/187493a0"]}
        }
    })])
    .await;
    assert_eq!(said.len(), 1);
    let (blocks, is_error) = &said[0];
    let signup = ookcite_mcp::pricing_contract::OOKCITE_SIGNUP_URL;
    assert!(
        *is_error,
        "anonymous verify_references must error: {blocks:?}"
    );
    assert_eq!(
        blocks.len(),
        1,
        "auth-required message already carries signup URL; must not duplicate: {blocks:?}"
    );
    assert!(blocks[0].starts_with("AUTH REQUIRED:"), "{blocks:?}");
    assert!(blocks[0].contains(signup), "{blocks:?}");
    assert!(blocks[0].contains("validate_doi"), "{blocks:?}");
}
