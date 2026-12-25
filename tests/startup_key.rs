//! The key that a client hands to the server at its start.

use std::process::Stdio;

#[tokio::test]
async fn a_reference_without_a_value_stops_the_server() {
    let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_ookcite-mcp"));
    for (name, _) in std::env::vars_os() {
        if name.to_string_lossy().starts_with("OOKCITE_") {
            command.env_remove(name);
        }
    }
    let output = command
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
