//! `ookcite-mcp serve` and the signals that ask it to stop.
#![cfg(unix)]

use std::process::Stdio;
use std::time::Duration;

use rustix::process::{kill_process, Pid, Signal};
use tokio::io::{AsyncBufReadExt as _, BufReader};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

#[tokio::test]
async fn a_stop_signal_lets_the_call_under_way_finish() {
    for signal in [Signal::TERM, Signal::INT] {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/styles"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(Duration::from_secs(2))
                    .set_body_json(serde_json::json!([
                        {"id": "ieee", "title": "IEEE", "category": "Numeric"}
                    ])),
            )
            .mount(&api)
            .await;

        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ookcite-mcp"));
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("OOKCITE_") {
                command.env_remove(name);
            }
        }
        let mut server = command
            .args(["serve", "--bind", "127.0.0.1:0"])
            .env("OOKCITE_API", api.uri())
            .env("OOKCITE_MCP_HTTP_AUTH", "none")
            .env("NO_PROXY", "127.0.0.1")
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        // Read to the end of the test: the server may write until it ends.
        let mut said = BufReader::new(server.stderr.take().unwrap()).lines();
        let url = loop {
            let line = said.next_line().await.unwrap().expect("the server ended");
            let address = line
                .split_whitespace()
                .find(|word| word.starts_with("http://"));
            if let Some(address) = address {
                break address.to_string();
            }
        };

        let call = tokio::spawn(async move {
            let response = reqwest::Client::new()
                .post(url)
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-06-18")
                .json(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "list_styles", "arguments": {}},
                }))
                .send()
                .await?;
            Ok::<_, reqwest::Error>((response.status(), response.text().await?))
        });
        while api.received_requests().await.unwrap().is_empty() {
            assert!(!call.is_finished(), "the call never reached the API");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let pid = server
            .id()
            .and_then(|id| Pid::from_raw(id.try_into().ok()?));
        kill_process(pid.unwrap(), signal).unwrap();

        let (status, body) = call.await.unwrap().unwrap();
        assert_eq!(status, 200, "{signal:?}: {body}");
        assert!(body.contains("ID: ieee"), "{signal:?}: {body}");
        let ended = tokio::time::timeout(Duration::from_secs(5), server.wait())
            .await
            .expect("the server goes on after the signal")
            .unwrap();
        assert!(ended.success(), "{signal:?}: {ended}");
        drop(said);
    }
}
