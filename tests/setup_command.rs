//! `ookcite-mcp setup` with a stand-in for `npx` that writes down its calls.
#![cfg(unix)]

use std::os::unix::fs::PermissionsExt as _;

use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

const KEY: &str = "ookc_setup-test-key";

const NPX: &str = r#"#!/bin/sh
here=$(dirname "$0")
printf '%s\n' "$*" >>"$here/calls"
if [ "$3" = list ]; then cat "$here/listing"; else exit "${MOCK_ADD_EXIT:-0}"; fi
"#;

struct Run {
    success: bool,
    /// The arguments of `npx`, one line per call.
    calls: Vec<String>,
    /// Standard output and standard error.
    said: String,
}

/// Runs setup. `listing` is what `npx -y add-mcp list` prints.
async fn setup(arguments: &[&str], settings: &[(&str, String)], listing: &str) -> Run {
    let directory = tempfile::tempdir().unwrap();
    let here = directory.path();
    std::fs::write(here.join("listing"), listing).unwrap();
    std::fs::write(here.join("npx"), NPX).unwrap();
    std::fs::set_permissions(here.join("npx"), std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ookcite-mcp"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("OOKCITE_") {
            command.env_remove(name);
        }
    }
    let search_path = std::env::var("PATH").unwrap();
    let output = command
        .arg("setup")
        .args(arguments)
        .env("PATH", format!("{}:{search_path}", here.display()))
        .env("HOME", here)
        .env("NO_PROXY", "127.0.0.1")
        .envs(settings.iter().map(|(name, value)| (name, value)))
        .output()
        .await
        .unwrap();
    let calls = std::fs::read_to_string(here.join("calls")).unwrap_or_default();
    Run {
        success: output.status.success(),
        calls: calls.lines().map(String::from).collect(),
        said: [output.stdout, output.stderr]
            .map(|bytes| String::from_utf8(bytes).unwrap())
            .concat(),
    }
}

/// An API that gives this answer about [`KEY`].
async fn api(status: u16, authenticated: bool) -> MockServer {
    let api = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .and(header("authorization", format!("Bearer {KEY}")))
        .respond_with(
            ResponseTemplate::new(status).set_body_json(serde_json::json!({
                "authenticated": authenticated,
                "username": "ada",
                "plan": "Free",
                "lookups_remaining": 60,
                "lookups_limit": 60
            })),
        )
        .expect(1)
        .mount(&api)
        .await;
    api
}

#[tokio::test]
async fn a_key_is_configured_together_with_the_server_that_knows_it() {
    let api = api(200, true).await;
    let run = setup(&["--key", KEY], &[("OOKCITE_API", api.uri())], "").await;
    let [call] = run.calls.as_slice() else {
        panic!("{:?}", run.calls);
    };
    assert!(
        call.contains(&format!(" --env OOKCITE_API_KEY={KEY}")),
        "{call}"
    );
    assert!(
        call.contains(&format!(" --env OOKCITE_API={}", api.uri())),
        "{call}"
    );
    assert!(run.success);
    assert!(!run.said.contains(KEY));
    let setting = format!("\"OOKCITE_API\": \"{}\"", api.uri());
    assert!(run.said.contains(&setting), "{}", run.said);
}

#[tokio::test]
async fn a_refused_key_is_not_written() {
    for (status, authenticated) in [(401, false), (403, false), (200, false)] {
        let api = api(status, authenticated).await;
        let run = setup(&["--key", KEY], &[("OOKCITE_API", api.uri())], "context7\n").await;
        let [list, add] = run.calls.as_slice() else {
            panic!("{:?}", run.calls);
        };
        assert_eq!(list, "-y add-mcp list");
        assert!(
            add.contains(&format!(" --env OOKCITE_API={}", api.uri())),
            "{add}"
        );
        assert!(!run.success);
        assert!(!add.contains("OOKCITE_API_KEY"), "{add}");
        assert!(!run.said.contains(KEY), "{}", run.said);
        assert!(
            run.said.contains("Continuing with keyless config"),
            "{}",
            run.said
        );
    }
}

#[tokio::test]
async fn a_refused_key_leaves_an_existing_entry_alone() {
    let api = api(401, false).await;
    let run = setup(
        &["--key", KEY],
        &[("OOKCITE_API", api.uri())],
        "  ookcite  stdio\n",
    )
    .await;
    assert_eq!(run.calls, ["-y add-mcp list"]);
    assert!(!run.success);
    assert!(run.said.contains("Nothing was written"), "{}", run.said);
}

#[tokio::test]
async fn a_key_nobody_could_check_is_written_and_named_as_such() {
    let api = api(503, false).await;
    let run = setup(&["--key", KEY], &[("OOKCITE_API", api.uri())], "").await;
    let [call] = run.calls.as_slice() else {
        panic!("{:?}", run.calls);
    };
    assert!(
        call.contains(&format!(" --env OOKCITE_API_KEY={KEY}")),
        "{call}"
    );
    assert!(run.success);
    assert!(!run.said.contains(KEY));
    assert!(run.said.contains("NOT CHECKED"), "{}", run.said);
    assert!(run.said.contains("503 Service Unavailable"), "{}", run.said);
}

#[tokio::test]
async fn an_option_without_its_value_writes_nothing() {
    let run = setup(&["--key"], &[("OOKCITE_API_KEY", KEY.into())], "").await;
    assert!(run.calls.is_empty(), "{:?}", run.calls);
    assert!(!run.success);
    assert!(run.said.contains("--key requires a value"), "{}", run.said);
}

#[tokio::test]
async fn a_blank_key_variable_counts_as_no_key() {
    let run = setup(&[], &[("OOKCITE_API_KEY", " ".into())], "").await;
    let [call] = run.calls.as_slice() else {
        panic!("{:?}", run.calls);
    };
    assert!(!call.contains("--env"), "{call}");
    assert!(run.said.contains("No API key provided"), "{}", run.said);
}

#[tokio::test]
async fn connect_looks_for_an_existing_entry_before_the_sign_in() {
    let dashboard = MockServer::start().await;
    let run = setup(
        &["--connect", "--device"],
        &[("OOKCITE_DASHBOARD_API", dashboard.uri())],
        "ookcite\n",
    )
    .await;
    assert_eq!(run.calls, ["-y add-mcp list"]);
    assert!(!run.success);
    assert!(run.said.contains("use --replace-config"), "{}", run.said);
    assert!(dashboard.received_requests().await.unwrap().is_empty());
}

#[tokio::test]
async fn setup_reports_actual_completion_to_the_calling_process() {
    let failed = setup(&[], &[("MOCK_ADD_EXIT", "17".into())], "").await;
    assert!(!failed.success);
    assert!(failed.said.contains("add-mcp failed"));
    assert!(!failed.said.contains("Restart your MCP clients"));
    let invalid = setup(&["--connect", "--key", KEY], &[], "").await;
    assert!(!invalid.success);
    assert!(invalid.calls.is_empty());
    assert!(!invalid.said.contains(KEY));
    let help = setup(&["--help"], &[], "").await;
    assert!(help.success);
    assert!(help.calls.is_empty());
    assert!(setup(&[], &[], "").await.success);
}
