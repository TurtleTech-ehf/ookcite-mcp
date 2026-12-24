//! # OokCite MCP Server
//!
//! A [Model Context Protocol](https://modelcontextprotocol.io/) server that
//! gives LLMs the ability to validate DOIs, format citations, and catch
//! hallucinated academic references.
//!
//! Connects to the public OokCite API at <https://ookcite.turtletech.us>.
//! Basic usage requires no API key, but adding one unlocks higher rate limits.
//!
//! Implementation lives in [`server`]; argument types in [`tool_args`]; pure
//! helpers in [`collection_entries`], [`resolve_helpers`], [`bib_audit`], and
//! [`http_error`].

mod batch_limits;
mod bib_audit;
mod bib_export;
mod bib_names;
mod bib_source;
mod bibliographic;
mod cli;
mod collection_entries;
mod constants;
mod entry_type;
mod http_error;
mod http_serve;
mod inbound_auth;
mod named_record;
mod oidc_resource;
mod overrides;
mod plaintext;
mod policy;
mod providers;
mod resolve_helpers;
mod ridley_library;
mod server;
mod setup;
mod shape_regressions;
mod tool_args;
mod work_record;

use rmcp::ServiceExt;

use crate::cli::{check_for_updates, load_configured_auth, validate_auth};
use crate::constants::{api_base_url, startup_probes_enabled, version_output};
use crate::server::Server;
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("audit") {
        let audit_args = &args[2..];
        let needs_auth = !audit_args
            .iter()
            .take_while(|a| a.as_str() != "--")
            .any(|a| matches!(a.as_str(), "--offline" | "-h" | "--help"));
        if needs_auth {
            load_configured_auth().await?;
        }
        let exit_code = run_cli_audit(audit_args).await?;
        if exit_code != 0 {
            std::process::exit(exit_code);
        }
        return Ok(());
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{}", version_output());
        return Ok(());
    }
    if args.iter().any(|a| a == "setup") {
        if !setup::run(&args).await {
            std::process::exit(1);
        }
        return Ok(());
    }
    if args.iter().any(|a| a == "serve") {
        // Do not load a stored desktop key into this process. HTTP auth is the
        // inbound bearer on each request; a process key must not stand in for it.
        http_serve::serve(&inbound_auth::bind_from_args(&args)).await?;
        return Ok(());
    }
    #[cfg(feature = "demo-mock")]
    if let Ok(base) = std::env::var("OOKCITE_DEMO_MOCK_BASE") {
        let service = Server::new_demo(base)?
            .serve(rmcp::transport::io::stdio())
            .await?;
        service.waiting().await?;
        return Ok(());
    }
    load_configured_auth().await?;
    if args.iter().any(|a| a == "doctor") {
        // Stdout OK for human CLI; MCP never uses this path for JSON-RPC.
        println!("{}", Server::doctor_report_sync_prelude());
        let report = Server::try_new()?.doctor_report().await;
        println!("{report}");
        return Ok(());
    }

    // MCP stdio: never write banners to stdout (JSON-RPC only). Optional
    // startup probes stay on stderr and are off by default for faster connect.
    if startup_probes_enabled() {
        validate_auth(&api_base_url()).await;
        check_for_updates().await;
    } else if std::env::var("OOKCITE_API_KEY").is_err() {
        eprintln!(
            "ookcite-mcp: OOKCITE_API_KEY not set (anonymous/IP-rate-limited). \
             Set OOKCITE_STARTUP_PROBES=1 for full auth/update checks at launch. \
             Run `ookcite-mcp doctor` for a full readiness report."
        );
    }

    if args.iter().any(|arg| arg == "--measure-activation") {
        inbound_auth::enable_device_measurement();
    }
    // One person on this machine: keep the local override store.
    let server = Server::try_new()?.with_overrides(overrides::OverrideStore::for_transport(
        overrides::Transport::Stdio,
    ));
    let service = server.serve(rmcp::transport::io::stdio()).await?;
    service.waiting().await?;
    Ok(())
}

/// CLI entrypoint for `ookcite-mcp audit <file.bib> [--offline] [--fail-on-warning]`.
///
/// Designed for CI pipelines (including `.github/actions/cite-audit/action.yml`):
/// parses the bibliography, validates ISO 2108 ISBN check digits and DOI syntax,
/// and when not `--offline` checks DOIs & retractions through the OokCite API.
/// Returns 0 on clean pass, 1 on broken/retracted/withdrawn/unchecked/upstream/invalid-ISBN findings.
async fn run_cli_audit(args: &[String]) -> anyhow::Result<i32> {
    let mut bib_path: Option<&str> = None;
    let mut offline = false;
    let mut fail_on_warning = false;
    let mut end_of_flags = false;
    for arg in args {
        if end_of_flags {
            if bib_path.is_none() {
                bib_path = Some(arg.as_str());
            } else {
                anyhow::bail!("unexpected extra argument: {arg}");
            }
            continue;
        }
        match arg.as_str() {
            "--" => end_of_flags = true,
            "--offline" => offline = true,
            "--fail-on-warning" => fail_on_warning = true,
            "-h" | "--help" => {
                println!("Usage: ookcite-mcp audit <file.bib> [--offline] [--fail-on-warning]");
                return Ok(0);
            }
            other if !other.starts_with('-') && bib_path.is_none() => bib_path = Some(other),
            other if !other.starts_with('-') => {
                anyhow::bail!("unexpected extra argument: {other}");
            }
            other => anyhow::bail!("unknown audit flag: {other}"),
        }
    }
    let path = bib_path.ok_or_else(|| anyhow::anyhow!("missing bibliography file path"))?;
    let content = read_capped_bib_file(path, constants::AUDIT_BIB_MAX_BYTES).await?;
    let entries = bib_audit::parse_bibtex(&content).map_err(|e| anyhow::anyhow!(e))?;
    let local_issues = bib_audit::local_syntax_issues(&entries);
    if offline {
        println!(
            "Offline audit of {path}: {} entries, {} local syntax/ISBN issue(s).",
            entries.len(),
            local_issues.len()
        );
        for issue in &local_issues {
            println!("  - {issue}");
        }
        return Ok(if local_issues.is_empty() { 0 } else { 1 });
    }
    let report = Server::try_new()?.audit_bibliography_text(&content).await;
    println!("{report}");
    if !local_issues.is_empty() {
        println!("\nLocal syntax / ISBN check-digit findings:");
        for issue in &local_issues {
            println!("  - {issue}");
        }
    }
    Ok(audit_report_exit_code(
        &report,
        &local_issues,
        fail_on_warning,
    ))
}

async fn read_capped_bib_file(path: &str, max_bytes: usize) -> anyhow::Result<String> {
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let metadata = tokio::fs::metadata(path)
        .await
        .map_err(|e| anyhow::anyhow!("failed to read `{path}`: {e}"))?;
    if metadata.is_file() && metadata.len() > max_u64 {
        anyhow::bail!(
            "bibliography `{path}` is {} bytes; the limit is {max_bytes}",
            metadata.len()
        );
    }
    let owned_path = path.to_string();
    let initial_capacity = if metadata.is_file() {
        usize::try_from(metadata.len())
            .unwrap_or(max_bytes)
            .min(max_bytes)
            .min(64 * 1024)
    } else {
        0
    };
    tokio::task::spawn_blocking(move || -> anyhow::Result<String> {
        use std::io::Read as _;

        let file = std::fs::File::open(&owned_path)
            .map_err(|e| anyhow::anyhow!("failed to read `{owned_path}`: {e}"))?;
        let mut bytes = Vec::with_capacity(initial_capacity);
        file.take(max_u64.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(|e| anyhow::anyhow!("failed to read `{owned_path}`: {e}"))?;
        if bytes.len() > max_bytes {
            anyhow::bail!("bibliography `{owned_path}` exceeds the {max_bytes}-byte limit");
        }
        String::from_utf8(bytes)
            .map_err(|e| anyhow::anyhow!("failed to read `{owned_path}` as UTF-8: {e}"))
    })
    .await
    .map_err(|e| anyhow::anyhow!("bibliography read task failed: {e}"))?
}

fn audit_report_exit_code(report: &str, local_issues: &[String], fail_on_warning: bool) -> i32 {
    let summary_line = report.lines().nth(1).unwrap_or("");
    let severe = report.starts_with("REFUSED:")
        || report.starts_with("ACCESS DENIED:")
        || report.starts_with("BibTeX parse error:")
        || report.starts_with("No BibTeX entries found.")
        || http_error::upstream_failure_report(report).is_some()
        || summary_line.contains("RETRACTED")
        || summary_line.contains("WITHDRAWN")
        || summary_line.contains("BROKEN")
        || summary_line.contains("UPSTREAM")
        || summary_line.contains("UNCHECKED")
        || report.contains(" | RETRACTED | ")
        || report.contains(" | WITHDRAWN | ")
        || report.contains(" | BROKEN | ")
        || report.contains(" | UPSTREAM | ")
        || report.contains(" | UNCHECKED | ")
        || !local_issues.is_empty();
    let warned = summary_line.contains("CONCERN")
        || summary_line.contains("MISMATCH")
        || report.contains(" | CONCERN | ")
        || report.contains(" | MISMATCH | ");
    if severe || (fail_on_warning && warned) {
        1
    } else {
        0
    }
}

#[cfg(test)]
mod tests {
    use super::audit_report_exit_code;

    #[test]
    fn cli_audit_exit_code_fails_closed_on_refusals_upstream_and_unchecked() {
        let none: Vec<String> = Vec::new();
        assert_eq!(
            audit_report_exit_code("ACCESS DENIED: invalid key", &none, false),
            1
        );
        assert_eq!(
            audit_report_exit_code(
                "No BibTeX entries found. This text looks like RIS.",
                &none,
                false
            ),
            1
        );
        assert_eq!(
            audit_report_exit_code("RATE LIMITED: 429 Too Many Requests", &none, false),
            1
        );
        assert_eq!(
            audit_report_exit_code(
                "Audited 1 entries, 1 with a DOI.\n1 UPSTREAM.\n\n1. k | UPSTREAM | doi:10.1/x",
                &none,
                false
            ),
            1
        );
        assert_eq!(
            audit_report_exit_code(
                "Audited 1 entries, 1 with a DOI.\n1 UNCHECKED.\n\n1. k | UNCHECKED | doi:10.1/x",
                &none,
                false
            ),
            1
        );
        assert_eq!(
            audit_report_exit_code(
                "Audited 1 entries, 1 with a DOI.\n1 CONCERN.\n\n1. k | CONCERN | doi:10.1/x",
                &none,
                false
            ),
            0
        );
        assert_eq!(
            audit_report_exit_code(
                "Audited 1 entries, 1 with a DOI.\n1 CONCERN.\n\n1. k | CONCERN | doi:10.1/x",
                &none,
                true
            ),
            1
        );
        assert_eq!(
            audit_report_exit_code(
                "Audited 1 entries, 1 with a DOI.\n1 OK.\n\n1. k | OK | doi:10.1/x | BROKEN symmetry",
                &none,
                true
            ),
            0
        );
    }

    #[tokio::test]
    async fn read_capped_bib_file_accepts_file_at_limit_and_rejects_oversized_file() {
        let dir = tempfile::tempdir().unwrap();
        let ok_path = dir.path().join("ok.bib");
        let payload = "@article{k, title={x}}";
        std::fs::write(&ok_path, payload).unwrap();

        let read = super::read_capped_bib_file(ok_path.to_str().unwrap(), payload.len())
            .await
            .expect("file at exact byte cap should succeed");
        assert_eq!(read, payload);

        let too_big_path = dir.path().join("too_big.bib");
        std::fs::write(&too_big_path, format!("{payload}!")).unwrap();
        let err = super::read_capped_bib_file(too_big_path.to_str().unwrap(), payload.len())
            .await
            .expect_err("oversized file should be rejected");
        assert!(
            err.to_string()
                .contains(&format!("the limit is {}", payload.len())),
            "{err}"
        );
    }
}
