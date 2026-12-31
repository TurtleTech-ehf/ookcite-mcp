//! Unit tests for MCP server handlers, provider stubs, and probe redaction.

#![cfg(test)]

use super::*;
use crate::collection_entries::{
    format_collection_entry_line, person_from_name, resolve_entry_id_in_collection,
};
use crate::constants::version_output;
use crate::policy::{mutate_block_message, redact_api_key_hint};
use crate::tool_args::{
    default_style, AcceptWorkspaceInviteArgs, AuditBibliographyArgs, BatchMoveArgs,
    BatchResolveArgs, BibliographicClaim, CreateWorkspaceArgs, DoiArgs, FormatArgs,
    GetWorkspaceArgs, InviteWorkspaceMemberArgs, KeyStatusArgs, ListWorkspacesArgs,
    MergeEntriesArgs, OrcidProfileArgs, OrcidSearchArgs, RemoveWorkspaceMemberArgs, ReverseArgs,
    SaveToRidleyArgs, UpdateEntryMetadataArgs, UsageArgs, VerifyArgs, WorkspaceAddEntriesArgs,
    WorkspaceCollectionsArgs, WorkspaceCreateCollectionArgs, WorkspaceExportCollectionArgs,
    WorkspaceMemberRoleArgs,
};

/// Serializes OOKCITE_API_KEY mutations across parallel tokio tests.
fn env_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

pub(super) struct EnvGuard {
    key: &'static str,
    prev: Option<String>,
    _lock: std::sync::MutexGuard<'static, ()>,
}
impl EnvGuard {
    pub(super) fn set(key: &'static str, val: &str) -> Self {
        let lock = env_lock();
        let prev = std::env::var(key).ok();
        // SAFETY: held under env_lock for the guard lifetime.
        unsafe { std::env::set_var(key, val) };
        Self {
            key,
            prev,
            _lock: lock,
        }
    }

    pub(super) fn unset(key: &'static str) -> Self {
        let lock = env_lock();
        let prev = std::env::var(key).ok();
        // SAFETY: held under env_lock for the guard lifetime.
        unsafe { std::env::remove_var(key) };
        Self {
            key,
            prev,
            _lock: lock,
        }
    }
}
impl Drop for EnvGuard {
    fn drop(&mut self) {
        match self.prev.take() {
            Some(v) => unsafe { std::env::set_var(self.key, v) },
            None => unsafe { std::env::remove_var(self.key) },
        }
    }
}

/// Several environment variables, restored together under `env_lock`.
struct EnvScope {
    prev: Vec<(&'static str, Option<String>)>,
    _lock: std::sync::MutexGuard<'static, ()>,
}

impl EnvScope {
    fn apply(pairs: &[(&'static str, Option<&str>)]) -> Self {
        let lock = env_lock();
        let mut prev = Vec::with_capacity(pairs.len());
        for (key, value) in pairs {
            prev.push((*key, std::env::var(key).ok()));
            // SAFETY: held under env_lock for the guard lifetime.
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
        Self { prev, _lock: lock }
    }
}

impl Drop for EnvScope {
    fn drop(&mut self) {
        for (key, value) in self.prev.drain(..).rev() {
            // SAFETY: held under env_lock for the guard lifetime.
            match value {
                Some(value) => unsafe { std::env::set_var(key, value) },
                None => unsafe { std::env::remove_var(key) },
            }
        }
    }
}

fn provider_env<'a>(
    extra: &[(&'static str, Option<&'a str>)],
) -> Vec<(&'static str, Option<&'a str>)> {
    let mut pairs = vec![
        ("OOKCITE_PROVIDERS", None),
        ("OOKCITE_CROSSREF_API", None),
        ("OOKCITE_DATACITE_API", None),
        ("OOKCITE_ZENODO_API", None),
        ("OOKCITE_DOI_API", None),
        ("OOKCITE_API", None),
        ("OOKCITE_API_KEY", None),
        ("OOKCITE_API_KEY_COMMAND", None),
        ("OOKCITE_API_KEY_FILE", None),
        ("OOKCITE_CREDENTIAL_STORE", None),
        ("OOKCITE_STARTUP_PROBES", None),
    ];
    for (key, value) in extra {
        if let Some(slot) = pairs.iter_mut().find(|(name, _)| name == key) {
            slot.1 = *value;
        } else {
            pairs.push((*key, *value));
        }
    }
    pairs
}

#[test]
fn doctor_prelude_has_version_not_raw_key() {
    let prelude = Server::doctor_report_sync_prelude();
    assert!(prelude.contains("ookcite-mcp"));
    assert!(!prelude.contains("ookc_"));
    assert!(redact_api_key_hint(Some("ookc_secretkey12")).contains("…"));
    assert!(mutate_block_message().contains("BLOCKED"));
}

/// Quota preflight must refuse before any LOOKUP_DOI POST (wiremock count 0).
#[tokio::test]
async fn verify_references_refuses_when_quota_insufficient_without_lookup_posts() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authenticated": true,
            "username": "test",
            "plan": "free",
            "lookups_remaining": 1,
            "lookups_limit": 30
        })))
        .expect(1..)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(0..)
        .mount(&mock)
        .await;
    // Any lookup would fail the test via expect(0) — use a separate mock that must not be hit.
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1/x",
            "title": "should not be fetched"
        })))
        .expect(0)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_testkey_for_preflight");
    let s = test_server(&mock.uri());
    let out = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1/a".into(), "10.1/b".into(), "10.1/c".into()],
            ..Default::default()
        }))
        .await;
    assert!(
        out.contains("REFUSED"),
        "expected REFUSED quota message, got: {out}"
    );
    assert!(
        !out.contains("should not be fetched"),
        "must not have performed metered lookups: {out}"
    );
}

/// Collection members are labeled without requiring LOOKUP_DOI when quota is tight
/// but membership covers part of the batch (remaining 0 → refuse, members still listed).
#[tokio::test]
async fn verify_references_lists_collection_members_without_lookup_when_refused() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "lookups_remaining": 0,
            "lookups_limit": 30
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": "doi:10.1038/187493a0",
                "metadata": {
                    "doi": "10.1038/187493a0",
                    "title": "Stimulated Optical Radiation in Ruby"
                }
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_testkey_members");
    let s = test_server(&mock.uri());
    let out = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/187493a0".into(), "10.1/not-in-collection".into()],
            ..Default::default()
        }))
        .await;
    assert!(out.contains("REFUSED"), "got: {out}");
    assert!(
        out.contains("collection") || out.contains("187493a0"),
        "member should appear in output: {out}"
    );
}

async fn mount_mixed_member_batch(mock: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "lookups_remaining": 2,
            "lookups_limit": 30
        })))
        .expect(1)
        .mount(mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "lab"}
        ])))
        .expect(1)
        .mount(mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": "doi:10.5555/member",
                "metadata": {
                    "doi": "10.5555/member",
                    "title": "Collection Member"
                }
            }]
        })))
        .expect(1)
        .mount(mock)
        .await;
    for (doi, title) in [
        ("10.5555/first", "First Lookup"),
        ("10.5555/last", "Last Lookup"),
    ] {
        Mock::given(method("POST"))
            .and(path("/api/v1/lookup/doi"))
            .and(body_string_contains(doi))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "doi": doi,
                "title": title
            })))
            .expect(1)
            .mount(mock)
            .await;
    }
}

#[tokio::test]
async fn mixed_member_metadata_stays_in_the_callers_doi_order() {
    let mock = MockServer::start().await;
    mount_mixed_member_batch(&mock).await;
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_testkey_mixed_order");
    let entries = test_server(&mock.uri())
        .resolve_dois_with_preflight(&[
            "10.5555/first".into(),
            "10.5555/member".into(),
            "10.5555/last".into(),
        ])
        .await
        .expect("mixed batch should resolve");
    let dois: Vec<_> = entries
        .iter()
        .filter_map(|entry| entry["doi"].as_str())
        .collect();
    assert_eq!(dois, ["10.5555/first", "10.5555/member", "10.5555/last"]);
}

#[tokio::test]
async fn verify_references_keeps_mixed_member_lines_in_input_order() {
    let mock = MockServer::start().await;
    mount_mixed_member_batch(&mock).await;
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_testkey_verify_order");
    let output = test_server(&mock.uri())
        .verify_references(Parameters(VerifyArgs {
            dois: vec![
                "10.5555/first".into(),
                "10.5555/member".into(),
                "10.5555/last".into(),
            ],
            ..Default::default()
        }))
        .await;
    let dois: Vec<_> = output
        .lines()
        .filter_map(|line| line.split_whitespace().nth(1))
        .collect();
    assert_eq!(
        dois,
        ["10.5555/first", "10.5555/member", "10.5555/last"],
        "{output}"
    );
}

#[tokio::test]
async fn lookup_doi_cache_avoids_second_api_post() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/187493a0",
            "title": "Stimulated Optical Radiation in Ruby",
            "authors": [{"family": "Maiman"}],
            "date": {"year": 1960},
            "journal": "Nature",
            "volume": "187",
            "issue": "4736"
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let a = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    let b = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    assert!(a.contains("VALID") && a.contains("Ruby"), "first: {a}");
    assert!(b.contains("VALID") && b.contains("Ruby"), "second: {b}");
    // second must not trigger another POST — enforced by mock expect(1)
}

#[tokio::test]
async fn doi_tools_reject_an_overlong_doi_without_a_request() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;
    let server = Server::new_with_base(mock.uri());
    let doi = format!("https://doi.org/10.1000/{}", "a".repeat(505));
    let bare = crate::collection_entries::compact_tool_doi(&doi);
    assert_eq!(bare.len(), 513);
    let mut answers = Vec::new();
    answers.push(
        server
            .validate_doi(Parameters(DoiArgs {
                doi: doi.clone(),
                claim: BibliographicClaim::default(),
            }))
            .await,
    );
    answers.push(
        server
            .format_citation(Parameters(FormatArgs {
                doi: doi.clone(),
                style: "apa".into(),
                format: "csl".into(),
                locale: "en-US".into(),
            }))
            .await,
    );
    answers.push(
        server
            .group_cite(Parameters(GroupCiteArgs {
                dois: vec![doi.clone()],
                style: "apa".into(),
            }))
            .await,
    );
    answers.push(
        server
            .verify_references(Parameters(VerifyArgs {
                dois: vec![doi.clone()],
                ..Default::default()
            }))
            .await,
    );
    answers.push(
        server
            .generate_citation_keys(Parameters(GenerateCitationKeysArgs {
                dois: vec![doi.clone()],
            }))
            .await,
    );
    answers.push(
        server
            .batch_format(Parameters(BatchArgs {
                citations: vec![doi.clone()],
                style: "apa".into(),
                locale: "en-US".into(),
                use_live_queries: false,
            }))
            .await,
    );
    answers.push(
        server
            .add_to_collection(Parameters(AddToCollectionArgs {
                collection: "Lab".into(),
                query: doi.clone(),
                use_live_queries: false,
            }))
            .await,
    );
    answers.push(
        server
            .check_duplicates(Parameters(CheckDuplicatesArgs {
                collection: "Lab".into(),
                query: doi.clone(),
                use_live_queries: false,
            }))
            .await,
    );
    answers.push(
        server
            .batch_add_to_collection(Parameters(BatchAddArgs {
                collection: "Lab".into(),
                queries: vec![doi.clone()],
                use_live_queries: false,
            }))
            .await,
    );
    answers.push(
        server
            .batch_resolve(Parameters(BatchResolveArgs {
                citations: vec![doi.clone()],
                use_live_queries: false,
            }))
            .await,
    );
    answers.push(
        server
            .save_to_ridley(Parameters(SaveToRidleyArgs {
                library_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
                csl: serde_json::json!({"title": "Paper", "DOI": doi}),
                source_ref: doi.clone(),
                idempotency_key: "ookcite:short".into(),
            }))
            .await,
    );
    answers.push(
        server
            .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
                collection: "Lab".into(),
                entry_id: "entry-1".into(),
                doi: Some(doi),
                ..Default::default()
            }))
            .await,
    );
    assert_eq!(answers.len(), 12, "one assertion per DOI-taking tool");
    for answer in &answers {
        assert!(
            answer.starts_with("CLIENT ERROR") && answer.contains("512"),
            "{answer}"
        );
    }
}

#[tokio::test]
async fn validate_doi_retries_gateway_timeout_before_reporting_timeout() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(
            ResponseTemplate::new(504)
                .insert_header("retry-after", "0")
                .set_body_string("lookup deadline elapsed"),
        )
        .expect(3)
        .mount(&mock)
        .await;

    let output = test_server(&mock.uri())
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/gateway-timeout".into(),
            ..Default::default()
        }))
        .await;

    assert!(
        output.starts_with("TIMEOUT 10.1038/gateway-timeout : 504 Gateway Timeout:"),
        "{output}"
    );
    assert!(output.contains("(Retry-After: 0)"), "{output}");
    assert!(!output.contains("TEMPORARY ERROR"), "{output}");
}

#[tokio::test]
async fn validate_doi_reports_request_timeout_as_timeout() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(
            ResponseTemplate::new(408)
                .insert_header("retry-after", "0")
                .set_body_string("request expired upstream"),
        )
        .expect(1)
        .mount(&mock)
        .await;

    let output = test_server(&mock.uri())
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/request-timeout".into(),
            ..Default::default()
        }))
        .await;

    assert!(
        output.starts_with("TIMEOUT 10.1038/request-timeout : 408 Request Timeout:"),
        "{output}"
    );
    assert!(output.contains("(Retry-After: 0)"), "{output}");
    assert!(!output.starts_with("CLIENT ERROR"), "{output}");
}

/// This line goes to stderr, which on the hosted server is the operator's
/// log. A citation query is submitted text, routinely from a reference
/// list that is still unpublished, and the resolved record carries a
/// title. Neither belongs in a log; the DOI and a size do.
#[test]
fn the_resolver_disagreement_line_keeps_submitted_text_out_of_the_log() {
    let note = resolver_disagreement_note(
        "Smith & Patel, nanoscale thermometry in situ, submitted 2026",
        &serde_json::json!({
            "doi": "10.18653/v1/d19-1261",
            "title": "Nanometre-scale thermometry in a living cell",
        }),
    );
    assert!(note.contains("10.18653/v1/d19-1261"), "{note}");
    assert!(
        !note.contains("nanoscale thermometry"),
        "the query reached the log: {note}"
    );
    assert!(
        !note.contains("Nanometre-scale"),
        "the resolved title reached the log: {note}"
    );
    assert!(
        note.contains("60"),
        "the query size is still reported: {note}"
    );

    let untitled = resolver_disagreement_note("a query", &serde_json::json!({}));
    assert!(untitled.contains("ranked candidates"), "{untitled}");
    assert!(!untitled.contains("a query"), "{untitled}");
}

/// The line the operator actually collects is the `eprintln!`, not the
/// helper above it. Testing the helper alone leaves the call site free to
/// go back to formatting the query, so hold the call sites too: no
/// stderr line in this file may interpolate a submitted query.
#[test]
fn no_stderr_line_in_this_file_interpolates_a_submitted_query() {
    let mut offenders = Vec::new();
    for production in [
        include_str!("../server.rs"),
        include_str!("providers_io.rs"),
        include_str!("probes.rs"),
    ] {
        let mut rest = production;
        while let Some(at) = rest.find("eprintln!") {
            let tail = &rest[at..];
            let end = tail.find(");").map_or(tail.len(), |i| i + 2);
            let call = &tail[..end];
            if call.contains("{q:?}") || call.contains("{q}") || call.contains("{query") {
                offenders.push(call.to_string());
            }
            rest = &tail[end..];
        }
    }
    assert!(
        offenders.is_empty(),
        "a stderr line interpolates a submitted query: {offenders:#?}"
    );
}

/// A tool call only enters HTTP scope when the request's headers reached
/// the handler. If they ever do not, a shared server must still refuse
/// the process key: running that call under the operator's own
/// OOKCITE_API_KEY would read and spend the operator's account for
/// whoever sent the request.
#[tokio::test]
async fn a_shared_http_call_without_headers_does_not_use_the_process_key() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_operator_key");

    let shared = Server::new().with_shared_http(true);
    let seen = shared
        .in_credential_scope(None, async { inbound_auth::api_key() })
        .await;
    assert_eq!(
        seen, None,
        "a shared server ran a headerless call as the operator"
    );

    let caller = shared
        .in_credential_scope(Some(Some("ookc_caller".into())), async {
            inbound_auth::api_key()
        })
        .await;
    assert_eq!(caller.as_deref(), Some("ookc_caller"));

    let stdio = Server::new();
    let own = stdio
        .in_credential_scope(None, async { inbound_auth::api_key() })
        .await;
    assert_eq!(
        own.as_deref(),
        Some("ookc_operator_key"),
        "a single-user server still uses the key it was given"
    );
}

/// The cache is one map for the whole process. Two HTTP requests are two
/// accounts, so a DOI the first one paid for must still cost the second
/// one a metered lookup: the API is where quota is counted, and an answer
/// that never reaches it is a lookup nobody is charged for.
#[tokio::test]
async fn an_http_request_is_not_served_from_another_requests_lookup() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/187493a0",
            "title": "Stimulated Optical Radiation in Ruby",
            "authors": [{"family": "Maiman"}],
            "date": {"year": 1960},
            "journal": "Nature",
            "volume": "187",
            "pages": "493-494"
        })))
        .expect(2)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri());
    let lookup = |key: &'static str| {
        let server = server.clone();
        async move {
            inbound_auth::with_http_bearer(Some(key.into()), async {
                server
                    .validate_doi(Parameters(DoiArgs {
                        doi: "10.1038/187493a0".into(),
                        ..Default::default()
                    }))
                    .await
            })
            .await
        }
    };
    let first = lookup("ookc_tenant_one").await;
    let second = lookup("ookc_tenant_two").await;
    let first_repeat = lookup("ookc_tenant_one").await;
    assert!(first.contains("VALID"), "first: {first}");
    assert!(second.contains("VALID"), "second: {second}");
    assert!(
        first_repeat.contains("VALID"),
        "first_repeat: {first_repeat}"
    );
    // Two POSTs total (one per distinct credential, enforced by mock
    // expect(2)): tenant_two misses tenant_one's slot, while tenant_one's
    // repeat hits its own credential-scoped cache slot.
    assert_eq!(
        server.doi_cache.len_for_test(),
        2,
        "each authenticated HTTP credential gets its own isolated cache slot"
    );
    let anon_scope =
        inbound_auth::with_http_bearer(None, async { inbound_auth::cache_scope_key() }).await;
    assert!(anon_scope.is_none());
}

/// Collection members are still read from OokCite before they are formatted.
#[tokio::test]
async fn batch_format_collection_members_read_ookcite_first() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "lookups_remaining": 0,
            "lookups_limit": 30
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [
                {
                    "id": "doi:10.1038/187493a0",
                    "metadata": {
                        "doi": "10.1038/187493a0",
                        "title": "Stimulated Optical Radiation in Ruby"
                    }
                },
                {
                    "id": "doi:10.1/other",
                    "metadata": {
                        "doi": "10.1/other",
                        "title": "Other Member Paper"
                    }
                }
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/187493a0",
            "title": "Stimulated Optical Radiation in Ruby",
            "authors": [{"family": "Maiman"}]
        })))
        .expect(2)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [
                {"intext_plain": "(Maiman, 1960)", "bib_plain": "Ruby."},
                {"intext_plain": "(Other, 2020)", "bib_plain": "Other."}
            ]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_batch_format_members");
    let s = test_server(&mock.uri());
    let out = s
        .batch_format(Parameters(crate::tool_args::BatchArgs {
            citations: vec!["10.1038/187493a0".into(), "10.1/other".into()],
            style: default_style(),
            locale: "en-US".into(),
            use_live_queries: false,
        }))
        .await;
    assert!(
        !out.contains("REFUSED"),
        "all members + remaining 0 should proceed without metered need: {out}"
    );
    assert!(
        out.contains("Ruby") || out.contains("Maiman") || out.contains("Other"),
        "format should run on synthetic member meta: {out}"
    );
}

#[tokio::test]
async fn verify_references_formats_collection_members_from_publisher_record() {
    let mock = MockServer::start().await;
    let member_doi = "10.5555/member.paper.1";
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "lookups_remaining": 60,
            "lookups_limit": 60
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-member", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-member"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": format!("doi:{member_doi}"),
                "metadata": {"doi": member_doi, "title": "Short collection title"}
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", member_doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    // Corpus miss: the publisher record is the fall-through, not the first read.
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&mock)
        .await;
    // Member formatting falls through to the publisher after the corpus miss.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", member_doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": {
                "type": "journal-article",
                "DOI": member_doi,
                "title": ["The Full Record Title From Crossref"],
                "author": [{"family": "Example", "given": "A."}],
                "container-title": ["Journal of Synthetic Fixtures"],
                "volume": "4",
                "issue": "1",
                "page": "7-21",
                "publisher": "Example Press",
                "issued": {"date-parts": [[2026]]}
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_member_verify");
    let out = test_server(&mock.uri())
        .with_providers(mock.uri())
        .verify_references(Parameters(VerifyArgs {
            dois: vec![member_doi.into()],
            claims: Vec::new(),
        }))
        .await;

    assert!(
        out.starts_with(&format!("VALID {member_doi} : ")),
        "member line still starts with VALID: {out}"
    );
    assert!(
        out.contains("The Full Record Title From Crossref"),
        "title must come from the publisher record, not the collection stub: {out}"
    );
    assert!(
        !out.contains("(in your collection)"),
        "authorless stub must not reach the output: {out}"
    );
    assert!(
        out.contains("[collection]"),
        "member line names the collection: {out}"
    );
    assert!(
        out.contains("Example, A."),
        "member line must carry the authors from the publisher record: {out}"
    );
}

#[tokio::test]
async fn verify_references_prints_degraded_on_a_publisher_failure_for_a_member() {
    let mock = MockServer::start().await;
    let member_doi = "10.5555/member.degraded.1";
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "lookups_remaining": 60,
            "lookups_limit": 60
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-degraded", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-degraded"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": format!("doi:{member_doi}"),
                "metadata": {"doi": member_doi, "title": "Short collection title"}
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", member_doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    // Corpus miss, then the publisher throttles. DataCite is not tried
    // after a 429, since 429 is not a 404.
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", member_doi)))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "30")
                .set_body_string("slow down"),
        )
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_member_degraded");
    let out = test_server(&mock.uri())
        .with_providers(mock.uri())
        .verify_references(Parameters(VerifyArgs {
            dois: vec![member_doi.into()],
            claims: Vec::new(),
        }))
        .await;

    assert!(
        out.starts_with(&format!("DEGRADED {member_doi} : ")),
        "a publisher throttle must not pass as VALID: {out}"
    );
    assert!(!out.contains("VALID"), "{out}");
    assert!(
        out.contains("publisher read failed"),
        "DEGRADED line must name the cause so an agent can retry: {out}"
    );
}

#[tokio::test]
async fn a_member_miss_stays_a_valid_stub_and_not_degraded() {
    let mock = MockServer::start().await;
    let member_doi = "10.5555/member.miss.1";
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "lookups_remaining": 60,
            "lookups_limit": 60
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-miss", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-miss"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": format!("doi:{member_doi}"),
                "metadata": {"doi": member_doi, "title": "Short collection title"}
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", member_doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", member_doi)))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_member_miss");
    let out = test_server(&mock.uri())
        .with_providers(mock.uri())
        .verify_references(Parameters(VerifyArgs {
            dois: vec![member_doi.into()],
            claims: Vec::new(),
        }))
        .await;
    assert!(
        out.starts_with(&format!("VALID {member_doi} : ")),
        "a plain miss stays the collection stub: {out}"
    );
    assert!(!out.contains("DEGRADED"), "{out}");
}

#[test]
fn each_lookup_failure_prefix_marks_a_member_degraded() {
    for reason in [
        "RATE LIMITED 10.5555/member.prefix.1",
        "TIMEOUT 10.5555/member.prefix.1",
        "TEMPORARY ERROR 10.5555/member.prefix.1",
        "UNREACHABLE 10.5555/member.prefix.1",
        "PAYMENT REQUIRED 10.5555/member.prefix.1",
        "ACCESS DENIED 10.5555/member.prefix.1",
        "ERROR 10.5555/member.prefix.1 : boom",
        "UNREGISTERED 10.5555/member.prefix.1",
        "CLIENT ERROR 10.5555/member.prefix.1",
    ] {
        assert!(member_failure_is_degraded(reason), "{reason}");
    }
    assert!(!member_failure_is_degraded(
        "INVALID 10.5555/member.prefix.1 : HTTP 404"
    ));
}

#[tokio::test]
async fn verify_references_reads_ookcite_before_the_publisher_for_a_member() {
    let mock = MockServer::start().await;
    let doi = "10.5555/member.corpus.1";
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "lookups_remaining": 60,
            "lookups_limit": 60
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-corpus", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-corpus"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": format!("doi:{doi}"),
                "metadata": {"doi": doi, "title": "Short collection title"}
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": "Curated OokCite Member Title Alpha",
            "authors": [{"family": "Keeper", "given": "K."}]
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": {
                "DOI": doi,
                "title": ["Completely Different Crossref Member Title"],
                "author": [
                    {"family": "Keeper", "given": "K."},
                    {"family": "Extra", "given": "E."}
                ],
                "type": "journal-article",
                "issued": {"date-parts": [[2026]]}
            }
        })))
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_member_corpus");
    let out = test_server(&mock.uri())
        .with_providers(mock.uri())
        .verify_references(Parameters(VerifyArgs {
            dois: vec![doi.into()],
            claims: Vec::new(),
        }))
        .await;
    assert!(
        out.contains("Curated OokCite Member Title Alpha"),
        "an unclaimed member uses the corpus title: {out}"
    );
    assert!(
        !out.contains("Completely Different Crossref Member Title"),
        "the publisher title must not replace the corpus title: {out}"
    );
    assert!(out.contains("Keeper"), "{out}");
    assert!(!out.contains("Extra"), "{out}");
}

#[tokio::test]
async fn a_corpus_hit_keeps_the_ookcite_title_in_the_summary_and_the_claim() {
    let mock = MockServer::start().await;
    let doi = "10.5555/corpus.first.1";
    let corpus_title = "Curated OokCite Manuscript Title Alpha Beta";
    let crossref_title = "Completely Different Crossref Paper Gamma Delta";
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": corpus_title,
            "authors": [{"family": "Keeper", "given": "K."}],
            "date": {"year": 2024}
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": {
                "DOI": doi,
                "title": [crossref_title],
                "author": [
                    {"family": "Keeper", "given": "K."},
                    {"family": "Extra", "given": "E."}
                ],
                "type": "journal-article",
                "container-title": ["Fixtures Weekly"],
                "issued": {"date-parts": [[2024]]}
            }
        })))
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri()).with_providers(mock.uri());
    let claimed = server
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            claim: BibliographicClaim {
                title: Some(corpus_title.into()),
                authors: Some(vec!["Keeper".into()]),
                ..Default::default()
            },
        }))
        .await;
    assert!(
        claimed.starts_with("VALID\n"),
        "the corpus title is not a mismatch: {claimed}"
    );
    assert!(
        claimed.contains(&format!("Title: {corpus_title}\n")),
        "{claimed}"
    );
    assert!(
        !claimed.contains(&format!("Title: {crossref_title}")),
        "{claimed}"
    );
    assert!(claimed.contains("Authors: Keeper"), "{claimed}");
    assert!(
        !claimed
            .lines()
            .any(|line| line.starts_with("Authors:") && line.contains("Extra")),
        "{claimed}"
    );
    let record = extract_structured(&claimed).expect("record");
    assert_eq!(record["claim_status"], "match");
    assert_ne!(record["confidence"], "low");
    assert_eq!(record["fields"]["title"]["value"], corpus_title);
    assert_eq!(record["fields"]["title"]["provenance"], "ookcite_corpus");
    assert!(record["warnings"]
        .as_array()
        .unwrap()
        .iter()
        .any(|warning| warning["code"] == "corpus_title_disagrees_with_provider"));

    let bib = server
        .format_citation(Parameters(FormatArgs {
            doi: doi.into(),
            style: "apa".into(),
            locale: "en-US".into(),
            format: "bibtex".into(),
        }))
        .await;
    // BibTeX braces an internal capital (`{OokCite}`), so the prose
    // title is not a raw substring. The distinctive words are.
    assert!(bib.contains("Manuscript"), "{bib}");
    assert!(bib.contains("Alpha"), "{bib}");
    assert!(!bib.contains("Gamma"), "{bib}");
    assert!(!bib.contains("Completely"), "{bib}");
    assert!(bib.contains("Keeper"), "{bib}");
    assert!(!bib.contains("Extra"), "{bib}");
}

async fn ookcite_status_does_not_fall_through(status: u16, prefix: &str, kind: &str) {
    let mock = MockServer::start().await;
    let doi = format!("10.5555/nofall.{status}");
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", &doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(status).set_body_string("upstream"))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", &doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": {
                "DOI": doi,
                "title": ["Publisher Title That Must Stay Unread"]
            }
        })))
        .expect(0)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .with_providers(mock.uri())
        .validate_doi(Parameters(DoiArgs {
            doi: doi.clone(),
            ..Default::default()
        }))
        .await;
    assert!(text.starts_with(prefix), "{text}");
    assert!(
        !text.contains("Publisher Title That Must Stay Unread"),
        "{text}"
    );
    let record = extract_structured(&text).expect("error envelope");
    assert_eq!(record["kind"], crate::work_record::WORK_RECORD_KIND);
    assert_eq!(record["source"], "error");
    assert_eq!(record["error"]["kind"], kind);
    let message = record["error"]["message"].as_str().unwrap();
    assert!(!message.contains("OOKCITE_STRUCTURED_JSON"), "{message}");

    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    finish_tool_result(&mut result);
    assert_eq!(result.is_error, Some(true));
    let shown = tool_result_text(&result);
    assert!(!shown.contains("OOKCITE_STRUCTURED_JSON"), "{shown}");
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], crate::work_record::WORK_RECORD_KIND);
    assert_eq!(structured["source"], "error");
    assert_eq!(structured["error"]["kind"], kind);
}

#[tokio::test]
async fn ookcite_429_503_and_401_do_not_fall_through_to_crossref() {
    ookcite_status_does_not_fall_through(429, "RATE LIMITED", "rate_limited").await;
    ookcite_status_does_not_fall_through(503, "TEMPORARY ERROR", "temporary_error").await;
    ookcite_status_does_not_fall_through(401, "ACCESS DENIED", "unauthorized").await;
    ookcite_status_does_not_fall_through(402, "PAYMENT REQUIRED", "plan_required").await;
}

#[tokio::test]
async fn an_unregistered_doi_does_not_fall_through_to_crossref() {
    let mock = MockServer::start().await;
    let doi = "10.5555/unregistered.1";
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 100
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "message": {"title": ["Unread Publisher Title"]}
        })))
        .expect(0)
        .mount(&mock)
        .await;
    let text = test_server(&mock.uri())
        .with_providers(mock.uri())
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            ..Default::default()
        }))
        .await;
    assert!(text.starts_with("UNREGISTERED"), "{text}");
    assert!(!text.contains("Unread Publisher Title"), "{text}");
    let record = extract_structured(&text).unwrap();
    assert_eq!(record["error"]["kind"], "unregistered");
    assert_eq!(record["source"], "error");
}

#[tokio::test]
async fn doctor_report_redacts_userinfo_and_query_from_the_api_override() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "test"
        })))
        .mount(&mock)
        .await;
    let _api = EnvGuard::set(
        "OOKCITE_API",
        "http://alice:hunter2@127.0.0.1:9/api?api_key=secret_query",
    );
    let report = test_server(&mock.uri()).doctor_report().await;
    assert!(
        report.contains("OOKCITE_API override: http://127.0.0.1:9/api"),
        "{report}"
    );
    assert!(!report.contains("hunter2"), "{report}");
    assert!(!report.contains("alice:"), "{report}");
    assert!(!report.contains("secret_query"), "{report}");
    assert!(!report.contains("api_key"), "{report}");
}

/// The request of the write probe: the removal of an entry, with fresh ids.
const WRITE_PROBE_PATH: &str =
    r"^/api/v1/collections/ookcite-doctor-[0-9a-f]{32}/entries/ookcite-doctor-entry-[0-9a-f]{32}$";

/// What the API answers when the caller has no such collection.
fn absent_collection() -> ResponseTemplate {
    ResponseTemplate::new(404).set_body_json(serde_json::json!({
        "type": "about:blank",
        "title": "Not Found",
        "status": 404,
        "detail": "not found",
        "error": "not found",
        "message": "not found"
    }))
}

async fn mount_doctor_reads(mock: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "0.1.1"
        })))
        .mount(mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "username": "ada",
            "plan": "Operator"
        })))
        .mount(mock)
        .await;
}

/// The doctor report of a server that answers the write probe with `answer`.
/// The probe is sent once, and nothing else asks the API to change anything.
async fn doctor_report_for_write_probe(answer: ResponseTemplate) -> String {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_doctor_probe");
    let mock = MockServer::start().await;
    mount_doctor_reads(&mock).await;
    Mock::given(method("DELETE"))
        .and(path_regex(WRITE_PROBE_PATH))
        .respond_with(answer)
        .expect(1)
        .mount(&mock)
        .await;

    let report = test_server(&mock.uri()).doctor_report().await;
    let requests = mock.received_requests().await.expect("recorded");
    let changing: Vec<String> = requests
        .iter()
        .filter(|request| request.method.as_str() != "GET")
        .map(|request| format!("{} {}", request.method, request.url.path()))
        .collect();
    assert_eq!(changing.len(), 1, "{changing:?}");
    assert!(!report.contains("ookc_doctor_probe"), "{report}");
    report
}

#[tokio::test]
async fn doctor_reports_collection_writes_refused_when_the_server_refuses() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_doctor_probe");
    let mock = MockServer::start().await;
    mount_doctor_reads(&mock).await;
    Mock::given(method("DELETE"))
        .and(path_regex(WRITE_PROBE_PATH))
        .and(|request: &wiremock::Request| {
            request.headers.get("if-match").is_none()
                && request.headers.get("if-none-match").is_none()
                && !request.body.windows(12).any(|window| window == b"if-match")
        })
        .respond_with(
            ResponseTemplate::new(400).set_body_string(
                "collection preconditions cannot be used; refusing collection writes",
            ),
        )
        .expect(1)
        .mount(&mock)
        .await;

    let report = test_server(&mock.uri()).doctor_report().await;
    assert!(report.contains("collection writes: refused"), "{report}");
    assert!(
        report.contains("collection preconditions cannot be used"),
        "{report}"
    );
    assert!(!report.contains("mutate tools: allowed"), "{report}");
    assert!(!report.contains("collection writes: allowed"), "{report}");
    assert!(!report.contains("ookc_doctor_probe"), "{report}");
}

#[tokio::test]
async fn doctor_reports_collection_writes_refused_while_the_server_checks_its_store() {
    let held = "collection preconditions have not been checked; refusing this write";
    let report = doctor_report_for_write_probe(ResponseTemplate::new(503).set_body_json(
        serde_json::json!({
            "type": "about:blank",
            "title": "Service Unavailable",
            "status": 503,
            "detail": held,
            "error": held,
            "message": held
        }),
    ))
    .await;
    assert!(report.contains("collection writes: refused"), "{report}");
    assert!(report.contains("503"), "{report}");
    assert!(
        report.contains("mutate tools: refused (server refused collection writes)"),
        "{report}"
    );
    assert!(!report.contains("collection writes: allowed"), "{report}");
}

#[tokio::test]
async fn doctor_reports_collection_writes_refused_when_the_server_cannot_reach_its_store() {
    let unchecked = "collection preconditions could not be checked, refusing this write";
    for status in [400u16, 503] {
        let report = doctor_report_for_write_probe(ResponseTemplate::new(status).set_body_json(
            serde_json::json!({
                "type": "about:blank",
                "status": status,
                "detail": unchecked
            }),
        ))
        .await;
        assert!(report.contains("collection writes: refused"), "{report}");
        assert!(report.contains(&status.to_string()), "{report}");
        assert!(!report.contains("collection writes: allowed"), "{report}");
    }
}

#[tokio::test]
async fn doctor_reports_collection_writes_allowed_only_after_a_write_probe() {
    let report = doctor_report_for_write_probe(absent_collection()).await;
    assert!(report.contains("collection writes: allowed"), "{report}");
    assert!(report.contains("mutate tools: allowed"), "{report}");
    assert!(!report.contains("refused"), "{report}");
}

#[tokio::test]
async fn doctor_reads_a_missing_collection_that_the_server_names() {
    for body in [
        "Collection not found",
        "Collection not found: cite/ada/ookcite-doctor-0.json",
        r#"{"error":"Collection not found"}"#,
    ] {
        let report =
            doctor_report_for_write_probe(ResponseTemplate::new(404).set_body_string(body)).await;
        assert!(
            report.contains("collection writes: allowed"),
            "{body}: {report}"
        );
        assert!(report.contains("mutate tools: allowed"), "{body}: {report}");
    }
}

#[tokio::test]
async fn doctor_does_not_take_a_404_of_another_origin_for_the_answer_of_the_api() {
    for body in [
        "",
        "not found",
        "404 page not found",
        "<html><body><h1>404 Not Found</h1></body></html>",
        r#"{"detail":"no route for this path"}"#,
    ] {
        let report =
            doctor_report_for_write_probe(ResponseTemplate::new(404).set_body_string(body)).await;
        assert!(
            report.contains("collection writes: unchecked"),
            "{body}: {report}"
        );
        assert!(report.contains("404"), "{body}: {report}");
        assert!(
            !report.contains("collection writes: allowed"),
            "{body}: {report}"
        );
        assert!(report.contains("mutate tools: allowed"), "{body}: {report}");
    }
}

#[tokio::test]
async fn doctor_reports_a_fault_of_the_server_as_unchecked() {
    let report = doctor_report_for_write_probe(
        ResponseTemplate::new(500).set_body_string("store unavailable"),
    )
    .await;
    assert!(report.contains("collection writes: unchecked"), "{report}");
    assert!(report.contains("500"), "{report}");
    assert!(report.contains("store unavailable"), "{report}");
    assert!(!report.contains("cleanup"), "{report}");
}

#[tokio::test]
async fn doctor_reports_an_answer_that_is_not_text_without_its_bytes() {
    let mut body = b"Bearer ookc_midprobeleak ".to_vec();
    body.push(0xff);
    let report =
        doctor_report_for_write_probe(ResponseTemplate::new(404).set_body_bytes(body)).await;
    assert!(report.contains("collection writes: unchecked"), "{report}");
    assert!(report.contains("not utf-8"), "{report}");
    assert!(!report.contains("ookc_midprobeleak"), "{report}");
}

#[tokio::test]
async fn doctor_probe_redacts_secrets_in_the_response_summary() {
    let hex = "0123456789abcdef".repeat(2);
    let b64 = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo";
    let bearer = "ookc_supersecretvalue";
    let userinfo = "hunter2";
    let refusal = "collection preconditions cannot be used; refusing collection writes";
    let body = format!(
        "{refusal} {hex} Bearer {bearer} http://alice:{userinfo}@127.0.0.1/x?api_key={bearer} {b64}"
    );
    let report =
        doctor_report_for_write_probe(ResponseTemplate::new(400).set_body_string(body)).await;
    assert!(
        report.contains("collection writes: refused"),
        "missing refused"
    );
    assert!(report.contains("400"), "missing status");
    assert!(
        report.contains(refusal),
        "refusal sentence was not recognisable"
    );
    assert!(!report.contains(&hex), "hex leaked");
    assert!(!report.contains(bearer), "bearer leaked");
    assert!(!report.contains(userinfo), "userinfo leaked");
    assert!(!report.contains("api_key"), "query key leaked");
    assert!(!report.contains(b64), "base64 leaked");
    assert!(!report.contains("alice:"), "userinfo leaked");
}

#[tokio::test]
async fn doctor_asks_with_fresh_ids_every_time() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_doctor_probe");
    let mock = MockServer::start().await;
    mount_doctor_reads(&mock).await;
    Mock::given(method("DELETE"))
        .and(path_regex(WRITE_PROBE_PATH))
        .respond_with(absent_collection())
        .expect(2)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri());
    server.doctor_report().await;
    server.doctor_report().await;
    let requests = mock.received_requests().await.expect("recorded");
    let asked: Vec<&str> = requests
        .iter()
        .filter(|request| request.method.as_str() == "DELETE")
        .map(|request| request.url.path())
        .collect();
    assert_eq!(asked.len(), 2, "{asked:?}");
    assert_ne!(asked[0], asked[1]);
}

#[tokio::test]
async fn imported_paper_entries_export_byte_for_byte() {
    let source = include_str!("../../tests/fixtures/readcon-paper-entries.bib");
    let exported = import_and_export("readcon-paper", source).await;
    assert_eq!(exported, source, "{exported}");
}

#[tokio::test]
async fn imported_staged_bibliography_exports_byte_for_byte() {
    let source = include_str!("../../tests/fixtures/readcon-import-staged.bib");
    let exported = import_and_export("readcon-staged", source).await;
    assert_eq!(exported, source, "{exported}");
}

#[tokio::test]
async fn usage_transport_error_does_not_print_the_request_url_secret() {
    let server =
        test_server("http://alice:hunter2@127.0.0.1:1/root?api_key=secret_query#fragsecret");
    let text = server.usage(Parameters(UsageArgs {})).await;
    assert!(!text.contains("hunter2"), "{text}");
    assert!(!text.contains("alice"), "{text}");
    assert!(!text.contains("secret_query"), "{text}");
    assert!(!text.contains("api_key"), "{text}");
    assert!(!text.contains("fragsecret"), "{text}");
}

#[tokio::test]
async fn batch_format_keeps_mixed_member_and_lookup_entries_in_input_order() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "lookups_remaining": 10,
            "lookups_limit": 60
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": "doi:10.1/member",
                "metadata": {"doi": "10.1/member", "title": "Member paper"}
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains("10.1/live"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1/live",
            "title": "Live paper"
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .and(body_json(serde_json::json!({
            "entries": [
                {"doi": "10.1/live", "title": "Live paper", "entry_type": "Article"},
                {
                    "doi": "10.1/member",
                    "title": "Member paper",
                    "entry_type": "Article",
                    "authors": []
                }
            ],
            "style": "apa",
            "locale": "en-US"
        })))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [
                {"intext_plain": "[1]", "bib_plain": "Live paper."},
                {"intext_plain": "[2]", "bib_plain": "Member paper."}
            ]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_batch_format_order");
    let result = test_server(&mock.uri())
        .batch_format(Parameters(crate::tool_args::BatchArgs {
            citations: vec!["10.1/live".into(), "10.1/member".into()],
            style: default_style(),
            locale: "en-US".into(),
            use_live_queries: false,
        }))
        .await;
    assert!(
        result.starts_with("[1] Live paper.\n[2] Member paper."),
        "{result}"
    );
}

#[test]
fn test_endpoint_url_construction() {
    let u = endpoints::LOOKUP_DOI.url("https://example.com", &[]);
    assert_eq!(u, "https://example.com/api/v1/lookup/doi");
}

#[test]
fn test_endpoint_url_with_path_params() {
    let u = endpoints::COLLECTION_ENTRIES_ADD.url("https://example.com", &[("id", "abc-123")]);
    assert_eq!(u, "https://example.com/api/v1/collections/abc-123/entries");
}

#[test]
fn version_output_includes_current_version() {
    assert_eq!(
        version_output(),
        format!("ookcite-mcp {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn get_info_instructions_cover_batch_and_destructive_guidance() {
    let info = Server::new().get_info();
    let instr = info.instructions.expect("server instructions set");
    assert!(instr.contains("METADATA"), "scope must be stated");
    assert!(
        instr.contains("does NOT fetch PDFs"),
        "the boundary a client cannot infer from the tool list must be stated"
    );
    assert!(
        instr.contains("batch") && instr.contains("verify_references"),
        "batch preference must survive, named concretely"
    );
    assert!(
        instr.contains("destructive"),
        "destructive-tool caution must survive"
    );
    assert_eq!(info.server_info.name, "ookcite-mcp");
    assert_eq!(info.protocol_version.as_str(), "2026-07-28");
    assert!(info.capabilities.tools.is_some());
    assert!(info.capabilities.resources.is_some());
    assert!(info.capabilities.prompts.is_some());
    // Static resources/prompts do not emit change notifications or subscriptions.
    assert_eq!(
        info.capabilities
            .resources
            .as_ref()
            .and_then(|r| r.subscribe),
        None
    );
    assert_eq!(
        info.capabilities
            .resources
            .as_ref()
            .and_then(|r| r.list_changed),
        None
    );
    assert_eq!(
        info.capabilities
            .prompts
            .as_ref()
            .and_then(|p| p.list_changed),
        None
    );
}

#[test]
fn static_resources_cover_guides_and_citation_metadata() {
    let listed = resources::list_resources();
    let uris: Vec<&str> = listed.iter().map(|r| r.uri.as_str()).collect();
    assert_eq!(
        uris,
        vec![
            resources::GUIDE_URI,
            resources::BADGES_URI,
            resources::CITATION_CFF_URI,
            resources::CODEMETA_URI,
        ]
    );

    for resource in &listed {
        let contents = resources::read_resource(&resource.uri).expect("known URI reads");
        match contents {
            ResourceContents::TextResourceContents {
                uri,
                mime_type,
                text,
                ..
            } => {
                assert_eq!(uri, resource.uri);
                assert_eq!(mime_type, resource.mime_type);
                assert_eq!(resource.size, Some(text.len() as u64));
                assert!(!text.is_empty());
            }
            other => panic!("expected text resource contents, got {other:?}"),
        }
    }

    let cff = resources::read_resource(resources::CITATION_CFF_URI).unwrap();
    if let ResourceContents::TextResourceContents { text, .. } = cff {
        assert!(text.contains("cff-version: 1.2.0"));
        assert!(text.contains("0000-0002-2393-8056"));
    }

    let codemeta = resources::read_resource(resources::CODEMETA_URI).unwrap();
    if let ResourceContents::TextResourceContents { text, .. } = codemeta {
        let parsed: serde_json::Value =
            serde_json::from_str(&text).expect("codemeta.json must be valid JSON");
        assert_eq!(parsed["@context"], "https://w3id.org/codemeta/3.0");
        assert_eq!(parsed["@type"], "SoftwareSourceCode");
        assert_eq!(parsed["name"], "ookcite-mcp");
    }

    let badges = resources::read_resource(resources::BADGES_URI).unwrap();
    if let ResourceContents::TextResourceContents { text, .. } = badges {
        assert!(text.contains("ookcite-badge-light.svg"));
        assert!(text.contains("ookcite-shield-light.svg"));
        assert!(text.contains("ookcite-styles-shield.svg"));
        assert!(text.contains("badge-endpoint.json"));
    }

    let err = resources::read_resource("ookcite://unknown/uri").unwrap_err();
    assert_eq!(err.code, ErrorCode::RESOURCE_NOT_FOUND);
}

#[test]
fn static_prompt_generates_verified_citation_and_badge_checklist() {
    let prompts = resources::list_prompts();
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].name, resources::CITE_AND_BADGE_PROMPT);

    let default_prompt =
        resources::get_prompt(resources::CITE_AND_BADGE_PROMPT, None).expect("default args work");
    assert_eq!(default_prompt.messages.len(), 1);
    let default_json = serde_json::to_string(&default_prompt.messages[0]).unwrap();
    assert!(default_json.contains("audit_bibliography"));
    assert!(default_json.contains("https://ookcite.turtletech.us/ookcite-badge-light.svg"));
    assert!(default_json.contains("CSL style `apa`"));

    let mut args = JsonObject::new();
    args.insert("project_name".into(), serde_json::json!("capnp-fortran"));
    args.insert("share_token".into(), serde_json::json!("abc_123-XYZ"));
    args.insert("style".into(), serde_json::json!("ieee"));
    let custom = resources::get_prompt(resources::CITE_AND_BADGE_PROMPT, Some(&args))
        .expect("custom args work");
    let custom_json = serde_json::to_string(&custom.messages[0]).unwrap();
    assert!(custom_json.contains("capnp-fortran"));
    assert!(custom_json.contains("https://ookcite.turtletech.us/s/abc_123-XYZ"));
    assert!(custom_json.contains("CSL style `ieee`"));

    let mut bad_token = JsonObject::new();
    bad_token.insert("share_token".into(), serde_json::json!("../evil"));
    assert_eq!(
        resources::get_prompt(resources::CITE_AND_BADGE_PROMPT, Some(&bad_token))
            .unwrap_err()
            .code,
        ErrorCode::INVALID_PARAMS
    );

    assert_eq!(
        resources::get_prompt("unknown_prompt", None)
            .unwrap_err()
            .code,
        ErrorCode::INVALID_PARAMS
    );
}

/// The instructions field rides in every request. Enumerating each tool's
/// trigger there duplicates the tool list the client already has, so the
/// triggers live in the tools' own descriptions instead; this guards the
/// enumeration from creeping back one line at a time.
#[test]
fn get_info_instructions_do_not_reenumerate_the_tool_list() {
    let info = Server::new().get_info();
    let instr = info.instructions.expect("server instructions set");
    for phrase in [
        "use validate_doi",
        "use lookup_isbn",
        "use reverse_lookup",
        "use delete_collection",
        "use share_collection",
        "use expand_journal",
    ] {
        assert!(
            !instr.contains(phrase),
            "instructions re-enumerate the tool list ({phrase}); \
             put the trigger in that tool's own description instead"
        );
    }
    assert!(
        instr.len() < 1500,
        "instructions grew to {} chars; it is paid on every request",
        instr.len()
    );
}

#[test]
fn test_default_style() {
    assert_eq!(default_style(), "apa");
}

#[test]
fn test_default_bibtex() {
    assert_eq!(default_bibtex(), "bibtex");
}

#[tokio::test]
async fn test_error_detail_json_message() {
    let resp = http::Response::builder()
        .status(403)
        .header("content-type", "application/json")
        .body(r#"{"error":"plan_required","message":"This feature requires academic plan."}"#)
        .unwrap();
    let resp = reqwest::Response::from(resp);
    let detail = error_detail(resp).await;
    assert_eq!(
        detail,
        "403 Forbidden: This feature requires academic plan."
    );
}

#[tokio::test]
async fn test_error_detail_plain_text() {
    let resp = http::Response::builder()
        .status(429)
        .body("Rate limited")
        .unwrap();
    let resp = reqwest::Response::from(resp);
    let detail = error_detail(resp).await;
    assert_eq!(detail, "429 Too Many Requests: Rate limited");
}

#[tokio::test]
async fn test_error_detail_empty_body() {
    let resp = http::Response::builder().status(500).body("").unwrap();
    let resp = reqwest::Response::from(resp);
    let detail = error_detail(resp).await;
    assert_eq!(detail, "500 Internal Server Error");
}

#[tokio::test]
async fn test_error_detail_long_body_truncated() {
    let long = "x".repeat(200);
    let resp = http::Response::builder().status(502).body(long).unwrap();
    let resp = reqwest::Response::from(resp);
    let detail = error_detail(resp).await;
    assert!(detail.starts_with("502 Bad Gateway: "));
    assert!(detail.len() < 160);
}

#[test]
fn test_args_doi() {
    let args: DoiArgs = serde_json::from_str(r#"{"doi": "10.1038/187493a0"}"#).unwrap();
    assert_eq!(args.doi, "10.1038/187493a0");
}

#[test]
fn test_args_format_default_style() {
    let args: FormatArgs = serde_json::from_str(r#"{"doi": "10.1038/187493a0"}"#).unwrap();
    assert_eq!(args.style, "apa");
}

#[test]
fn test_args_format_custom_style() {
    let args: FormatArgs =
        serde_json::from_str(r#"{"doi": "10.1038/187493a0", "style": "ieee"}"#).unwrap();
    assert_eq!(args.style, "ieee");
}

#[test]
fn test_args_import_default_format() {
    let args: ImportBibliographyArgs =
        serde_json::from_str(r#"{"collection": "test", "content": "@article{...}"}"#).unwrap();
    assert_eq!(args.format, "auto");
    assert_eq!(args.collection.as_deref(), Some("test"));
}

#[test]
fn test_args_import_plaintext_omits_collection() {
    let args: ImportBibliographyArgs = serde_json::from_str(
        r#"{"content": "1. Maiman Nature 1960\n2. Einstein 1905", "format": "plaintext"}"#,
    )
    .unwrap();
    assert!(args.collection.is_none());
    assert_eq!(args.format, "plaintext");
}

#[test]
fn test_args_import_ris() {
    let args: ImportBibliographyArgs =
        serde_json::from_str(r#"{"collection": "test", "content": "TY - JOUR", "format": "ris"}"#)
            .unwrap();
    assert_eq!(args.format, "ris");
}

#[test]
fn test_args_export_defaults_to_bib() {
    let args: ExportCollectionArgs = serde_json::from_str(r#"{"collection": "lab"}"#).unwrap();
    assert_eq!(args.format, "bib");
    assert_eq!(args.style, "apa");
    assert_eq!(args.software_entry, "software");
    assert!(!args.enrich);
}

#[test]
fn test_args_batch_add() {
    let args: BatchAddArgs = serde_json::from_str(
        r#"{"collection": "refs", "queries": ["10.1038/187493a0", "Einstein 1905"]}"#,
    )
    .unwrap();
    assert_eq!(args.queries.len(), 2);
}

#[test]
fn test_args_update_collection_optional() {
    let args: UpdateCollectionArgs = serde_json::from_str(r#"{"collection": "refs"}"#).unwrap();
    assert!(args.name.is_none());
    assert!(args.description.is_none());
    assert!(args.default_style.is_none());
}

#[test]
fn test_args_merge() {
    let args: MergeCollectionsArgs =
        serde_json::from_str(r#"{"collections": ["a", "b", "c"]}"#).unwrap();
    assert_eq!(args.collections.len(), 3);
}

#[test]
fn test_args_batch_move() {
    let args: BatchMoveArgs =
        serde_json::from_str(r#"{"source": "a", "target": "b", "entry_ids": ["e1", "e2"]}"#)
            .unwrap();
    assert_eq!(args.source, "a");
    assert_eq!(args.entry_ids.len(), 2);
}

// --- Wiremock integration tests ---

use rmcp::handler::server::wrapper::Parameters;
use wiremock::matchers::{body_json, body_string_contains, method, path, path_regex};
use wiremock::{Mock, MockServer, ResponseTemplate};

fn test_server(base: &str) -> Server {
    Server::new_with_base(base.to_string())
}

#[tokio::test]
async fn save_to_ridley_posts_csl_without_a_user_id() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/ridley/libraries/01ARZ3NDEKTSV4RRFFQ69G5FAV/inbox",
        ))
        .and(body_string_contains(r#""source_ref":"10.1000/abc""#))
        .and(body_string_contains(r#""idempotency_key":"ookcite:once""#))
        .and(|request: &wiremock::Request| {
            let body = String::from_utf8_lossy(&request.body);
            !body.contains("user_id") && !body.contains("key_b64")
        })
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": "01BX5ZZKBKACTAV9WEVGEMMVRZ",
            "status": "pending"
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri());
    let text = server
        .save_to_ridley(Parameters(SaveToRidleyArgs {
            library_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
            csl: serde_json::json!({
                "type": "article-journal",
                "title": "A paper",
                "DOI": "10.1000/abc"
            }),
            source_ref: "10.1000/abc".into(),
            idempotency_key: "ookcite:once".into(),
        }))
        .await;
    assert!(text.contains("Queued for Ridley"), "{text}");
    assert!(text.contains("pending"), "{text}");
}

#[tokio::test]
async fn save_to_ridley_uses_the_shared_unavailable_inbox_error() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/ridley/libraries/01ARZ3NDEKTSV4RRFFQ69G5FAV/inbox",
        ))
        .respond_with(
            ResponseTemplate::new(404).set_body_json(serde_json::json!({ "error": "not_found" })),
        )
        .expect(1)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .save_to_ridley(Parameters(SaveToRidleyArgs {
            library_id: "01ARZ3NDEKTSV4RRFFQ69G5FAV".into(),
            csl: serde_json::json!({ "type": "article-journal", "title": "A paper" }),
            source_ref: "10.1000/abc".into(),
            idempotency_key: "ookcite:missing".into(),
        }))
        .await;
    assert_eq!(text, crate::ridley_library::SAVE_INBOX_UNAVAILABLE);

    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    promote_upstream_failure(&mut result);
    assert_eq!(result.is_error, Some(true));
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], "ridley_save_inbox_unavailable");
    assert_eq!(structured["http_status"], 404);
}

#[tokio::test]
async fn debug_resolve_sends_tagged_text_input() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve/debug"))
        .and(body_string_contains(r#""kind":"text""#))
        .and(body_string_contains(r#""text":"Amrita Goswami""#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "cleaned_query": "Amrita Goswami",
            "search_query": "Amrita Goswami",
            "weight_source": "built_in",
            "final_response": {
                "paper": {
                    "title": "Universal Nucleation Behavior of Sheared Systems",
                    "doi": "10.1103/physrevlett.126.195702"
                }
            },
            "backends": []
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .debug_resolve(Parameters(DebugResolveArgs {
            text: "Amrita Goswami".into(),
        }))
        .await;

    assert!(
        result.contains("DOI: 10.1103/physrevlett.126.195702"),
        "unexpected debug response: {result}"
    );
}

#[tokio::test]
async fn debug_resolve_formats_final_candidate_list() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve/debug"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "cleaned_query": "Amrita Goswami",
            "search_query": "Amrita Goswami",
            "weight_source": "file:/data/resolver-weights.json",
            "final_response": {
                "match_type": "candidate_list",
                "verification": {
                    "status": "ambiguous",
                    "confidence": 0.7025
                },
                "candidates": [{
                    "metadata": {
                        "title": "Universal Nucleation Behavior of Sheared Systems",
                        "doi": "10.1103/physrevlett.126.195702",
                        "date": {"year": 2021},
                        "journal": "Physical Review Letters"
                    },
                    "score": 55.18
                }]
            },
            "backends": []
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .debug_resolve(Parameters(DebugResolveArgs {
            text: "Amrita Goswami".into(),
        }))
        .await;

    assert!(
        result.contains("Universal Nucleation Behavior of Sheared Systems"),
        "unexpected debug response: {result}"
    );
    assert!(
        result.contains("doi:10.1103/physrevlett.126.195702"),
        "unexpected debug response: {result}"
    );
    assert!(
        result.contains("score:55.18"),
        "unexpected debug response: {result}"
    );
    assert!(
        result.contains("Verification: ambiguous"),
        "unexpected debug response: {result}"
    );
    assert!(
        !result.contains("No match found"),
        "unexpected debug response: {result}"
    );
}

#[tokio::test]
async fn test_validate_doi_success() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/187493a0",
            "title": "Stimulated Optical Radiation in Ruby",
            "authors": [{"family": "Maiman", "given": "T. H."}],
            "date": {"year": 1960},
            "journal": "Nature",
            "volume": "187",
            "issue": "4736"
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    assert!(result.starts_with("VALID"));
    assert!(result.contains("Stimulated Optical Radiation in Ruby"));
    assert!(result.contains("Maiman"));
}

#[tokio::test]
async fn validate_doi_embeds_a_structured_record_with_per_field_provenance() {
    let mock = MockServer::start().await;
    let doi = "10.5555/structured.corpus.1";
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    // Corpus has part of the record (title, authors, year, doi).
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": "A paper the corpus knows",
            "authors": [{"family": "Example", "given": "A."}],
            "date": {"year": 2026}
        })))
        .expect(1)
        .mount(&mock)
        .await;
    // Crossref adds volume, pages, journal, publisher, URL, and type.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": {
                "type": "journal-article",
                "DOI": doi,
                "title": ["A paper the corpus knows"],
                "container-title": ["Journal of Synthetic Fixtures"],
                "author": [{
                    "family": "Example",
                    "given": "A.",
                    "ORCID": "https://orcid.org/0000-0001-0000-0000"
                }],
                "volume": "7",
                "page": "1-10",
                "publisher": "Example Press",
                "URL": "https://doi.org/10.5555/structured.corpus.1",
                "issued": {"date-parts": [[2026]]}
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri()).with_providers(mock.uri());
    let text = server
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            ..Default::default()
        }))
        .await;

    // The marker is still in the raw string the handler returned: it
    // is promote_structured_marker in call_tool that strips it. Here
    // we parse it directly.
    let begin = crate::work_record::STRUCTURED_MARKER_BEGIN;
    let end = crate::work_record::STRUCTURED_MARKER_END;
    let start = text
        .find(begin)
        .unwrap_or_else(|| panic!("no begin marker: {text}"));
    let after_begin = start + begin.len();
    let end_offset = text[after_begin..]
        .find(end)
        .unwrap_or_else(|| panic!("no end marker: {text}"));
    let json_slice = text[after_begin..after_begin + end_offset].trim();
    let record: serde_json::Value = serde_json::from_str(json_slice).expect("record is valid JSON");

    assert_eq!(record["kind"], crate::work_record::WORK_RECORD_KIND);
    assert_eq!(record["doi"], doi);
    assert_eq!(record["source"], "ookcite_corpus");
    assert_eq!(record["confidence"], "high");
    assert_eq!(record["from_cache"], false);
    assert!(record["summary"]
        .as_str()
        .unwrap_or("")
        .starts_with("VALID\n"));
    // Title and authors are in both the corpus and the provider, so the
    // provenance tag names both.
    assert_eq!(
        record["fields"]["title"]["provenance"],
        "ookcite_corpus+crossref"
    );
    assert_eq!(
        record["fields"]["authors"]["provenance"],
        "ookcite_corpus+crossref"
    );
    // Volume, pages, publisher only came from Crossref.
    assert_eq!(record["fields"]["volume"]["provenance"], "crossref");
    assert_eq!(record["fields"]["pages"]["provenance"], "crossref");
    assert_eq!(record["fields"]["publisher"]["provenance"], "crossref");
    assert_eq!(record["fields"]["volume"]["value"], "7");
    // The summary is also carried next to the record so a client can
    // read the prose head without parsing content[0].
    assert!(
        record["summary"]
            .as_str()
            .unwrap_or("")
            .contains("Metadata: live"),
        "{record:#}"
    );
}

#[tokio::test]
async fn validate_doi_not_in_corpus_tags_fields_with_the_publisher() {
    let mock = MockServer::start().await;
    let doi = "10.5555/structured.publisher.1";
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": {
                "type": "journal-article",
                "DOI": doi,
                "title": ["Only at the publisher"],
                "container-title": ["Journal of Synthetic Fixtures"],
                "author": [{"family": "Jones", "given": "B."}],
                "publisher": "Example Press",
                "issued": {"date-parts": [[2026]]}
            }
        })))
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri()).with_providers(mock.uri());
    let text = server
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            ..Default::default()
        }))
        .await;

    let begin = crate::work_record::STRUCTURED_MARKER_BEGIN;
    let end = crate::work_record::STRUCTURED_MARKER_END;
    let start = text.find(begin).unwrap();
    let after = start + begin.len();
    let end_offset = text[after..].find(end).unwrap();
    let record: serde_json::Value =
        serde_json::from_str(text[after..after + end_offset].trim()).unwrap();

    assert_eq!(record["source"], "not_in_corpus");
    assert_eq!(record["fields"]["title"]["provenance"], "crossref");
    assert_eq!(record["fields"]["publisher"]["provenance"], "crossref");
    assert_eq!(record["fields"]["year"]["provenance"], "crossref");
    assert_eq!(record["fields"]["title"]["value"], "Only at the publisher");
}

fn extract_structured(text: &str) -> Option<serde_json::Value> {
    let begin = crate::work_record::STRUCTURED_MARKER_BEGIN;
    let end = crate::work_record::STRUCTURED_MARKER_END;
    let start = text.find(begin)?;
    let after_begin = start + begin.len();
    let end_offset = text[after_begin..].find(end)?;
    serde_json::from_str(text[after_begin..after_begin + end_offset].trim()).ok()
}

#[test]
fn validate_doi_tool_listing_advertises_the_work_record_output_schema() {
    // An agent that wants the structured record without parsing
    // the summary prose needs to find the schema on the tool
    // listing. If the tool macro stops carrying it, downstream
    // generators fall back to "unknown output shape".
    let server = Server::new();
    let tools = server.tool_router.list_all();
    let validate = tools
        .iter()
        .find(|tool| tool.name.as_ref() == "validate_doi")
        .expect("validate_doi is listed");
    let schema = validate
        .output_schema
        .as_ref()
        .expect("validate_doi must advertise an output schema");
    let kind = schema
        .get("properties")
        .and_then(|value| value.get("kind"))
        .and_then(|value| value.get("const"))
        .and_then(|value| value.as_str());
    assert_eq!(kind, Some(crate::work_record::WORK_RECORD_KIND));
}

#[tokio::test]
async fn validate_doi_cache_hit_keeps_provider_and_corpus_provenance_tags() {
    // The first call retrieves the corpus row and overlays the
    // Crossref record; the overlay is kept in the cache. The
    // second call must rebuild the structured record from the
    // cached pre-merge row and cached provider record, so the
    // field provenance ("ookcite_corpus+crossref", "crossref")
    // and author ORCIDs are the same across the two calls.
    let mock = MockServer::start().await;
    let doi = "10.5555/cache.provenance.1";
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": "A cached paper",
            "authors": [{"family": "Keeper", "given": "K."}],
            "date": {"year": 2026}
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": {
                "DOI": doi,
                "title": ["A cached paper"],
                "author": [{
                    "family": "Keeper", "given": "K.",
                    "ORCID": "https://orcid.org/0000-0003-5555-0002"
                }],
                "container-title": ["Fixtures Weekly"],
                "issued": {"date-parts": [[2026]]},
                "type": "journal-article"
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri()).with_providers(mock.uri());

    let first = server
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            ..Default::default()
        }))
        .await;
    let first_record = extract_structured(&first).expect("first call has a record");
    assert_eq!(
        first_record["fields"]["title"]["provenance"],
        "ookcite_corpus+crossref"
    );
    let first_orcid = first_record["authors"][0]["orcid"].as_str().unwrap();
    assert_eq!(first_orcid, "https://orcid.org/0000-0003-5555-0002");

    let second = server
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            ..Default::default()
        }))
        .await;
    assert!(
        second.contains("Metadata: cached"),
        "second call must be a cache hit: {second}"
    );
    let second_record = extract_structured(&second).expect("cache hit has a record");
    assert_eq!(
        second_record["fields"]["title"]["provenance"], "ookcite_corpus+crossref",
        "cache hit must keep the provider+corpus provenance: {second}"
    );
    assert_eq!(
        second_record["authors"][0]["orcid"].as_str(),
        Some("https://orcid.org/0000-0003-5555-0002"),
        "cache hit must keep the ORCID picked up from the provider: {second}"
    );
}

#[tokio::test]
async fn validate_doi_names_a_retraction_live_and_from_the_cache() {
    let mock = MockServer::start().await;
    let doi = "10.5555/article.retracted";
    mount_registered(&mock, doi).await;
    mount_doi_lookup(&mock, doi, "A result that did not hold", 2014).await;
    let mut record = crossref_article(
        doi,
        "A result that did not hold",
        "Smith",
        2014,
        "Journal of Examples",
    );
    record["updated-by"] = serde_json::json!([{
        "DOI": "10.5555/notice",
        "type": "retraction",
        "source": "publisher",
        "updated": {"date-parts": [[2014, 7, 2]]}
    }]);
    mount_crossref(&mock, doi, record).await;

    let server = test_server(&mock.uri()).with_providers(mock.uri());
    for source in ["live", "cached"] {
        let answer = server
            .validate_doi(Parameters(DoiArgs {
                doi: doi.into(),
                ..Default::default()
            }))
            .await;
        assert!(answer.starts_with("VALID\nDOI: "), "{answer}");
        assert!(
            answer.contains(&format!(
                "\nNotice: retracted by doi:10.5555/notice on 2014-07-02 [source: crossref]\n\
                 Metadata: {source} "
            )),
            "{answer}"
        );
        let structured = extract_structured(&answer).expect("the answer has a record");
        let notices = &structured["fields"]["retraction"]["value"];
        assert_eq!(notices["updated_by"][0]["DOI"], "10.5555/notice");
        assert!(notices.get("update_to").is_none(), "{notices}");
    }
}

#[tokio::test]
async fn validate_doi_reports_live_then_cached_metadata_age() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/187493a0",
            "title": "Stimulated Optical Radiation in Ruby"
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri());
    let first = server
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    assert!(
        first.contains("Metadata: live (retrieved ")
            && first.contains("s ago) from ookcite corpus"),
        "{first}"
    );

    let second = server
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    assert!(
        second.contains("Metadata: cached (retrieved ")
            && second.contains("s ago) from ookcite corpus"),
        "{second}"
    );
    assert!(
        !second.contains("published"),
        "freshness must not be inferred from bibliographic dates: {second}"
    );
}

#[tokio::test]
async fn test_validate_doi_not_found() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.9999/fake".into(),
            ..Default::default()
        }))
        .await;
    assert!(result.starts_with("INVALID"));
    assert!(!result.contains("CrossRef"));
}

#[tokio::test]
async fn validate_doi_falls_through_to_publisher_when_corpus_has_no_entry() {
    let mock = MockServer::start().await;
    let doi = "10.5555/corpus.gap.1";
    // doi.org says the handle is registered.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .expect(1)
        .mount(&mock)
        .await;
    // OokCite's corpus has no entry for this DOI.
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(404))
        .expect(1)
        .mount(&mock)
        .await;
    // Crossref holds the work.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": {
                "type": "journal-article",
                "DOI": doi,
                "title": ["A publisher-only work the corpus has not ingested"],
                "container-title": ["Journal of Synthetic Fixtures"],
                "author": [{"family": "Example", "given": "A."}],
                "volume": "3",
                "issue": "2",
                "page": "101-110",
                "publisher": "Example Press",
                "URL": "https://doi.org/10.5555/corpus.gap.1",
                "issued": {"date-parts": [[2026]]}
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            ..Default::default()
        }))
        .await;

    assert!(
        result.starts_with("NOT-IN-CORPUS\n"),
        "head must say the corpus has no entry, not INVALID: {result}"
    );
    assert!(!result.contains("INVALID"), "{result}");
    assert!(
        result.contains("A publisher-only work the corpus has not ingested"),
        "{result}"
    );
    assert!(result.contains("Volume: 3"), "{result}");
    assert!(result.contains("Pages: 101-110"), "{result}");
    assert!(
        result.contains("from publisher record (not in OokCite corpus"),
        "freshness line must name the publisher origin: {result}"
    );
}

#[tokio::test]
async fn validate_doi_reports_provider_throttle_rather_than_invalid_on_corpus_miss() {
    let mock = MockServer::start().await;
    let doi = "10.5555/throttle.1";
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "47")
                .set_body_string("slow down"),
        )
        .mount(&mock)
        .await;
    // DataCite is tried only when Crossref says 404.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/dois", doi)))
        .respond_with(ResponseTemplate::new(404))
        .expect(0)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            ..Default::default()
        }))
        .await;

    assert!(
        !result.contains("INVALID"),
        "a provider throttle is not an INVALID DOI: {result}"
    );
    assert!(
        !result.contains("NOT-IN-CORPUS"),
        "a throttle is not a corpus-gap verdict: {result}"
    );
    assert!(
        result.contains("RATE LIMITED") || result.contains("429"),
        "throttle must reach the caller: {result}"
    );
}

#[tokio::test]
async fn test_validate_doi_rate_limited() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(429).set_body_string(format!(
            "Daily limit reached ({}/day). Resets in 3h 45m.",
            crate::constants::FREE_DAILY_LOOKUPS
        )))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    assert!(result.starts_with("RATE LIMITED"));
    assert!(result.contains("Daily limit"));
    assert!(!result.contains("not found"));
}

#[tokio::test]
async fn test_validate_doi_plan_required() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
            "error": "plan_required",
            "message": "This feature requires an Academic (EUR 4/mo) or Business (EUR 10/mo) plan.",
            "upgrade_url": "https://my.turtletech.us"
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    assert!(result.starts_with("ACCESS DENIED"));
    assert!(result.contains("Academic (EUR 4/mo)"));
    assert!(result.contains("Business (EUR 10/mo)"));
}

#[tokio::test]
async fn test_validate_doi_unauthorized_is_not_reported_as_invalid() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "message": "Authentication required"
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    assert!(result.starts_with("ACCESS DENIED"));
    assert!(!result.contains("hallucination"));
    assert!(!result.contains("INVALID"));
}

#[tokio::test]
async fn test_verify_references_preserves_client_error_status() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(422).set_body_string("malformed doi payload"))
        .expect(1)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test_verify_client_error");
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/187493a0".into()],
            ..Default::default()
        }))
        .await;

    assert!(result.contains("CLIENT ERROR 10.1038/187493a0"));
    assert!(!result.contains("INVALID 10.1038/187493a0"));
}

#[tokio::test]
async fn verify_references_requires_api_key_when_anonymous_without_upstream_requests() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;

    let _env = EnvScope::apply(&[
        ("OOKCITE_API_KEY", None),
        ("OOKCITE_API_KEY_COMMAND", None),
        ("OOKCITE_API_KEY_FILE", None),
        ("OOKCITE_CREDENTIAL_STORE", None),
    ]);
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/187493a0".into(), "10.1038/nature12373".into()],
            ..Default::default()
        }))
        .await;

    assert!(result.starts_with("AUTH REQUIRED:"), "{result}");
    assert!(
        result.contains(ookcite_mcp::pricing_contract::OOKCITE_SIGNUP_URL),
        "{result}"
    );
    assert!(result.contains("validate_doi"), "{result}");
}

#[tokio::test]
async fn test_validate_doi_temporary_upstream_failure() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_string(
                    "Lookup service temporarily unavailable. Please try again shortly.",
                ),
        )
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.1038/187493a0".into(),
            ..Default::default()
        }))
        .await;
    assert!(result.starts_with("TEMPORARY ERROR"));
    assert!(!result.contains("INVALID"));
}

#[test]
fn enhanced_search_refuses_a_malformed_date_before_any_metered_call() {
    assert!(validate_enhanced_date("created_after", &None).is_none());
    assert!(validate_enhanced_date("created_after", &Some("".into())).is_none());
    assert!(validate_enhanced_date("created_after", &Some("2026".into())).is_none());
    assert!(validate_enhanced_date("created_after", &Some("2026-10".into())).is_none());
    assert!(validate_enhanced_date("created_after", &Some("2026-10-05".into())).is_none());
    assert!(
        validate_enhanced_date("created_after", &Some("2026-10-05T12:00:00Z".into())).is_none()
    );
    // Wrong shape.
    assert!(validate_enhanced_date("created_after", &Some("yesterday".into())).is_some());
    assert!(validate_enhanced_date("created_after", &Some("2026/10/05".into())).is_some());
    // Out of range.
    assert!(validate_enhanced_date("created_after", &Some("2026-13-01".into())).is_some());
    assert!(validate_enhanced_date("created_after", &Some("2026-02-32".into())).is_some());
    // Prefix-only year outside the allowed band.
    assert!(validate_enhanced_date("created_after", &Some("0001".into())).is_some());
}

#[test]
fn enhanced_search_refuses_a_date_with_multibyte_characters() {
    // 20 bytes each, as long as an instant, and byte 10 lies inside a character.
    for text in ["2026-10-0\u{00e9}T12:00:00", "123456789\u{1F600}abcdefg"] {
        assert_eq!(text.len(), 20);
        assert!(!text.is_char_boundary(10));
        let message = validate_enhanced_date("created_after", &Some(text.into())).unwrap();
        assert!(
            message.starts_with("CLIENT ERROR: created_after must be YYYY"),
            "{message}"
        );
    }
}

#[test]
fn enhanced_search_refuses_a_doi_prefix_that_is_not_a_prefix() {
    assert!(validate_doi_prefix(&None).is_none());
    assert!(validate_doi_prefix(&Some("".into())).is_none());
    assert!(validate_doi_prefix(&Some("10.1038".into())).is_none());
    assert!(validate_doi_prefix(&Some("10.1038/".into())).is_none());
    assert!(validate_doi_prefix(&Some("10.1234.5".into())).is_none());
    assert!(validate_doi_prefix(&Some("nature".into())).is_some());
    assert!(validate_doi_prefix(&Some("10/1038".into())).is_some());
    assert!(validate_doi_prefix(&Some("10.1038/journal".into())).is_some());
}

#[tokio::test]
async fn enhanced_search_passes_the_new_filters_and_sort_as_query_parameters() {
    use wiremock::matchers::query_param;
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search/enhanced"))
        .and(query_param("q", "*"))
        .and(query_param("limit", "10"))
        .and(query_param("offset", "0"))
        .and(query_param("created_after", "2026-10-01"))
        .and(query_param("published_after", "2026-09-15"))
        .and(query_param("container", "Nature"))
        .and(query_param("doi_prefix", "10.1038"))
        .and(query_param("sort", "date"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "total": 2,
            "offset": 0,
            "matches": [
                {
                    "score": 42.0,
                    "metadata": {
                        "title": "A newer Nature paper",
                        "doi": "10.5555/nature.new.1",
                        "journal": "Nature",
                        "date": {"year": 2026}
                    }
                }
            ]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .enhanced_search(Parameters(crate::tool_args::EnhancedSearchArgs {
            q: "*".into(),
            limit: 10,
            offset: 0,
            include_authors: false,
            include_categories: false,
            include_citation_stats: false,
            created_after: Some("2026-10-01".into()),
            published_after: Some("2026-09-15".into()),
            container: Some("Nature".into()),
            doi_prefix: Some("10.1038/".into()),
            sort: Some("date".into()),
        }))
        .await;

    assert!(text.contains("A newer Nature paper"), "{text}");
    assert!(text.contains("doi:10.5555/nature.new.1"), "{text}");
}

#[tokio::test]
async fn enhanced_search_omits_empty_filters_and_normalises_sort() {
    use wiremock::matchers::query_param;
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search/enhanced"))
        .and(query_param("q", "neb"))
        .and(query_param("limit", "20"))
        .and(|request: &wiremock::Request| {
            let pairs: Vec<_> = request.url.query_pairs().collect();
            // No sort parameter is sent for "relevance" and no empty
            // filters creep through.
            !pairs.iter().any(|(key, value)| {
                (key == "created_after" && value.is_empty())
                    || (key == "published_after" && value.is_empty())
                    || (key == "container" && value.is_empty())
                    || (key == "doi_prefix" && value.is_empty())
                    || key == "sort"
            })
        })
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "total": 0, "offset": 0, "matches": []
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .enhanced_search(Parameters(crate::tool_args::EnhancedSearchArgs {
            q: "neb".into(),
            limit: 20,
            offset: 0,
            include_authors: false,
            include_categories: false,
            include_citation_stats: false,
            created_after: Some("   ".into()),
            published_after: None,
            container: Some(String::new()),
            doi_prefix: None,
            sort: Some("relevance".into()),
        }))
        .await;

    assert!(text.contains("No matches"), "{text}");
}

#[tokio::test]
async fn enhanced_search_refuses_an_unknown_sort_before_making_a_request() {
    let mock = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .enhanced_search(Parameters(crate::tool_args::EnhancedSearchArgs {
            q: "topic".into(),
            limit: 20,
            offset: 0,
            include_authors: false,
            include_categories: false,
            include_citation_stats: false,
            created_after: None,
            published_after: None,
            container: None,
            doi_prefix: None,
            sort: Some("popularity".into()),
        }))
        .await;

    assert!(text.starts_with("CLIENT ERROR:"), "{text}");
    assert!(text.contains("\"popularity\""), "{text}");
}

#[tokio::test]
async fn enhanced_search_401_explains_key_rotation_and_anonymous_fallback() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/search/enhanced"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": "API key revoked. Create a new key on the dashboard."
        })))
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .enhanced_search(Parameters(crate::tool_args::EnhancedSearchArgs {
            q: "rgsafemath".into(),
            limit: 10,
            offset: 0,
            include_authors: false,
            include_categories: false,
            include_citation_stats: false,
            created_after: None,
            published_after: None,
            container: None,
            doi_prefix: None,
            sort: None,
        }))
        .await;

    assert!(text.contains("401"), "{text}");
    assert!(text.contains("OOKCITE_API_KEY"), "{text}");
    assert!(text.contains("anonymous search"), "{text}");
}

#[tokio::test]
async fn test_reverse_lookup_success() {
    let mock = MockServer::start().await;
    // reverse_lookup prefers /api/v1/reverse (bare array of candidates).
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "metadata": {
                    "title": "Stimulated Optical Radiation in Ruby",
                    "doi": "10.1038/187493a0",
                    "journal": "Nature",
                    "authors": [{"family": "Maiman", "given": "T. H."}]
                },
                "score": 95.0
            }
        ])))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Maiman 1960 ruby laser".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;
    assert!(result.contains("Stimulated Optical Radiation"));
    assert!(result.contains("10.1038/187493a0"));
    assert!(
        result.contains("original: Maiman 1960 ruby laser"),
        "original query missing: {result}"
    );
    assert!(
        result.contains("[confidence:95]"),
        "confidence missing: {result}"
    );
    assert!(
        result.contains("title: Stimulated Optical Radiation in Ruby"),
        "title field missing: {result}"
    );
}

#[tokio::test]
async fn plaintext_import_returns_bib_without_api_key() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/parse-citations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "citations": [
                {"index": 0, "source_text": "1. Maiman 1960", "cleaned_text": "Maiman 1960 ruby"}
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "paper": {
                "title": "Stimulated Optical Radiation in Ruby",
                "doi": "10.1038/187493a0",
                "journal": "Nature",
                "date": {"year": 1960},
                "authors": [{"family": "Maiman", "given": "T. H."}]
            },
            "candidates": []
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "score": 95.0,
                "metadata": {
                    "title": "Stimulated Optical Radiation in Ruby",
                    "doi": "10.1038/187493a0"
                }
            }
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(401))
        .expect(0)
        .mount(&mock)
        .await;

    let _no_key = EnvGuard::unset("OOKCITE_API_KEY");
    let s = test_server(&mock.uri());
    let result = s
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: None,
            content: "1. Maiman, T. H. Stimulated Optical Radiation in Ruby. Nature (1960).".into(),
            format: "plaintext".into(),
            style: None,
        }))
        .await;
    assert!(
        result.contains("@article{maimanStimulatedOpticalRadiation1960,"),
        "expected bibtex, got: {result}"
    );
    assert!(result.contains("doi = {10.1038/187493a0}"));
    assert!(
        !result.contains("Authentication required"),
        "small plaintext import must not demand a key: {result}"
    );
}

#[tokio::test]
async fn plaintext_import_refuses_anonymous_over_soft_cap() {
    let mock = MockServer::start().await;
    let over = usize::try_from(crate::constants::ANON_BATCH_SOFT_CAP).unwrap() + 1;
    let citations: Vec<serde_json::Value> = (0..over)
        .map(|i| {
            serde_json::json!({
                "index": i,
                "cleaned_text": format!("Paper {i} 2020")
            })
        })
        .collect();
    Mock::given(method("POST"))
        .and(path("/api/v1/parse-citations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "citations": citations
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;

    let _no_key = EnvGuard::unset("OOKCITE_API_KEY");
    let s = test_server(&mock.uri());
    let list = (0..over)
        .map(|i| format!("{}. Paper {i} 2020", i + 1))
        .collect::<Vec<_>>()
        .join("\n");
    let result = s
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: None,
            content: list,
            format: "plaintext".into(),
            style: None,
        }))
        .await;
    assert!(result.contains("REFUSED"), "got: {result}");
    assert!(result.contains("OOKCITE_API_KEY") || result.contains("anonymous"));
}

#[tokio::test]
async fn export_collection_csl_formats_entries() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": "e1",
                "metadata": {
                    "title": "Stimulated Optical Radiation in Ruby",
                    "doi": "10.1038/187493a0",
                    "authors": [{"family": "Maiman", "given": "T. H."}]
                }
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plain": "Maiman, T. H. (1960). Stimulated Optical Radiation in Ruby. Nature."
        })))
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_export_csl");
    let s = test_server(&mock.uri());
    let result = s
        .export_collection(Parameters(ExportCollectionArgs {
            locale: "en-US".into(),
            collection: "lab".into(),
            format: "csl".into(),
            style: "apa".into(),
            software_entry: "software".into(),
            eid_as: "eid".into(),
            local_overrides: true,
            enrich: false,
        }))
        .await;
    assert!(
        result.contains("Stimulated Optical Radiation in Ruby"),
        "got: {result}"
    );
}

#[tokio::test]
async fn export_collection_bib_uses_the_provider_booktitle() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": "e1",
                "metadata": {
                    "entry_type": "techreport",
                    "title": "How to read floating point numbers accurately",
                    "doi": "10.1145/93542.93557",
                    "journal": "ACM Press",
                    "authors": [{"family": "Clinger", "given": "William D."}],
                    "date": {"year": 1990}
                }
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-1/export.bib"))
        .respond_with(ResponseTemplate::new(200).set_body_string("@techreport{broken,}"))
        .expect(0)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/handles/10.1145%2F93542.93557"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1,
            "handle": "10.1145/93542.93557"
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/works/10.1145%2F93542.93557"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "message": {
                "type": "proceedings-article",
                "title": ["How to read floating point numbers accurately"],
                "container-title": ["Proceedings of the ACM SIGPLAN 1990 conference on Programming language design and implementation - PLDI '90"],
                "publisher": "ACM Press",
                "page": "92-101",
                "DOI": "10.1145/93542.93557",
                "URL": "https://doi.org/10.1145/93542.93557",
                "author": [{"given": "William D.", "family": "Clinger"}],
                "issued": {"date-parts": [[1990]]}
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_export_bib");
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .export_collection(Parameters(ExportCollectionArgs {
            locale: "en-US".into(),
            collection: "lab".into(),
            format: "bib".into(),
            style: "apa".into(),
            software_entry: "software".into(),
            eid_as: "eid".into(),
            local_overrides: true,
            enrich: false,
        }))
        .await;
    assert!(result.contains("@inproceedings{"), "{result}");
    assert!(result.contains("booktitle = {"), "{result}");
    assert!(result.contains("PLDI"), "{result}");
    assert!(!result.contains("booktitle = {ACM Press}"), "{result}");
    assert!(!result.contains("@techreport"), "{result}");
    assert!(!result.contains("url = {https://doi.org/"), "{result}");
}

#[tokio::test]
async fn an_import_leaves_the_byte_order_mark_behind() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "c-ris", "name": "ruby"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/c-ris/import"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: Some("ruby".into()),
            content: "\u{feff}TY  - JOUR\nTI  - Stimulated Optical Radiation in Ruby\nER  - \n"
                .into(),
            format: "auto".into(),
            style: None,
        }))
        .await;

    assert!(result.contains("1 added"), "{result}");
    let requests = mock.received_requests().await.unwrap();
    let upload = requests
        .iter()
        .find(|request| request.url.path().ends_with("/import"))
        .map(|request| String::from_utf8_lossy(&request.body).into_owned())
        .unwrap();
    assert!(upload.contains("filename=\"import.ris\""), "{upload}");
    assert!(upload.contains("\r\n\r\nTY  - JOUR"), "{upload}");
    assert!(!upload.contains('\u{feff}'), "{upload}");
}

#[tokio::test]
async fn export_collection_emits_the_updated_software_version() {
    let mock = MockServer::start().await;
    let doi = "10.5281/zenodo.1000";
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "c-link", "name": "linkcell"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/c-link/import"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .expect(1)
        .mount(&mock)
        .await;
    let entry = |version: &str, publisher: &str| {
        serde_json::json!({
            "id": "c-link",
            "name": "linkcell",
            "entries": [{
                "id": "e-link",
                "metadata": {
                    "entry_type": "software",
                    "title": "linkcell",
                    "doi": doi,
                    "version": version,
                    "publisher": publisher,
                    "authors": [{"family": "Goswami", "given": "Rohit"}],
                    "date": {"year": 2024}
                }
            }]
        })
    };
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/c-link"))
        .respond_with(ResponseTemplate::new(200).set_body_json(entry("0.3.11", "Old Press")))
        .up_to_n_times(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/c-link"))
        .respond_with(ResponseTemplate::new(200).set_body_json(entry("0.5.0", "Current Press")))
        .mount(&mock)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/collections/c-link/entries/e-link/metadata"))
        .and(body_string_contains("0.5.0"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "e-link",
            "metadata": {"title": "linkcell", "version": "0.5.0"}
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/dois", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {"attributes": {
                "doi": doi,
                "types": {"resourceTypeGeneral": "Software"},
                "titles": [{"title": "linkcell"}],
                "creators": [{"name": "Goswami, Rohit", "givenName": "Rohit", "familyName": "Goswami", "nameType": "Personal"}],
                "publicationYear": 2024,
                "publisher": "Zenodo",
                "version": "0.3.11",
                "relatedIdentifiers": [{"relationType": "IsVersionOf", "relatedIdentifier": "10.5281/zenodo.999"}]
            }}
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/records/1000"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "conceptdoi": "10.5281/zenodo.999",
            "metadata": {"version": "0.3.11"}
        })))
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_linkcell");
    let server = test_server(&mock.uri()).with_providers(mock.uri());
    let imported = server
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: Some("linkcell".into()),
            content: format!(
                "@software{{linkcell,\n  title = {{linkcell}},\n  author = {{Goswami, Rohit}},\n  year = {{2024}},\n  version = {{0.3.11}},\n  publisher = {{Old Press}},\n  doi = {{{doi}}}\n}}\n"
            ),
            format: "bibtex".into(),
            style: None,
        }))
        .await;
    assert!(imported.contains("Imported into 'linkcell'"), "{imported}");
    let updated = server
        .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
            collection: "linkcell".into(),
            entry_id: "e-link".into(),
            version: Some("0.5.0".into()),
            publisher: Some("Current Press".into()),
            ..Default::default()
        }))
        .await;
    assert!(updated.contains("Updated entry e-link"), "{updated}");
    let bib = server
        .export_collection(Parameters(ExportCollectionArgs {
            locale: "en-US".into(),
            collection: "linkcell".into(),
            format: "bib".into(),
            style: "apa".into(),
            software_entry: "software".into(),
            eid_as: "eid".into(),
            local_overrides: true,
            enrich: false,
        }))
        .await;
    assert!(bib.contains("version = {0.5.0}"), "{bib}");
    assert!(bib.contains("publisher = {Current Press}"), "{bib}");
    assert!(!bib.contains("0.3.11"), "{bib}");
    assert!(!bib.contains("Old Press"), "{bib}");
}

#[tokio::test]
async fn export_collection_bib_rejects_an_unregistered_doi() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "lab"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{
                "id": "e1",
                "metadata": {
                    "title": "A paper that was never registered",
                    "doi": "10.2307/4615733",
                    "authors": [{"family": "Holm"}]
                }
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/handles/10.2307%2F4615733"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "responseCode": 100,
            "handle": "10.2307/4615733"
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/works/10.2307%2F4615733"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_export_missing");
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .export_collection(Parameters(ExportCollectionArgs {
            locale: "en-US".into(),
            collection: "lab".into(),
            format: "bib".into(),
            style: "apa".into(),
            software_entry: "software".into(),
            eid_as: "eid".into(),
            local_overrides: true,
            enrich: false,
        }))
        .await;
    assert!(result.contains("UNREGISTERED 10.2307/4615733"), "{result}");
    assert!(result.contains("not registered at doi.org"), "{result}");
    assert!(
        !result.contains("@misc") && !result.contains("@article"),
        "{result}"
    );
}

#[tokio::test]
async fn bibtex_import_without_collection_is_refused() {
    let s = test_server("http://127.0.0.1:9");
    let result = s
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: None,
            content: "@article{a,\n  title={T},\n  author={A}\n}".into(),
            format: "bibtex".into(),
            style: None,
        }))
        .await;
    assert!(result.contains("Collection name required"), "got: {result}");
}

#[tokio::test]
async fn test_reverse_lookup_no_matches() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&mock)
        .await;
    // Live fallback resolve also empty.
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "candidates": []
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "nonexistent paper xyz".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;
    assert_eq!(result, "original: nonexistent paper xyz\nNo matches found");
}

#[tokio::test]
async fn reverse_lookup_still_searches_live_when_live_is_forced_and_local_is_empty() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains(r#""use_live_queries":true"#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "candidates": [{
                "score": 80.0,
                "metadata": {
                    "title": "Attention Is All You Need",
                    "doi": "10.48550/arxiv.1706.03762"
                }
            }]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Attention Is All You Need".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: true,
        }))
        .await;
    assert!(result.contains("Attention Is All You Need"), "{result}");
    assert!(result.contains("[confidence:80]"), "{result}");
}

#[tokio::test]
async fn reverse_lookup_rejects_an_unregistered_doi() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(
            ResponseTemplate::new(200).set_body_json(serde_json::json!([{
                "score": 90.0,
                "metadata": {
                    "title": "A JSTOR ghost",
                    "doi": "10.2307/4615733"
                }
            }])),
        )
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/handles/10.2307%2F4615733"))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "responseCode": 100
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Holm 1972 a paper that does not exist".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: true,
        }))
        .await;
    assert!(result.contains("UNREGISTERED 10.2307/4615733"), "{result}");
    assert!(!result.contains("A JSTOR ghost"), "{result}");
}

#[tokio::test]
async fn test_reverse_lookup_falls_back_to_live_when_local_empty() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains(r#""use_live_queries":true"#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "match_type": "candidate_list",
            "candidates": [
                {
                    "metadata": {
                        "title": "High Throughput Reproducible Literate Phylogenetic Analysis",
                        "doi": "10.1109/pdgc56933.2022.10053210",
                        "journal": "2022 Seventh International Conference on Parallel, Distributed and Grid Computing (PDGC)"
                    },
                    "score": 91.0
                }
            ]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Goswami Ruhila High Throughput Reproducible Literate Phylogenetic Analysis PDGC 2022".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;

    assert!(result.contains("High Throughput Reproducible Literate Phylogenetic Analysis"));
    assert!(result.contains("10.1109/pdgc56933.2022.10053210"));
}

#[tokio::test]
async fn test_reverse_lookup_falls_back_to_live_when_local_match_is_weak() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "metadata": {
                    "title": "Resource allocation based on redundancy models for high availability cloud",
                    "doi": "10.1007/s00607-019-00728-1",
                    "journal": "Computing"
                },
                "score": 2.0
            }
        ])))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains(r#""use_live_queries":true"#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "match_type": "candidate_list",
            "candidates": [
                {
                    "metadata": {
                        "title": "Attention Is All You Need",
                        "doi": "10.48550/arXiv.1706.03762",
                        "journal": "arXiv"
                    },
                    "score": 88.0
                }
            ]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Attention Is All You Need Vaswani 2017".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;

    assert!(result.contains("Attention Is All You Need"));
    assert!(result.contains("10.48550/arXiv.1706.03762"));
    assert!(!result.contains("Resource allocation based on redundancy models"));
    // A live score of 88 clears MIN_CONFIDENT_REVERSE_LOOKUP_SCORE
    // (25), so the default path must print the ranked list clean,
    // without the LOW CONFIDENCE header the local score of 2 would
    // have earned on its own.
    assert!(
        !result.contains("LOW CONFIDENCE"),
        "confident live hit was still labelled below the threshold: {result}"
    );
}

#[tokio::test]
async fn reverse_lookup_live_score_right_at_the_threshold_is_already_confident() {
    // Boundary test for the live-vs-threshold comparison: a live
    // score equal to MIN_CONFIDENT_REVERSE_LOOKUP_SCORE must be
    // treated as confident (the comparison is `>=`, not `>`), and
    // a live score one below the threshold must earn the LOW
    // CONFIDENCE header. Kills mutants that flip `>=` to `<`, `<`
    // or `>` or that replace the match guard with `true`/`false`.
    let threshold = crate::constants::MIN_CONFIDENT_REVERSE_LOOKUP_SCORE;
    for (score, confident) in [
        (threshold, true),
        (threshold - 0.1, false),
        (threshold + 1.0, true),
    ] {
        let mock = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/reverse"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {
                    "metadata": {
                        "title": "A weak local match",
                        "doi": "10.5555/weak.local.boundary"
                    },
                    "score": 1.0
                }
            ])))
            .mount(&mock)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v1/resolve"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "query_type": "text",
                "match_type": "candidate_list",
                "candidates": [
                    {
                        "metadata": {
                            "title": "A live hit at the boundary",
                            "doi": "10.5555/live.boundary.hit"
                        },
                        "score": score
                    }
                ]
            })))
            .mount(&mock)
            .await;

        let s = test_server(&mock.uri());
        let result = s
            .reverse_lookup(Parameters(ReverseArgs {
                text: "boundary test".into(),
                author: None,
                journal: None,
                year: None,
                orcid: None,
                use_live_queries: false,
            }))
            .await;
        let has_header = result.contains("LOW CONFIDENCE");
        if confident {
            assert!(
                !has_header,
                "score {score} should have been treated as confident: {result}"
            );
        } else {
            assert!(
                has_header,
                "score {score} should have earned the LOW CONFIDENCE header: {result}"
            );
        }
    }
}

#[tokio::test]
async fn test_reverse_lookup_keeps_low_confidence_candidates_with_scores() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "metadata": {
                    "title": "Resource allocation based on redundancy models for high availability cloud",
                    "doi": "10.5555/weak.local.1",
                    "journal": "Computing"
                },
                "score": 2.0
            }
        ])))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains(r#""use_live_queries":true"#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "match_type": "candidate_list",
            "candidates": [
                {
                    "metadata": {
                        "title": "All You Need Is LSD",
                        "doi": "10.5555/live.candidate.1",
                        "journal": "All You Need Is LSD"
                    },
                    "score": 10.0
                }
            ]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Attention Is All You Need Vaswani 2017".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;

    assert!(
        result.contains("LOW CONFIDENCE"),
        "low-confidence header is missing: {result}"
    );
    assert!(
        result.contains("threshold 25"),
        "threshold must be named so the agent knows the bar: {result}"
    );
    assert!(
        !result.contains("No confident matches found"),
        "near misses must not be erased: {result}"
    );
    // The higher-scoring live candidate replaces the weak local hit.
    assert!(
        result.contains("All You Need Is LSD"),
        "better-scored candidate must be shown: {result}"
    );
    assert!(
        result.contains("10.5555/live.candidate.1"),
        "candidate DOI must be present: {result}"
    );
    assert!(
        result.contains("[confidence:10]"),
        "candidate rank-score must stay visible: {result}"
    );
}

#[tokio::test]
async fn test_reverse_lookup_keeps_the_weak_local_hit_when_live_is_empty() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "metadata": {
                    "title": "A near-miss title the ranker scored low",
                    "doi": "10.5555/weak.local.2",
                    "journal": "Journal of Synthetic Fixtures"
                },
                "score": 7.0
            }
        ])))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains(r#""use_live_queries":true"#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "match_type": "candidate_list",
            "candidates": []
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "a messy citation string".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;

    assert!(
        result.contains("LOW CONFIDENCE"),
        "low-confidence header is missing: {result}"
    );
    assert!(
        result.contains("10.5555/weak.local.2"),
        "weak local hit must be preserved when live returns nothing: {result}"
    );
    assert!(
        result.contains("[confidence:7]"),
        "rank-score must stay visible: {result}"
    );
    assert!(
        !result.contains("No confident matches found"),
        "no erasure: {result}"
    );
}

#[tokio::test]
async fn test_health_check_success() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "0.1.0",
            "cache": {"hits": 1234, "misses": 56}
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s.health_check(Parameters(HealthCheckArgs {})).await;
    assert!(result.contains("Status: ok"));
    assert!(result.contains("Version: 0.1.0"));
    assert!(result.contains("1234 hits"));
}

#[tokio::test]
async fn test_health_check_unreachable() {
    let s = test_server("http://127.0.0.1:1");
    let result = s.health_check(Parameters(HealthCheckArgs {})).await;
    assert!(result.starts_with("API unreachable:"));
}

#[tokio::test]
async fn list_collections_outlasts_a_restart_window() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-123", "name": "femtolab", "entry_count": 30}
        ])))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s.list_collections(Parameters(ListCollectionsArgs {})).await;
    assert!(result.contains("femtolab (30 entries)"), "{result}");
}

#[tokio::test]
async fn list_collections_reports_the_reason_a_503_gives() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_string("Collection storage not configured"),
        )
        .expect(3)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s.list_collections(Parameters(ListCollectionsArgs {})).await;
    assert!(
        result.contains("Collection storage not configured"),
        "{result}"
    );
    assert!(result.contains("after 3 attempts"), "{result}");
}

#[tokio::test]
async fn verify_references_outlasts_a_restart_window() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/restart-window",
            "title": "Recovered After Restart"
        })))
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test_verify_restart");
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/restart-window".into()],
            ..Default::default()
        }))
        .await;
    assert!(
        result.contains("VALID 10.1038/restart-window : Recovered After Restart"),
        "{result}"
    );
    assert!(!result.contains("TEMPORARY ERROR"), "{result}");
}

#[tokio::test]
async fn verify_references_reports_a_503_after_three_attempts() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_string("Lookup service temporarily unavailable."),
        )
        .expect(3)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test_verify_503");
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/still-down".into()],
            ..Default::default()
        }))
        .await;
    assert!(
        result.contains("TEMPORARY ERROR 10.1038/still-down"),
        "{result}"
    );
    assert!(
        result.contains("Lookup service temporarily unavailable."),
        "{result}"
    );
    assert!(!result.contains("VALID"), "{result}");
}

#[tokio::test]
async fn batch_add_to_collection_outlasts_a_restart_window() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-restart", "name": "femtolab", "entry_count": 30}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/restart-batch",
            "title": "Stored Once"
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-restart/entries/batch"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-restart/entries/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "femtolab".into(),
            queries: vec!["10.1038/restart-batch".into()],
            use_live_queries: false,
        }))
        .await;
    assert!(result.contains("Added 1 to 'femtolab'"), "{result}");
    assert!(!result.contains("Batch add failed"), "{result}");
}

#[tokio::test]
async fn batch_add_to_collection_reports_a_503_after_three_attempts() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-restart", "name": "femtolab", "entry_count": 30}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/still-down",
            "title": "Not Stored"
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-restart/entries/batch"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_string("upstream restarting"),
        )
        .expect(3)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "femtolab".into(),
            queries: vec!["10.1038/still-down".into()],
            use_live_queries: false,
        }))
        .await;
    assert!(result.contains("Batch add failed"), "{result}");
    assert!(result.contains("upstream restarting"), "{result}");
    assert!(!result.contains("Added 1"), "{result}");
}

#[tokio::test]
async fn batch_add_to_collection_retries_a_transient_doi_lookup() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-restart", "name": "femtolab", "entry_count": 30}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/lookup-restart",
            "title": "Looked Up After Restart"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-restart/entries/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "femtolab".into(),
            queries: vec!["10.1038/lookup-restart".into()],
            use_live_queries: false,
        }))
        .await;
    assert!(result.contains("Added 1 to 'femtolab'"), "{result}");
    assert!(!result.contains("Could not resolve"), "{result}");
}

#[tokio::test]
async fn batch_add_to_collection_retries_a_transient_resolve() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-restart", "name": "femtolab", "entry_count": 30}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "paper": {
                "title": "Shifting Balance in Evolution",
                "doi": "10.1093/genetics/16.2.97"
            }
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-restart/entries/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "femtolab".into(),
            queries: vec!["Wright 1931 genetics shifting balance".into()],
            use_live_queries: false,
        }))
        .await;
    assert!(result.contains("Added 1 to 'femtolab'"), "{result}");
    assert!(!result.contains("Could not resolve"), "{result}");
}

#[tokio::test]
async fn test_resolve_collection_id_found() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-123", "name": "My Refs", "entry_count": 5}
        ])))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s.resolve_collection_id("My Refs").await;
    assert_eq!(result, Ok("col-123".to_string()));
}

#[tokio::test]
async fn test_resolve_collection_id_not_found() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s.resolve_collection_id("Nonexistent").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("not found"));
}

#[tokio::test]
async fn test_resolve_collection_id_auth_required() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s.resolve_collection_id("anything").await;
    assert!(result.is_err());
    assert!(result.unwrap_err().contains("Authentication required"));
}

#[test]
fn test_resolve_entry_id_accepts_bare_doi_and_doi_prefix() {
    let entries = vec![serde_json::json!({
        "id": "doi:10.1038/nature14539",
        "metadata": {
            "title": "Deep learning",
            "doi": "10.1038/nature14539"
        }
    })];
    assert_eq!(
        resolve_entry_id_in_collection(&entries, "10.1038/nature14539")
            .unwrap()
            .as_deref(),
        Some("doi:10.1038/nature14539")
    );
    assert_eq!(
        resolve_entry_id_in_collection(&entries, "doi:10.1038/nature14539")
            .unwrap()
            .as_deref(),
        Some("doi:10.1038/nature14539")
    );
    assert_eq!(
        resolve_entry_id_in_collection(&entries, "DOI:10.1038/NATURE14539")
            .unwrap()
            .as_deref(),
        Some("doi:10.1038/nature14539")
    );
    assert!(resolve_entry_id_in_collection(&entries, "10.9999/missing")
        .unwrap()
        .is_none());
}

#[test]
fn test_resolve_entry_id_matches_opaque_id_case_insensitively() {
    let entries = vec![serde_json::json!({
        "id": "entry-ABC",
        "metadata": { "title": "X" }
    })];
    assert_eq!(
        resolve_entry_id_in_collection(&entries, "entry-abc")
            .unwrap()
            .as_deref(),
        Some("entry-ABC")
    );
}

#[test]
fn test_format_collection_entry_line_includes_entry_id() {
    let entry = serde_json::json!({
        "id": "doi:10.1103/physrevlett.77.3865",
        "metadata": {
            "title": "Generalized Gradient Approximation Made Simple",
            "authors": [{"family": "Perdew"}],
            "date": {"year": 1996},
            "doi": "10.1103/PhysRevLett.77.3865"
        }
    });
    let line = format_collection_entry_line(&entry);
    assert!(line.contains("entry_id: doi:10.1103/physrevlett.77.3865"));
    assert!(line.contains("Perdew"));
    assert!(line.contains("1996"));
    assert!(line.contains("Generalized Gradient Approximation Made Simple"));
    // id is already the doi: form — no redundant aliases clause
    assert!(!line.contains("aliases:"));
}

#[test]
fn test_format_collection_entry_line_hints_doi_alias_for_opaque_id() {
    let entry = serde_json::json!({
        "id": "entry-uuid-1",
        "metadata": {
            "title": "Example",
            "authors": [{"family": "Author"}],
            "date": {"year": 2020},
            "doi": "10.1234/example"
        }
    });
    let line = format_collection_entry_line(&entry);
    assert!(line.contains("entry_id: entry-uuid-1"));
    assert!(line.contains("aliases: doi:10.1234/example"));
}

#[tokio::test]
async fn test_search_collection_returns_stable_entry_ids() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-123", "name": "My Refs", "entry_count": 3}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "col-123",
            "name": "My Refs",
            "entries": [
                {
                    "id": "entry-good",
                    "metadata": {
                        "title": "Keep This",
                        "authors": [{"family": "Keeper"}],
                        "date": {"year": 2026},
                        "journal": "Examples"
                    }
                },
                {
                    "id": "entry-bad",
                    "metadata": {
                        "title": "Quasi-Monte Carlo Methods",
                        "authors": [{"family": "Baldeaux"}],
                        "date": {"year": 2008},
                        "journal": "Monte Carlo Methods and Applications",
                        "doi": "10.1515/mcma.2008.001"
                    }
                },
                {
                    "id": "entry-other",
                    "metadata": {
                        "title": "Keep That",
                        "authors": [{"family": "Keeper"}],
                        "date": {"year": 2025},
                        "journal": "Examples"
                    }
                }
            ]
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .search_collection(Parameters(SearchCollectionArgs {
            collection: "My Refs".into(),
            query: "Quasi-Monte Carlo".into(),
        }))
        .await;

    assert!(result.contains("entry_id: entry-bad"));
    assert!(result.contains("aliases: doi:10.1515/mcma.2008.001"));
    assert!(result.contains("Quasi-Monte Carlo Methods"));
    assert!(!result.contains("entry-good"));
}

#[tokio::test]
async fn test_remove_from_collection_names_removed_citation() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-123", "name": "My Refs", "entry_count": 3}
        ])))
        .mount(&mock)
        .await;
    // remove_from_collection loads the collection first to resolve entry aliases
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "col-123",
            "name": "My Refs",
            "entries": [
                {
                    "id": "entry-bad",
                    "metadata": {
                        "title": "Quasi-Monte Carlo Methods",
                        "authors": [{"family": "Baldeaux"}]
                    }
                }
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/collections/col-123/entries/entry-bad"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "entry-bad",
            "metadata": {
                "title": "Quasi-Monte Carlo Methods",
                "authors": [{"family": "Baldeaux"}]
            }
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .remove_from_collection(Parameters(RemoveFromCollectionArgs {
            collection: "My Refs".into(),
            entry_id: "entry-bad".into(),
        }))
        .await;

    assert!(result.contains("Removed entry entry-bad"));
    assert!(result.contains("Quasi-Monte Carlo Methods"));
}

#[tokio::test]
async fn test_remove_from_collection_resolves_bare_doi_alias() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-123", "name": "My Refs", "entry_count": 1}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "col-123",
            "name": "My Refs",
            "entries": [
                {
                    "id": "doi:10.1038/nature14539",
                    "metadata": {
                        "title": "Deep learning",
                        "doi": "10.1038/nature14539"
                    }
                }
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("DELETE"))
        .and(path(
            "/api/v1/collections/col-123/entries/doi%3A10.1038%2Fnature14539",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "doi:10.1038/nature14539",
            "metadata": { "title": "Deep learning" }
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .remove_from_collection(Parameters(RemoveFromCollectionArgs {
            collection: "My Refs".into(),
            entry_id: "10.1038/nature14539".into(),
        }))
        .await;

    assert!(result.contains("Removed entry doi:10.1038/nature14539"));
    assert!(result.contains("Deep learning"));
    assert!(!result.contains("Entry not found"));
}

#[tokio::test]
async fn test_remove_from_collection_surfaces_entry_not_found() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-123", "name": "My Refs", "entry_count": 3}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/col-123"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "col-123",
            "name": "My Refs",
            "entries": [
                {
                    "id": "entry-good",
                    "metadata": { "title": "Keep This" }
                }
            ]
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .remove_from_collection(Parameters(RemoveFromCollectionArgs {
            collection: "My Refs".into(),
            entry_id: "alias-or-doi".into(),
        }))
        .await;

    assert!(result.contains("Entry not found"));
    assert!(result.contains("alias-or-doi"));
    assert!(!result.contains("Removed entry"));
}

#[tokio::test]
async fn test_resolve_or_create_collection_surfaces_limit_guidance() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
            "message": "Collection limit reached (1). Purchase additional collections or upgrade your plan."
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s.resolve_or_create_collection("RuhiMastersThesis").await;
    let err = result.expect_err("should fail with guidance");
    assert!(err.contains("Use an existing collection"));
    assert!(err.contains("upgrade your plan"));
}

#[tokio::test]
async fn test_verify_references_parallel() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/187493a0",
            "title": "Test Paper"
        })))
        .expect(3)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test_verify_parallel");
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/1".into(), "10.1038/2".into(), "10.1038/3".into()],
            ..Default::default()
        }))
        .await;
    assert_eq!(result.lines().count(), 3);
    assert!(result.lines().all(|l| l.starts_with("VALID")));
}

#[tokio::test]
async fn verify_references_compares_a_bibliographic_claim() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1021/j100134a002",
            "title": "Feynman path integral formulation of quantum mechanical transition-state theory",
            "authors": [{"family": "Voth", "given": "Gregory A."}],
            "date": {"year": 1993},
            "journal": "The Journal of Physical Chemistry",
            "volume": "97",
            "issue": "32",
            "pages": "8365-8377"
        })))
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test_verify_claim");
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1021/j100134a002".into()],
            claims: vec![BibliographicClaim {
                year: Some(1989),
                journal: Some("J. Phys. Chem.".into()),
                volume: Some("93".into()),
                pages: Some("7009".into()),
                authors: Some(vec!["Voth".into(), "Chandler".into(), "Miller".into()]),
                ..BibliographicClaim::default()
            }],
        }))
        .await;
    assert!(result.starts_with("MISMATCH "), "{result}");
    assert!(!result.contains("VALID"), "{result}");
    assert!(
        result.contains("year: claimed 1989, record 1993"),
        "{result}"
    );
    assert!(result.contains("volume: claimed 93, record 97"), "{result}");
}

fn doi_http_path(prefix: &str, doi: &str) -> String {
    format!("{prefix}/{}", super::encode_path_segment(doi))
}

async fn mount_registered(mock: &MockServer, doi: &str) {
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .expect(1)
        .mount(mock)
        .await;
}

async fn mount_doi_lookup(mock: &MockServer, doi: &str, title: &str, year: i32) {
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": title,
            "date": {"year": year}
        })))
        .expect(1)
        .mount(mock)
        .await;
}

fn crossref_article(
    doi: &str,
    title: &str,
    family: &str,
    year: i32,
    journal: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "journal-article",
        "DOI": doi,
        "title": [title],
        "author": [{"family": family, "given": "A."}],
        "container-title": [journal],
        "issued": {"date-parts": [[year]]}
    })
}

async fn mount_crossref(mock: &MockServer, doi: &str, message: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "message": message
        })))
        .expect(1)
        .mount(mock)
        .await;
}

#[tokio::test]
async fn audit_bibliography_reports_retracted_broken_and_clean_entries() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    let clean = "10.1038/187493a0";
    let retracted = "10.1000/retracted.paper";
    let deposited = "10.1234/datacite.retracted";
    let missing = "10.9999/not-registered";
    let mismatch = "10.1021/j100134a002";
    let concern = "10.1000/concern.paper";

    for doi in [clean, retracted, deposited, mismatch, concern] {
        mount_registered(&mock, doi).await;
    }
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", missing)))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "responseCode": 100
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(missing))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "title": "should not be fetched"
        })))
        .expect(0)
        .mount(&mock)
        .await;

    mount_doi_lookup(&mock, clean, "Stimulated Optical Radiation in Ruby", 1960).await;
    mount_doi_lookup(&mock, retracted, "A result that did not hold", 2018).await;
    mount_doi_lookup(&mock, deposited, "A deposited record", 2019).await;
    mount_doi_lookup(
        &mock,
        mismatch,
        "Feynman path integral formulation of quantum mechanical transition-state theory",
        1993,
    )
    .await;
    mount_doi_lookup(&mock, concern, "A finding under review", 2017).await;

    mount_crossref(
        &mock,
        clean,
        crossref_article(
            clean,
            "Stimulated Optical Radiation in Ruby",
            "Maiman",
            1960,
            "Nature",
        ),
    )
    .await;
    let mut retracted_record = crossref_article(
        retracted,
        "A result that did not hold",
        "Smith",
        2018,
        "Journal of Examples",
    );
    retracted_record["updated-by"] = serde_json::json!([{
        "DOI": "10.5555/retraction-notice",
        "type": "retraction",
        "label": "Retraction",
        "updated": {"date-parts": [[2021, 6, 2]]}
    }]);
    mount_crossref(&mock, retracted, retracted_record).await;
    mount_crossref(
        &mock,
        mismatch,
        crossref_article(
            mismatch,
            "Feynman path integral formulation of quantum mechanical transition-state theory",
            "Voth",
            1993,
            "The Journal of Physical Chemistry",
        ),
    )
    .await;
    let mut concern_record =
        crossref_article(concern, "A finding under review", "Adey", 2017, "Nature");
    concern_record["updated-by"] = serde_json::json!([{
        "DOI": "10.5555/concern-notice",
        "type": "expression_of_concern",
        "updated": {"date-parts": [[2018, 1, 9]]}
    }]);
    mount_crossref(&mock, concern, concern_record).await;

    Mock::given(method("GET"))
        .and(path(doi_http_path("/dois", deposited)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "attributes": {
                    "doi": deposited,
                    "titles": [{"title": "A deposited record"}],
                    "creators": [{
                        "name": "Lee, Ann",
                        "givenName": "Ann",
                        "familyName": "Lee",
                        "nameType": "Personal"
                    }],
                    "publicationYear": 2019,
                    "types": {"resourceTypeGeneral": "Text"},
                    "relatedIdentifiers": [{
                        "relationType": "IsRetractedBy",
                        "relatedIdentifierType": "DOI",
                        "relatedIdentifier": "https://doi.org/10.1234/datacite.notice"
                    }]
                }
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let bib = r#"
@article{clean,
  title = {Stimulated Optical Radiation in Ruby},
  author = {Maiman, Theodore H.},
  year = {1960},
  journal = {Nature},
  doi = {10.1038/187493a0}
}

@article{pulled,
  title = {A result that did not hold},
  author = {Smith, Jane},
  year = {2018},
  journal = {Journal of Examples},
  doi = {10.1000/retracted.paper}
}

@article{deposited,
  title = {A deposited record},
  author = {Lee, Ann},
  year = {2019},
  doi = {10.1234/datacite.retracted}
}

@article{ghost,
  title = {This DOI was never registered},
  author = {Nobody, N.},
  year = {2020},
  doi = {10.9999/not-registered}
}

@article{wrongyear,
  title = {Feynman path integral formulation of quantum mechanical transition-state theory},
  author = {Voth, Gregory A.},
  year = {1989},
  journal = {J. Phys. Chem.},
  doi = {10.1021/j100134a002}
}

@article{concerned,
  title = {A finding under review},
  author = {Adey, Pat},
  year = {2017},
  journal = {Nature},
  doi = {10.1000/concern.paper}
}

@article{localnote,
  title = {A note with no identifier},
  author = {Author, A.},
  year = {2021}
}
"#;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: bib.into(),
        }))
        .await;

    assert!(
        result.starts_with("Audited 7 entries, 6 with a DOI.\n1 OK, 2 RETRACTED, 1 CONCERN, 1 BROKEN, 1 MISMATCH, 1 NO DOI."),
        "{result}"
    );
    assert!(
        result.contains("clean | OK | doi:10.1038/187493a0 | Stimulated Optical Radiation in Ruby"),
        "{result}"
    );
    assert!(
        result.contains("retracted by doi:10.5555/retraction-notice on 2021-06-02"),
        "{result}"
    );
    assert!(
        result.contains("retracted by doi:10.1234/datacite.notice"),
        "{result}"
    );
    assert!(
        result.contains("ghost | BROKEN | doi:10.9999/not-registered | not registered at doi.org"),
        "{result}"
    );
    assert!(
        result.contains("year: claimed 1989, record 1993"),
        "{result}"
    );
    assert!(
        result.contains("expression of concern doi:10.5555/concern-notice on 2018-01-09"),
        "{result}"
    );
    assert!(
        result.contains("localnote | NO DOI | A note with no identifier"),
        "{result}"
    );
    assert!(
        result.contains("no DOI in the entry; this audit does not guess one"),
        "{result}"
    );
    assert!(
        crate::http_error::upstream_failure_report(&result).is_none(),
        "{result}"
    );
}

#[tokio::test]
async fn audit_bibliography_does_not_call_a_lookup_clean_without_a_publisher_record() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    mount_doi_lookup(
        &mock,
        "10.1038/187493a0",
        "Stimulated Optical Radiation in Ruby",
        1960,
    )
    .await;
    let result = test_server(&mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "@article{clean, title={Stimulated Optical Radiation in Ruby}, year={1960}, doi={10.1038/187493a0}}\n@article{again, doi={10.1038/187493a0}}".into(),
        }))
        .await;
    assert!(
        result.contains("Audited 2 entries, 2 with a DOI."),
        "{result}"
    );
    assert!(result.contains("| UNCHECKED |"), "{result}");
    assert!(
        result.contains("no Crossref or DataCite record was read"),
        "{result}"
    );
    assert!(!result.contains("| OK |"), "{result}");
}

#[tokio::test]
async fn audit_bibliography_refuses_past_the_anonymous_cap_without_a_lookup() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;
    let mut content = String::new();
    for n in 0..=crate::constants::ANON_BATCH_SOFT_CAP {
        content.push_str(&format!("@article{{k{n}, doi={{10.1000/cap{n}}}}}\n"));
    }
    let result = test_server(&mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs { content }))
        .await;
    assert!(result.starts_with("REFUSED:"), "{result}");
    assert!(result.contains("does not skip this audit"), "{result}");
    assert!(crate::http_error::upstream_failure_report(&result).is_some());
}

#[tokio::test]
async fn audit_bibliography_refuses_when_the_signed_in_quota_is_spent() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_audit_quota");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authenticated": true,
            "plan": "free",
            "lookups_remaining": 0,
            "lookups_limit": 60
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;
    let result = test_server(&mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "@article{one, doi={10.1038/187493a0}}".into(),
        }))
        .await;
    assert!(result.contains("only 0 remaining"), "{result}");
    assert!(result.contains("plan free limit 60/day"), "{result}");
}

#[tokio::test]
async fn audit_bibliography_reports_a_lookup_rate_limit_as_upstream() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    mount_registered(&mock, "10.1038/187493a0").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "30")
                .set_body_string("Daily limit reached."),
        )
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", "10.1038/187493a0")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "@article{slow, title={Ruby}, doi={10.1038/187493a0}}".into(),
        }))
        .await;
    assert!(result.contains("| UPSTREAM |"), "{result}");
    assert!(result.contains("RATE LIMITED 10.1038/187493a0"), "{result}");
    assert!(!result.contains("| OK |"), "{result}");
    assert!(crate::http_error::upstream_failure_report(&result).is_some());
}

#[test]
fn provider_redirect_allowlist_is_the_fixed_hosts() {
    let hosts: HashSet<_> = crate::providers::ProviderBases::production()
        .hosts()
        .into_iter()
        .collect();
    assert_eq!(
        hosts,
        HashSet::from([
            "api.crossref.org".to_string(),
            "api.datacite.org".to_string(),
            "zenodo.org".to_string(),
            "doi.org".to_string(),
        ])
    );
}

#[tokio::test]
async fn audit_bibliography_treats_a_success_without_response_code_as_upstream_never_ok_or_broken()
{
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    let doi = "10.1000/no-code";
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "handle": doi
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: format!("@article{{plain, title={{Left}}, doi={{{doi}}}}}"),
        }))
        .await;
    assert!(
        result.contains("plain | UPSTREAM | doi:10.1000/no-code")
            && result.contains("not a registration verdict: it has no responseCode"),
        "{result}"
    );
    assert!(
        !result.contains("BROKEN") && !result.contains("| OK |"),
        "{result}"
    );
}

#[tokio::test]
async fn audit_bibliography_refuses_an_off_host_provider_redirect() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let origin = MockServer::start().await;
    let other = MockServer::start().await;
    let doi = "10.1000/redirected";
    let location = format!(
        "{}{}",
        other.uri().replacen("127.0.0.1", "localhost", 1),
        doi_http_path("/handles", doi)
    );
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(302).insert_header("location", location.as_str()))
        .expect(1)
        .mount(&origin)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .expect(0)
        .mount(&other)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&origin)
        .await;
    let result = test_server(&origin.uri())
        .with_providers(origin.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: format!("@article{{hop, doi={{{doi}}}}}"),
        }))
        .await;
    assert!(result.contains("provider redirect refused"), "{result}");
    assert!(!result.contains("| OK |"), "{result}");
}

#[tokio::test]
async fn audit_bibliography_refuses_an_oversized_provider_body() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    let doi = "10.1000/huge";
    let body = vec![b'x'; crate::constants::PROVIDER_BODY_LIMIT + 1];
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(body))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: format!("@article{{huge, doi={{{doi}}}}}"),
        }))
        .await;
    assert!(
        result.contains(&format!(
            "exceeded {} bytes",
            crate::constants::PROVIDER_BODY_LIMIT
        )),
        "{result}"
    );
    assert!(!result.contains("| OK |"), "{result}");
}

async fn mount_no_provider_calls(mock: &MockServer) {
    Mock::given(method("GET"))
        .and(path_regex("^/handles/"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .expect(0)
        .mount(mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(mock)
        .await;
}

fn cap_bibliography() -> String {
    let mut content = String::new();
    for n in 0..=crate::constants::ANON_BATCH_SOFT_CAP {
        content.push_str(&format!("@article{{k{n}, doi={{10.1000/cap{n}}}}}\n"));
    }
    content
}

#[tokio::test]
async fn audit_bibliography_keeps_the_cap_when_quota_is_not_confirmed() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_unconfirmed");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authenticated": true,
            "plan": "free"
        })))
        .expect(1)
        .mount(&mock)
        .await;
    mount_no_provider_calls(&mock).await;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: cap_bibliography(),
        }))
        .await;
    assert!(result.contains("quota was not confirmed"), "{result}");
    assert!(
        result.contains(&format!(
            "soft cap {}",
            crate::constants::ANON_BATCH_SOFT_CAP
        )),
        "{result}"
    );
}

#[tokio::test]
async fn audit_bibliography_keeps_the_cap_when_me_fails() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_me_down");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(500).set_body_string("down"))
        .expect(1)
        .mount(&mock)
        .await;
    mount_no_provider_calls(&mock).await;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: cap_bibliography(),
        }))
        .await;
    assert!(result.contains("quota was not confirmed"), "{result}");
    assert!(!result.contains("doi.org"), "{result}");
}

/// The API as it answers a key it does not know: status 200, and the quota
/// of an anonymous caller.
async fn mount_me_for_an_unknown_key(mock: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authenticated": false,
            "plan": "Anonymous",
            "lookups_remaining": 19,
            "lookups_limit": 20
        })))
        .expect(1)
        .mount(mock)
        .await;
}

#[tokio::test]
async fn audit_bibliography_rejects_an_unknown_key_before_doi_org() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_ended");
    let mock = MockServer::start().await;
    mount_me_for_an_unknown_key(&mock).await;
    mount_no_provider_calls(&mock).await;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "@article{one, doi={10.1038/187493a0}}".into(),
        }))
        .await;
    assert!(result.starts_with("ACCESS DENIED"), "{result}");
    assert!(result.contains("did not call doi.org"), "{result}");
}

#[tokio::test]
async fn doctor_names_a_key_that_the_api_does_not_know() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_ended");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "0.1.1"
        })))
        .mount(&mock)
        .await;
    mount_me_for_an_unknown_key(&mock).await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;

    let report = test_server(&mock.uri()).doctor_report().await;
    assert!(report.contains("Auth /me: key refused."), "{report}");
    assert!(report.contains(&refused_key_notice()), "{report}");
    assert!(report.contains("mutate tools: refused"), "{report}");
    assert!(!report.contains("Auth /me: ok"), "{report}");
    assert!(!report.contains("ookc_ended"), "{report}");
}

#[tokio::test]
async fn usage_names_a_key_that_the_api_does_not_know() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "Anonymous",
            "authenticated": false,
            "daily": {"limit": 20, "remaining": 19}
        })))
        .expect(2)
        .mount(&mock)
        .await;
    let server = test_server(&mock.uri());
    {
        let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_ended");
        let report = server.usage(Parameters(UsageArgs {})).await;
        assert!(report.contains("Plan: Anonymous"), "{report}");
        assert!(report.contains(&refused_key_notice()), "{report}");
    }
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let report = server.usage(Parameters(UsageArgs {})).await;
    assert!(!report.contains(&refused_key_notice()), "{report}");
}

#[tokio::test]
async fn health_check_names_a_key_that_opens_no_collections() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_ended");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "0.1.0"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .health_check(Parameters(HealthCheckArgs {}))
        .await;
    assert!(result.contains("Status: ok"), "{result}");
    assert!(result.contains(&refused_key_notice()), "{result}");
}

#[tokio::test]
async fn a_batch_makes_no_lookup_with_a_key_that_the_api_does_not_know() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_ended");
    let mock = MockServer::start().await;
    mount_me_for_an_unknown_key(&mock).await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(401))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1/a".into(), "10.1/b".into()],
            ..Default::default()
        }))
        .await;
    assert!(result.contains("REFUSED: no lookup was made"), "{result}");
    assert!(result.contains(&refused_key_notice()), "{result}");
}

#[tokio::test]
async fn audit_bibliography_rejects_a_bad_key_before_doi_org() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_rejected");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(401).set_body_string("no"))
        .expect(1)
        .mount(&mock)
        .await;
    mount_no_provider_calls(&mock).await;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "@article{one, doi={10.1038/187493a0}}".into(),
        }))
        .await;
    assert!(result.starts_with("ACCESS DENIED"), "{result}");
    assert!(result.contains("did not call doi.org"), "{result}");
}

#[tokio::test]
async fn audit_bibliography_does_not_call_doi_org_when_the_key_cannot_be_checked() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_unchecked");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(500).set_body_string("down"))
        .expect(1)
        .mount(&mock)
        .await;
    mount_no_provider_calls(&mock).await;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "@article{one, doi={10.1038/187493a0}}".into(),
        }))
        .await;
    assert!(
        result.starts_with("REFUSED: the API key could not be checked"),
        "{result}"
    );
    assert!(result.contains("did not call doi.org"), "{result}");
}

#[tokio::test]
async fn audit_bibliography_rejects_an_empty_file_and_ris() {
    let server = test_server("http://127.0.0.1:9");
    let empty = server
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "   \n".into(),
        }))
        .await;
    assert_eq!(empty, "No BibTeX entries found.");
    let ris = server
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "TY  - JOUR\nTI  - Hello\nER  - \n".into(),
        }))
        .await;
    assert!(ris.contains("looks like RIS"), "{ris}");
    let broken = server
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "@article{x, title={nope".into(),
        }))
        .await;
    assert!(broken.starts_with("BibTeX parse error:"), "{broken}");
}

#[tokio::test]
async fn audit_bibliography_uses_local_library_flags_first_without_calling_external_providers() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_audit_local_first");
    let mock = MockServer::start().await;
    let clean = "10.1038/187493a0";
    let retracted = "10.1000/retracted.local";
    let unchecked = "10.9999/not-in-local";

    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authenticated": true,
            "plan": "academic",
            "lookups_remaining": 500,
            "lookups_limit": 500
        })))
        .expect(1)
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/library/flags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [{
                "id": format!("doi:{retracted}"),
                "title": "A locally retracted paper",
                "notices": [{
                    "kind": "retraction",
                    "doi": "10.5555/local-ret-notice",
                    "date": "2024-03-15"
                }]
            }],
            "clean": [format!("doi:{clean}")],
            "unchecked": [format!("doi:{unchecked}")]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    // Local-corpus hits must NEVER dial doi.org, Crossref, or DataCite.
    for doi in [clean, retracted] {
        Mock::given(method("GET"))
            .and(path(doi_http_path("/handles", doi)))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path(doi_http_path("/works", doi)))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path(doi_http_path("/dois", doi)))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
    }

    // Only the unchecked DOI falls back to doi.org handles check.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", unchecked)))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "responseCode": 100
        })))
        .expect(1)
        .mount(&mock)
        .await;

    mount_doi_lookup(&mock, clean, "Stimulated Optical Radiation in Ruby", 1960).await;
    mount_doi_lookup(&mock, retracted, "A locally retracted paper", 2020).await;

    let bib = r#"
@article{clean,
  title = {Stimulated Optical Radiation in Ruby},
  year = {1960},
  doi = {10.1038/187493a0}
}
@article{pulled,
  title = {A locally retracted paper},
  year = {2020},
  doi = {10.1000/retracted.local}
}
@article{ghost,
  title = {Never registered},
  year = {2024},
  doi = {10.9999/not-in-local}
}
"#;
    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: bib.into(),
        }))
        .await;

    assert!(
        result.starts_with("Audited 3 entries, 3 with a DOI.\n1 OK, 1 RETRACTED, 1 BROKEN."),
        "{result}"
    );
    assert!(
        result.contains("clean | OK | doi:10.1038/187493a0 | Stimulated Optical Radiation in Ruby"),
        "{result}"
    );
    assert!(
        result.contains("retracted by doi:10.5555/local-ret-notice on 2024-03-15"),
        "{result}"
    );
    assert!(
        result.contains("ghost | BROKEN | doi:10.9999/not-in-local | not registered at doi.org"),
        "{result}"
    );
}

#[tokio::test]
async fn audit_bibliography_falls_back_cleanly_when_library_flags_is_unavailable() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_audit_flags_503");
    let mock = MockServer::start().await;
    let doi = "10.1038/187493a0";

    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "authenticated": true,
            "plan": "academic",
            "lookups_remaining": 100,
            "lookups_limit": 500
        })))
        .expect(1)
        .mount(&mock)
        .await;

    Mock::given(method("GET"))
        .and(path("/api/v1/library/flags"))
        .respond_with(ResponseTemplate::new(503))
        .expect(1)
        .mount(&mock)
        .await;

    mount_registered(&mock, doi).await;
    mount_doi_lookup(&mock, doi, "Stimulated Optical Radiation in Ruby", 1960).await;
    mount_crossref(
        &mock,
        doi,
        crossref_article(
            doi,
            "Stimulated Optical Radiation in Ruby",
            "Maiman",
            1960,
            "Nature",
        ),
    )
    .await;

    let result = test_server(&mock.uri())
        .with_providers(mock.uri())
        .audit_bibliography(Parameters(AuditBibliographyArgs {
            content: "@article{clean, title={Stimulated Optical Radiation in Ruby}, author={Maiman, Theodore H.}, year={1960}, journal={Nature}, doi={10.1038/187493a0}}".into(),
        }))
        .await;

    assert!(
        result.starts_with("Audited 1 entries, 1 with a DOI.\n1 OK."),
        "{result}"
    );
}

#[tokio::test]
async fn inspect_doi_uses_local_library_flags_first_when_authenticated() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_inspect_local_first");
    let mock = MockServer::start().await;
    let clean = "10.1038/187493a0";
    let missing = "10.9999/not-in-local-inspect";

    Mock::given(method("GET"))
        .and(path("/api/v1/library/flags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [],
            "clean": [format!("doi:{clean}")],
            "unchecked": [format!("doi:{missing}")]
        })))
        .expect(2)
        .mount(&mock)
        .await;

    // Local hit must NEVER call doi.org, Crossref, or DataCite.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", clean)))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", clean)))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/dois", clean)))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&mock)
        .await;
    mount_doi_lookup(&mock, clean, "Stimulated Optical Radiation in Ruby", 1960).await;

    // Local miss falls back to doi.org handles check.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", missing)))
        .respond_with(ResponseTemplate::new(404).set_body_json(serde_json::json!({
            "responseCode": 100
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri()).with_providers(mock.uri());
    let local_hit = server.inspect_doi(clean).await;
    match local_hit {
        crate::bib_audit::DoiOutcome::Resolved {
            provider,
            provider_error,
            corpus_notices,
            ..
        } => {
            assert!(provider.is_none());
            assert!(provider_error.is_none());
            assert_eq!(corpus_notices, Some(Vec::new()));
        }
        other => panic!("expected local Resolved outcome, got {other:?}"),
    }

    let miss = server.inspect_doi(missing).await;
    match miss {
        crate::bib_audit::DoiOutcome::Broken(reason) => {
            assert_eq!(reason, crate::bib_audit::BROKEN_NOT_REGISTERED);
        }
        other => panic!("expected Broken fallback outcome, got {other:?}"),
    }
}

#[tokio::test]
async fn inspect_doi_normalizes_uppercase_and_preserves_local_notices_on_lookup_miss() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_inspect_case_preserve");
    let mock = MockServer::start().await;
    let raw = "10.1038/MIXED.Case";
    let normalized = "10.1038/mixed.case";

    Mock::given(method("GET"))
        .and(path("/api/v1/library/flags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [{
                "id": format!("doi:{normalized}"),
                "title": "Mixed Case Paper",
                "notices": [{
                    "kind": "retraction",
                    "doi": "10.5555/ret-mixed",
                    "date": "2025-02-01"
                }]
            }],
            "clean": [],
            "unchecked": []
        })))
        .expect(1)
        .mount(&mock)
        .await;

    // Local lookup misses with 404; must NOT be called a second time on fallback.
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(404).set_body_string("not found"))
        .expect(1)
        .mount(&mock)
        .await;

    // External fallback confirms registration and returns clean Crossref metadata.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", normalized)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", normalized)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "message": {
                "DOI": normalized,
                "title": ["Mixed Case Paper"],
                "type": "journal-article"
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri()).with_providers(mock.uri());
    match server.inspect_doi(raw).await {
        crate::bib_audit::DoiOutcome::Resolved {
            provider,
            corpus_notices,
            ..
        } => {
            assert!(provider.is_some());
            let notices = corpus_notices.expect("local retraction notice must survive fallback");
            assert_eq!(notices.len(), 1);
            assert_eq!(notices[0].kind, crate::bib_audit::NoticeKind::Retraction);
            assert_eq!(notices[0].doi.as_deref(), Some("10.5555/ret-mixed"));
        }
        other => panic!("expected Resolved with preserved local notices, got {other:?}"),
    }
}

#[tokio::test]
async fn inspect_doi_falls_back_when_library_flags_item_has_only_unknown_notice_kind() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_inspect_unknown_kind");
    let mock = MockServer::start().await;
    let doi = "10.1038/unknown.kind";

    Mock::given(method("GET"))
        .and(path("/api/v1/library/flags"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "items": [{
                "id": format!("doi:{doi}"),
                "title": "Future Notice Paper",
                "notices": [{"kind": "future-notice-kind", "doi": "10.5555/future"}]
            }],
            "clean": [format!("doi:{doi}")],
            "unchecked": []
        })))
        .expect(1)
        .mount(&mock)
        .await;

    // Must fall back externally rather than treating the unrecognized flag as clean.
    Mock::given(method("GET"))
        .and(path(doi_http_path("/handles", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1
        })))
        .expect(1)
        .mount(&mock)
        .await;
    mount_doi_lookup(&mock, doi, "Future Notice Paper", 2025).await;
    Mock::given(method("GET"))
        .and(path(doi_http_path("/works", doi)))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "message": {
                "DOI": doi,
                "title": ["Future Notice Paper"],
                "type": "journal-article"
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri()).with_providers(mock.uri());
    match server.inspect_doi(doi).await {
        crate::bib_audit::DoiOutcome::Resolved {
            provider,
            corpus_notices,
            ..
        } => {
            assert!(provider.is_some(), "external provider must be consulted");
            assert!(
                corpus_notices.is_none(),
                "unrecognized item must not be recorded as clean corpus_notices"
            );
        }
        other => panic!("expected external Resolved fallback, got {other:?}"),
    }
}

#[tokio::test]
async fn test_verify_references_retries_transient_lookup_failure() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains("10.1038/retry"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_string("Lookup service temporarily unavailable."),
        )
        .up_to_n_times(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains("10.1038/retry"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/retry",
            "title": "Recovered Paper"
        })))
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test_verify_retry");
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/retry".into()],
            ..Default::default()
        }))
        .await;

    assert!(result.contains("VALID 10.1038/retry : Recovered Paper"));
    assert!(!result.contains("TEMPORARY ERROR"));
}

#[tokio::test]
async fn test_verify_references_preserves_rate_limit_status() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(429).set_body_string(format!(
            "Daily limit reached ({}/day). Resets in 5h.",
            crate::constants::FREE_DAILY_LOOKUPS
        )))
        .expect(1)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test_verify_rate_limit");
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/187493a0".into()],
            ..Default::default()
        }))
        .await;
    assert!(result.starts_with("RATE LIMITED 10.1038/187493a0 :"));
    assert!(!result.contains("INVALID"));
}

#[tokio::test]
async fn batch_format_stops_after_exact_doi_rate_limit() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "academic",
            "lookups_remaining": 100,
            "lookups_limit": 1000
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains("10.9999/mcp-rate-limit-contract"))
        .respond_with(ResponseTemplate::new(429).set_body_string("Daily limit reached"))
        .expect(1)
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_batch_rate_limit_contract");
    let s = test_server(&mock.uri());
    let result = s
        .batch_format(Parameters(crate::tool_args::BatchArgs {
            citations: vec!["10.9999/mcp-rate-limit-contract".into()],
            style: default_style(),
            locale: "en-US".into(),
            use_live_queries: true,
        }))
        .await;

    assert!(result.contains("RATE LIMITED 10.9999/mcp-rate-limit-contract"));
    assert!(!result.contains("Not found"));
}

#[tokio::test]
async fn test_verify_references_preserves_mixed_statuses() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains("10.1038/good"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/good",
            "title": "Good Paper"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains("10.1038/slow"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_string("Lookup service temporarily unavailable."),
        )
        .mount(&mock)
        .await;

    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test_verify_mixed");
    let s = test_server(&mock.uri());
    let result = s
        .verify_references(Parameters(VerifyArgs {
            dois: vec!["10.1038/good".into(), "10.1038/slow".into()],
            ..Default::default()
        }))
        .await;

    assert!(result.contains("VALID 10.1038/good : Good Paper"));
    assert!(result.contains("TEMPORARY ERROR 10.1038/slow :"));
    assert!(!result.contains("INVALID 10.1038/slow"));
}

#[tokio::test]
async fn test_resolve_query_to_metadata_prefers_resolve_paper() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "paper": {
                "title": "Shifting Balance in Evolution",
                "doi": "10.1093/genetics/16.2.97"
            }
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let metadata = s
        .resolve_query_to_metadata("Wright 1931 genetics shifting balance", false)
        .await
        .expect("resolve")
        .expect("metadata");

    assert_eq!(metadata["doi"].as_str(), Some("10.1093/genetics/16.2.97"));
    assert_eq!(
        metadata["title"].as_str(),
        Some("Shifting Balance in Evolution")
    );
}

#[tokio::test]
async fn test_resolve_query_to_metadata_accepts_verified_candidate_list() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "match_type": "candidate_list",
            "verification": { "status": "verified", "confidence": 0.97 },
            "candidates": [
                {
                    "metadata": {
                        "title": "EVOLUTION IN MENDELIAN POPULATIONS",
                        "doi": "10.1093/genetics/16.2.97"
                    }
                }
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        // The ranker is consulted on every free-text resolve now, so the
        // resolver's answer can be checked against a ranked candidate
        // set instead of being taken on its own word. An empty ranking
        // cannot overrule it, so the outcome below is unchanged.
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let metadata = s
        .resolve_query_to_metadata("Wright 1931 genetics shifting balance", false)
        .await
        .expect("resolve")
        .expect("metadata");

    assert_eq!(metadata["doi"].as_str(), Some("10.1093/genetics/16.2.97"));
}

#[tokio::test]
async fn test_add_to_collection_accepts_verified_candidate_list() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "My References", "entry_count": 0}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "match_type": "candidate_list",
            "verification": { "status": "verified", "confidence": 0.97 },
            "candidates": [
                {
                    "metadata": {
                        "title": "EVOLUTION IN MENDELIAN POPULATIONS",
                        "doi": "10.1093/genetics/16.2.97",
                        "journal": "Genetics",
                        "date": { "year": 1931 }
                    }
                }
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-1/entries"))
        .respond_with(ResponseTemplate::new(200))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .add_to_collection(Parameters(AddToCollectionArgs {
            collection: "My References".into(),
            query: "Wright 1931 genetics shifting balance".into(),
            use_live_queries: false,
        }))
        .await;

    assert!(result.contains("Added to My References"));
    assert!(!result.contains("Ambiguous match"));
}

#[tokio::test]
async fn test_add_to_collection_surfaces_ambiguous_candidates() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "My References", "entry_count": 0}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "match_type": "candidate_list",
            "candidates": [
                {
                    "metadata": {
                        "title": "Shifting Balance in Evolution",
                        "doi": "10.1093/genetics/16.2.97",
                        "journal": "Genetics",
                        "date": { "year": 1931 }
                    }
                },
                {
                    "metadata": {
                        "title": "Another Wright Paper",
                        "doi": "10.1093/genetics/16.2.98",
                        "journal": "Genetics",
                        "date": { "year": 1932 }
                    }
                }
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-1/entries"))
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .add_to_collection(Parameters(AddToCollectionArgs {
            collection: "My References".into(),
            query: "Wright 1931 genetics shifting balance".into(),
            use_live_queries: false,
        }))
        .await;

    assert!(result.contains("Ambiguous match"));
    assert!(result.contains("Shifting Balance in Evolution"));
    assert!(result.contains("10.1093/genetics/16.2.97"));
}

#[tokio::test]
async fn test_batch_add_to_collection_prefers_resolve_for_free_text() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "col-1",
            "name": "RuhiMastersThesis"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "paper": {
                "title": "Shifting Balance in Evolution",
                "doi": "10.1093/genetics/16.2.97"
            }
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        // The ranker is consulted on every free-text resolve now, so the
        // resolver's answer can be checked against a ranked candidate
        // set instead of being taken on its own word. An empty ranking
        // cannot overrule it, so the outcome below is unchanged.
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-1/entries/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "RuhiMastersThesis".into(),
            queries: vec!["Wright 1931 genetics shifting balance".into()],
            use_live_queries: false,
        }))
        .await;

    assert!(result.contains("Added 1 to 'RuhiMastersThesis'"));
    assert!(!result.contains("Could not resolve"));
}

/// `batch_add_to_collection` auto-creates a missing target collection and
/// accepts a mixed DOI plus free-text query batch.
#[tokio::test]
async fn test_batch_add_to_collection_auto_creates_for_mixed_queries() {
    let mock = MockServer::start().await;

    // Collection does not exist yet.
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        .expect(1)
        .mount(&mock)
        .await;

    // Create succeeds and returns the new id.
    Mock::given(method("POST"))
        .and(path("/api/v1/collections"))
        .and(body_string_contains("amsel-literature-survey"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "col-amsel",
            "name": "amsel-literature-survey"
        })))
        .expect(1)
        .mount(&mock)
        .await;

    // DOI lookup path for the one DOI query.
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "title": "Doi Paper",
            "doi": "10.1000/demo"
        })))
        .mount(&mock)
        .await;

    // Free-text resolve path returns a verified paper for everything except
    // the last query, which we leave to fall through so we also cover the
    // partial-success diagnostics branch.
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains("Wright"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "paper": {
                "title": "Shifting Balance in Evolution",
                "doi": "10.1093/genetics/16.2.97"
            }
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains("Fisher"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "paper": {
                "title": "The Genetical Theory of Natural Selection",
                "doi": "10.5962/bhl.title.27468"
            }
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains("Haldane"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "paper": {
                "title": "The Causes of Evolution",
                "doi": "10.1515/9781400882588"
            }
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains("Kimura"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "paper": {
                "title": "The Neutral Theory of Molecular Evolution",
                "doi": "10.1017/CBO9780511623486"
            }
        })))
        .mount(&mock)
        .await;
    // Unresolvable free-text query: resolve returns no candidates and the
    // reverse fallback returns nothing either.
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .and(body_string_contains("qwertyzzz"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "candidates": []
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        .mount(&mock)
        .await;

    // Batch add endpoint should be hit with all resolved entries.
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-amsel/entries/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 5,
            "duplicates_skipped": 0
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "amsel-literature-survey".into(),
            queries: vec![
                "10.1000/demo".into(),
                "Wright 1931 genetics shifting balance".into(),
                "Fisher 1930 genetical theory".into(),
                "Haldane 1932 causes of evolution".into(),
                "Kimura 1983 neutral theory".into(),
                "qwertyzzz nothing matches this".into(),
            ],
            use_live_queries: false,
        }))
        .await;

    assert!(
        result.contains("Added 5 to 'amsel-literature-survey'"),
        "expected auto-create + 5 added, got: {result}"
    );
    assert!(
        !result.contains("Failed to create collection"),
        "must not surface generic create failure, got: {result}"
    );
    assert!(
        result.contains("Unresolved:"),
        "expected partial-success diagnostics, got: {result}"
    );
}

/// An "unresolved" line repeats the start of the citation. Cut by bytes, the
/// line below ends inside the "é" and the tool panicked instead of answering.
#[tokio::test]
async fn an_unresolved_citation_with_accents_is_reported_by_every_batch_tool() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "Lab", "entry_count": 0}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "candidates": []
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        .mount(&mock)
        .await;

    let citation = "Moreau. Sur la conduction de la chaleur dans les cristaux réfractaires";
    assert!(!citation.is_char_boundary(60));
    let start = "Moreau. Sur la conduction de la chaleur dans les cristaux ré";

    let server = test_server(&mock.uri());
    let formatted = server
        .batch_format(Parameters(BatchArgs {
            citations: vec![citation.into()],
            style: "apa".into(),
            locale: "en-US".into(),
            use_live_queries: false,
        }))
        .await;
    assert_eq!(
        formatted,
        format!("No citations resolved.\n[1] Not found: {start}")
    );
    let added = server
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "Lab".into(),
            queries: vec![citation.into()],
            use_live_queries: false,
        }))
        .await;
    assert_eq!(
        added,
        format!("No citations resolved.\n[1] Could not resolve: {start}")
    );
    let imported = server
        .import_bibliography(Parameters(ImportBibliographyArgs {
            content: citation.into(),
            collection: None,
            format: "plaintext".into(),
            style: None,
            locale: "en-US".into(),
        }))
        .await;
    assert_eq!(
        imported,
        format!("No citations resolved.\n[1] Could not resolve: {start}")
    );
}

/// A record as the service returns it.
fn work(title: &str, family: &str, year: i64, doi: &str) -> serde_json::Value {
    serde_json::json!({
        "title": title,
        "authors": [{"family": family}],
        "date": {"year": year},
        "doi": doi,
    })
}

/// The collection "Lab", and one answer of `/resolve` and `/reverse` for
/// every citation.
async fn mount_search(mock: &MockServer, resolved: serde_json::Value, ranking: serde_json::Value) {
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "Lab", "entry_count": 0}
        ])))
        .mount(mock)
        .await;
    for (route, answer) in [("/api/v1/resolve", resolved), ("/api/v1/reverse", ranking)] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200).set_body_json(answer))
            .mount(mock)
            .await;
    }
}

/// A search has a first row for any text. The tools took it, so a reference
/// nobody wrote came back as a real book with a real DOI.
#[tokio::test]
async fn an_invented_reference_is_not_given_the_record_of_another_work() {
    let mock = MockServer::start().await;
    let book = work(
        "William Petty and the Ambitions of Political Arithmetick",
        "McCormick",
        2009,
        "10.5555/petty",
    );
    let row = serde_json::json!({"score": 179.0, "metadata": book});
    mount_search(
        &mock,
        serde_json::json!({
            "match_type": "candidate_list",
            "verification": {"status": "ambiguous"},
            "paper": book,
            "candidates": [row],
        }),
        serde_json::json!([row]),
    )
    .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{"index": 0, "status": "ok", "paper": book}]
        })))
        .mount(&mock)
        .await;
    // Nothing is formatted, stored, or compared for it.
    for route in [
        "/api/v1/format",
        "/api/v1/collections/col-1/entries",
        "/api/v1/collections/col-1/entries/batch",
        "/api/v1/collections/col-1/check-duplicates",
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
    }

    let citation = "Smith A, Jones B. The secret life of neural networks in modern poetry. 2021";
    let closest = "William Petty and the Ambitions of Political Arithmetick (McCormick, 2009) doi:10.5555/petty";
    let refused = format!(
        "No confident match for: Smith A, Jones B. The secret life of neural networks in mode. \
         Closest record: {closest}. If that is the work, pass its DOI."
    );
    let unresolved = format!("No citations resolved.\n[1] {refused}");

    let server = test_server(&mock.uri());
    let formatted = server
        .batch_format(Parameters(BatchArgs {
            citations: vec![citation.into()],
            style: "apa".into(),
            locale: "en-US".into(),
            use_live_queries: false,
        }))
        .await;
    assert_eq!(formatted, unresolved);
    let added = server
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "Lab".into(),
            queries: vec![citation.into()],
            use_live_queries: false,
        }))
        .await;
    assert_eq!(added, unresolved);
    let imported = server
        .import_bibliography(Parameters(ImportBibliographyArgs {
            content: citation.into(),
            collection: Some("Lab".into()),
            format: "plaintext".into(),
            style: None,
            locale: "en-US".into(),
        }))
        .await;
    assert_eq!(imported, unresolved);
    let duplicates = server
        .check_duplicates(Parameters(CheckDuplicatesArgs {
            collection: "Lab".into(),
            query: citation.into(),
            use_live_queries: false,
        }))
        .await;
    assert_eq!(duplicates, refused);
    let one = server
        .add_to_collection(Parameters(AddToCollectionArgs {
            collection: "Lab".into(),
            query: citation.into(),
            use_live_queries: false,
        }))
        .await;
    assert!(one.starts_with("Ambiguous match for "), "{one}");
    assert!(one.contains("doi:10.5555/petty"), "{one}");
    let resolved = server
        .batch_resolve(Parameters(BatchResolveArgs {
            citations: vec![citation.into()],
            use_live_queries: false,
        }))
        .await;
    assert_eq!(
        resolved,
        format!("1. NO CONFIDENT MATCH | {citation} | closest record: {closest}")
    );
}

/// Two records can carry one title and one DOI. The resolver calls the one by
/// another author verified, and it was taken without a word.
#[tokio::test]
async fn a_record_by_another_author_gives_way_to_the_cited_one_or_is_marked() {
    let citation = "Vaswani et al. Attention is all you need. NeurIPS 2017";
    let title = "Attention Is All You Need";
    let doi = "10.48550/arxiv.1706.03762";
    let chapter = work(title, "Bishop", 2017, doi);
    let cited = work(title, "Vaswani", 2017, doi);
    let resolved = serde_json::json!({
        "match_type": "exact",
        "verification": {"status": "verified", "confidence": 1.0},
        "paper": chapter,
        "candidates": [{"score": 10000.0, "metadata": chapter}],
    });
    let doubt = "matched Attention Is All You Need (Bishop, 2017) doi:10.48550/arxiv.1706.03762: \
                 its first author, Bishop, is not in the citation";
    for (ranking, taken, doubt) in [
        (
            serde_json::json!([{"score": 10000.0, "metadata": cited}]),
            "Vaswani",
            None,
        ),
        (serde_json::json!([]), "Bishop", Some(doubt)),
    ] {
        let mock = MockServer::start().await;
        mount_search(&mock, resolved.clone(), ranking).await;
        for (route, answer) in [
            (
                "/api/v1/collections/col-1/entries",
                serde_json::json!({"id": "entry-1"}),
            ),
            (
                "/api/v1/collections/col-1/entries/batch",
                serde_json::json!({"added": 1, "duplicates_skipped": 0}),
            ),
            (
                "/api/v1/format",
                serde_json::json!({"entries": [{"intext_plain": "[1]", "bib_plain": "An entry."}]}),
            ),
        ] {
            Mock::given(method("POST"))
                .and(path(route))
                .and(body_string_contains(taken))
                .respond_with(ResponseTemplate::new(200).set_body_json(answer))
                .expect(1)
                .mount(&mock)
                .await;
        }
        let after = |lead: &str| doubt.map_or(String::new(), |doubt| format!("{lead}{doubt}"));

        let server = test_server(&mock.uri());
        let one = server
            .add_to_collection(Parameters(AddToCollectionArgs {
                collection: "Lab".into(),
                query: citation.into(),
                use_live_queries: false,
            }))
            .await;
        assert_eq!(one, format!("Added to Lab: {title}{}", after("\nCheck: ")));
        let added = server
            .batch_add_to_collection(Parameters(BatchAddArgs {
                collection: "Lab".into(),
                queries: vec![citation.into()],
                use_live_queries: false,
            }))
            .await;
        assert_eq!(
            added,
            format!(
                "Added 1 to 'Lab', 0 duplicates skipped{}",
                after("\n\nCheck:\n[1] ")
            )
        );
        let formatted = server
            .batch_format(Parameters(BatchArgs {
                citations: vec![citation.into()],
                style: "apa".into(),
                locale: "en-US".into(),
                use_live_queries: false,
            }))
            .await;
        assert_eq!(
            formatted,
            format!("[1] An entry.{}", after("\n\n*** Check ***\n[1] "))
        );
        let imported = server
            .import_bibliography(Parameters(ImportBibliographyArgs {
                content: citation.into(),
                collection: None,
                format: "plaintext".into(),
                style: None,
                locale: "en-US".into(),
            }))
            .await;
        assert!(
            imported.starts_with("Resolved 1 of 1 citations."),
            "{imported}"
        );
        assert!(imported.contains(taken), "{imported}");
        assert!(imported.ends_with(&after("\n\nCheck:\n[1] ")), "{imported}");
        assert_eq!(imported.contains("Check:"), doubt.is_some(), "{imported}");
    }
}

/// The client of a panicked call waited for a result until its own timeout.
#[tokio::test]
async fn a_tool_that_panics_still_answers() {
    let broken = async {
        if true {
            panic!("byte index 60 is not a char boundary");
        }
        Ok::<_, rmcp::ErrorData>("never reached")
    };
    let error = answer_a_panic("batch_format", broken)
        .await
        .expect_err("a panic is reported");
    assert_eq!(error.code, ErrorCode::INTERNAL_ERROR);
    assert!(error.message.starts_with("batch_format stopped"), "{error}");
    assert!(!error.message.contains("char boundary"), "{error}");

    let fine = answer_a_panic("batch_format", async { Ok("the answer") }).await;
    assert_eq!(fine.expect("no panic"), "the answer");
}

/// Regression guard: `resolve_or_create_collection` must not swallow a
/// 5xx on the LIST step with a misleading "Failed to create collection"
/// after blindly retrying CREATE. It must surface the original list error
/// so operators can see what actually broke.
#[tokio::test]
async fn test_resolve_or_create_collection_propagates_list_failure() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(503).set_body_json(serde_json::json!({
            "message": "collections backend unavailable"
        })))
        .mount(&mock)
        .await;
    // No CREATE mock on purpose: if the code incorrectly falls through to
    // CREATE the call will 404 from wiremock and the assertion below will
    // still catch the wrong error prefix.

    let s = test_server(&mock.uri());
    let err = s
        .resolve_or_create_collection("amsel-literature-survey")
        .await
        .expect_err("should propagate list failure");
    assert!(
        err.contains("Failed to list collections"),
        "expected list failure to propagate, got: {err}"
    );
    assert!(
        !err.contains("Failed to create collection"),
        "must not mask list failure with create error, got: {err}"
    );
}

#[tokio::test]
async fn test_expand_journal_success() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/journal/expand"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "abbreviation": "JACS",
            "full_name": "Journal of the American Chemical Society",
            "found": true
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .expand_journal(Parameters(ExpandJournalArgs {
            abbreviation: "JACS".into(),
        }))
        .await;
    assert!(result.contains("Journal of the American Chemical Society"));
}

#[tokio::test]
async fn test_expand_journal_not_found() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/journal/expand"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "abbreviation": "XYZ",
            "full_name": null,
            "found": false
        })))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .expand_journal(Parameters(ExpandJournalArgs {
            abbreviation: "XYZ".into(),
        }))
        .await;
    assert!(result.contains("No expansion found"));
}

#[tokio::test]
async fn test_error_detail_surfaces_plan_gating() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-123/entries"))
        .respond_with(ResponseTemplate::new(403).set_body_json(serde_json::json!({
            "error": "plan_required",
            "message": "This feature requires an Academic (EUR 4/mo) or Business (EUR 10/mo) plan."
        })))
        .mount(&mock)
        .await;

    // Manually call the endpoint to test error_detail
    let client = reqwest::Client::new();
    let resp = client
        .post(format!("{}/api/v1/collections/col-123/entries", mock.uri()))
        .json(&serde_json::json!({"metadata": {}}))
        .send()
        .await
        .unwrap();
    let detail = error_detail(resp).await;
    assert!(detail.contains("Academic"));
    assert!(detail.contains("EUR 4/mo"));
}

#[tokio::test]
async fn batch_format_forwards_the_caller_locale_to_the_format_api() {
    let mock = MockServer::start().await;
    let doi = "10.5555/batch.locale.1";
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": "Un article à formater en français",
            "authors": [{"family": "Dupont", "given": "A."}],
            "date": {"year": 2026}
        })))
        .expect(1)
        .mount(&mock)
        .await;
    // The single /api/v1/format call must carry `"locale":"fr-FR"`,
    // the value the caller passed to batch_format. The old path
    // hard-coded en-US and ignored the arg.
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .and(body_string_contains(r#""locale":"fr-FR""#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "entries": [{"intext_plain": "(Dupont, 2026)", "bib_plain": "Dupont. Article."}]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .batch_format(Parameters(crate::tool_args::BatchArgs {
            citations: vec![doi.into()],
            style: "apa".into(),
            locale: "fr-FR".into(),
            use_live_queries: false,
        }))
        .await;

    assert!(out.contains("Dupont"), "{out}");
}

#[tokio::test]
async fn format_citation_renders_bibtex_from_the_record_without_calling_the_format_api() {
    let mock = MockServer::start().await;
    let doi = "10.5555/format.bibtex.1";
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": "A record rendered as BibTeX",
            "entry_type": "journal-article",
            "authors": [{"family": "Example", "given": "A."}],
            "date": {"year": 2026},
            "journal": "Journal of Synthetic Fixtures",
            "volume": "12",
            "issue": "3",
            "pages": "101-115",
            "publisher": "Example Press"
        })))
        .expect(1)
        .mount(&mock)
        .await;
    // /api/v1/format is NOT called for bibtex: the entry is rendered
    // in-process from the merged record.
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .format_citation(Parameters(FormatArgs {
            doi: doi.into(),
            style: "apa".into(),
            locale: "en-US".into(),
            format: "bibtex".into(),
        }))
        .await;

    assert!(text.contains("@article{"), "{text}");
    assert!(text.contains("A record rendered as"), "{text}");
    assert!(text.contains("Example"), "{text}");
    assert!(text.contains("doi = {10.5555/format.bibtex.1"), "{text}");
    assert!(text.contains("volume = {12}"), "{text}");
    assert!(text.contains("pages = {101--115}"), "{text}");
}

#[tokio::test]
async fn format_citation_bibtex_always_writes_the_requested_doi_even_if_the_record_omits_it() {
    let mock = MockServer::start().await;
    let doi = "10.5555/bibtex.doi.seed.1";
    // The OokCite body returns a record with every field except
    // `doi`, which the registrar sometimes omits when the stored
    // row was imported from a .bib without one. The renderer used
    // to emit `@article` without `doi = {...}`, so an agent could
    // not round-trip the entry back to a DOI.
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "title": "A record that does not store the DOI itself",
            "authors": [{"family": "Example", "given": "A."}],
            "date": {"year": 2026}
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .format_citation(Parameters(FormatArgs {
            doi: doi.into(),
            style: "apa".into(),
            locale: "en-US".into(),
            format: "bibtex".into(),
        }))
        .await;

    assert!(text.contains("@article{"), "{text}");
    assert!(
        text.contains(&format!("doi = {{{doi}")),
        "requested DOI was dropped from the BibTeX entry: {text}"
    );
}

#[tokio::test]
async fn format_citation_renders_ris_from_the_record() {
    let mock = MockServer::start().await;
    let doi = "10.5555/format.ris.1";
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": "A record exported as RIS",
            "entry_type": "journal-article",
            "authors": [
                {"family": "Example", "given": "A."},
                {"family": "Second", "given": "B."}
            ],
            "date": {"year": 2026},
            "journal": "Journal of Synthetic Fixtures",
            "volume": "5",
            "issue": "2",
            "pages": "7-21",
            "publisher": "Example Press"
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .format_citation(Parameters(FormatArgs {
            doi: doi.into(),
            style: "apa".into(),
            locale: "en-US".into(),
            format: "ris".into(),
        }))
        .await;

    assert!(text.starts_with("TY  - JOUR"), "{text}");
    assert!(text.contains("TI  - A record exported as RIS"), "{text}");
    assert!(text.contains("AU  - Example, A."), "{text}");
    assert!(text.contains("AU  - Second, B."), "{text}");
    assert!(text.contains("PY  - 2026"), "{text}");
    assert!(
        text.contains("JO  - Journal of Synthetic Fixtures"),
        "{text}"
    );
    assert!(text.contains("VL  - 5"), "{text}");
    assert!(text.contains("IS  - 2"), "{text}");
    assert!(text.contains("SP  - 7"), "{text}");
    assert!(text.contains("EP  - 21"), "{text}");
    assert!(text.contains("DO  - 10.5555/format.ris.1"), "{text}");
    assert!(text.trim_end().ends_with("ER  -"), "{text}");
}

#[tokio::test]
async fn format_citation_forwards_the_caller_locale_to_the_format_api() {
    let mock = MockServer::start().await;
    let doi = "10.5555/format.locale.1";
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": doi,
            "title": "A paper in French format",
            "authors": [{"family": "Dupont", "given": "A."}],
            "date": {"year": 2026}
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .and(body_string_contains(r#""locale":"fr-FR""#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plain": "Dupont, A. (2026). Un article.",
            "citations": [{"plain": "(Dupont, 2026)"}]
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .format_citation(Parameters(FormatArgs {
            doi: doi.into(),
            style: "apa".into(),
            locale: "fr-FR".into(),
            format: "csl".into(),
        }))
        .await;

    assert!(text.contains("Dupont"), "{text}");
    assert!(text.contains("In-text: (Dupont, 2026)"), "{text}");
}

#[tokio::test]
async fn format_citation_refuses_an_unknown_format_before_a_request() {
    let mock = MockServer::start().await;
    Mock::given(wiremock::matchers::any())
        .respond_with(ResponseTemplate::new(200))
        .expect(0)
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .format_citation(Parameters(FormatArgs {
            doi: "10.5555/format.unknown.1".into(),
            style: "apa".into(),
            locale: "en-US".into(),
            format: "jsonld".into(),
        }))
        .await;

    assert!(text.starts_with("CLIENT ERROR:"), "{text}");
    assert!(text.contains("\"jsonld\""), "{text}");
}

#[tokio::test]
async fn test_format_citation_rate_limited() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(429).set_body_string(format!(
            "Daily limit reached ({}/day). Resets in 5h.",
            crate::constants::FREE_DAILY_LOOKUPS
        )))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .format_citation(Parameters(FormatArgs {
            doi: "10.1038/187493a0".into(),
            style: "apa".into(),
            locale: "en-US".into(),
            format: "csl".into(),
        }))
        .await;
    assert!(result.starts_with("RATE LIMITED"));
    assert!(!result.contains("not found"));
}

#[tokio::test]
async fn test_reverse_lookup_rate_limited() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(429).set_body_string("Daily limit reached"))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "test".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;
    assert!(result.starts_with("RATE LIMITED"));
}

#[tokio::test]
async fn test_reverse_lookup_temporary_upstream_failure() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("Retry-After", "0")
                .set_body_string(
                    "Lookup service temporarily unavailable. Please try again shortly.",
                ),
        )
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "test".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;
    assert!(result.starts_with("TEMPORARY ERROR"));
    assert!(!result.contains("No matches"));
}

#[tokio::test]
async fn test_reverse_lookup_503_retries_reverse_once_without_resolve() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("Retry-After", "0")
                .set_body_string("SearchPressureError"),
        )
        .expect(2)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "candidates": []
        })))
        .expect(0)
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .reverse_lookup(Parameters(ReverseArgs {
            text: "test".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;
    assert!(result.starts_with("TEMPORARY ERROR"));
    assert!(!result.contains("No matches"));
}

#[tokio::test]
async fn test_isbn_rate_limited() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/isbn"))
        .respond_with(ResponseTemplate::new(429).set_body_string("Daily limit reached"))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .lookup_isbn(Parameters(IsbnArgs {
            isbn: "978-0-521-85629-7".into(),
        }))
        .await;
    assert!(result.starts_with("RATE LIMITED"));
}

#[tokio::test]
async fn test_no_crossref_leak_in_errors() {
    let mock = MockServer::start().await;
    // 404 should not mention CrossRef
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock)
        .await;

    let s = test_server(&mock.uri());
    let result = s
        .validate_doi(Parameters(DoiArgs {
            doi: "10.9999/fake".into(),
            ..Default::default()
        }))
        .await;
    assert!(
        !result.to_lowercase().contains("crossref"),
        "Error leaked 'CrossRef': {result}"
    );
    assert!(
        !result.to_lowercase().contains("openlibrary"),
        "Error leaked 'OpenLibrary': {result}"
    );
}

// --- usage / batch_resolve / entry-edit helpers ---

#[test]
fn usage_report_shows_daily_and_monthly_allowances() {
    let out = format_usage_report(&serde_json::json!({
        "plan": "academic",
        "authenticated": true,
        "daily": { "limit": 20000, "remaining": 19993 },
        "monthly": {
            "limit": 10000,
            "used": 12,
            "remaining": 9988,
            "allows_overage": false
        }
    }));
    assert!(out.contains("Plan: academic"), "{out}");
    assert!(
        out.contains("Daily lookups: 19993 remaining of 20000"),
        "{out}"
    );
    assert!(
        out.contains("Monthly lookups: 9988 remaining of 10000 (12 used)"),
        "{out}"
    );
    assert!(out.contains("Monthly overage: not allowed"), "{out}");
}

#[test]
fn usage_report_omits_monthly_block_when_plan_has_none() {
    let out = format_usage_report(&serde_json::json!({
        "plan": "free",
        "authenticated": false,
        "daily": { "limit": 20, "remaining": 3 },
        "monthly": serde_json::Value::Null
    }));
    assert!(out.contains("Daily lookups: 3 remaining of 20"), "{out}");
    assert!(!out.contains("Monthly"), "{out}");
    assert!(out.contains("anonymous IP limits apply"), "{out}");
}

#[test]
fn person_from_name_reads_both_author_orders() {
    assert_eq!(
        person_from_name("Goswami, Rohit"),
        serde_json::json!({"family": "Goswami", "given": "Rohit"})
    );
    assert_eq!(
        person_from_name("Rohit Goswami"),
        serde_json::json!({"family": "Goswami", "given": "Rohit"})
    );
    assert_eq!(
        person_from_name("  Jonsson  "),
        serde_json::json!({"family": "Jonsson"})
    );
    assert_eq!(
        person_from_name("Goswami,"),
        serde_json::json!({"family": "Goswami"})
    );
    assert_eq!(
        person_from_name("{IEEE Computer Society}"),
        serde_json::json!({"family": "IEEE Computer Society", "literal": true})
    );
    assert_eq!(
        person_from_name("{IEEE Computer Society},"),
        serde_json::json!({"family": "IEEE Computer Society", "literal": true})
    );
    assert_eq!(
        person_from_name("David van der Spoel"),
        serde_json::json!({"family": "Spoel", "given": "David", "prefix": "van der"})
    );
    assert_eq!(
        person_from_name("De Souza, Roger A."),
        serde_json::json!({"family": "De Souza", "given": "Roger A."})
    );
}

#[test]
fn entry_metadata_overrides_set_publication_fields_and_can_delete() {
    let current = serde_json::json!({
        "id": "kept",
        "entry_type": "techreport",
        "title": "A paper",
        "authors": [{"family": "Goswami"}],
        "journal": "ACM Press",
        "affiliation": "University",
        "editor": [{"family": "Someone"}],
        "issn": "0000-0000",
        "date": {"year": 1990, "month": 6}
    });
    let args = UpdateEntryMetadataArgs {
        collection: "Refs".into(),
        entry_id: "e1".into(),
        booktitle: Some("Proceedings of PLDI".into()),
        entry_type: Some("inproceedings".into()),
        institution: Some("IETF".into()),
        chapter: Some("1".into()),
        pages: Some("92-101".into()),
        version: Some("3.6.0".into()),
        eid: Some("134106".into()),
        number: Some("8259".into()),
        citation_key: Some("clingerHowReadFloating1990".into()),
        authors: Some(vec!["{IEEE Computer Society}".into()]),
        journal: Some(String::new()),
        clear: Some(vec!["affiliation".into(), "editor".into(), "issn".into()]),
        ..Default::default()
    };
    let merged = apply_entry_metadata_overrides(&current, &args);
    assert_eq!(merged["id"], "kept");
    assert_eq!(merged["booktitle"], "Proceedings of PLDI");
    assert_eq!(merged["entry_type"], "inproceedings");
    assert_eq!(merged["institution"], "IETF");
    assert_eq!(merged["chapter"], "1");
    assert_eq!(merged["pages"], "92-101");
    assert_eq!(merged["version"], "3.6.0");
    assert_eq!(merged["eid"], "134106");
    assert_eq!(merged["number"], "8259");
    assert_eq!(merged["citation_key"], "clingerHowReadFloating1990");
    assert!(merged.get("journal").is_none(), "{merged}");
    assert!(merged.get("affiliation").is_none(), "{merged}");
    assert!(merged.get("editor").is_none(), "{merged}");
    assert!(merged.get("issn").is_none(), "{merged}");
    assert_eq!(merged["date"]["month"], 6);
    assert_eq!(
        merged["authors"][0],
        serde_json::json!({"family": "IEEE Computer Society", "literal": true})
    );
    let locked = merged["user_fields"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|value| value.as_str())
        .collect::<Vec<_>>();
    assert!(locked.contains(&"booktitle"), "{locked:?}");
    assert!(locked.contains(&"authors"), "{locked:?}");
    assert!(!locked.contains(&"journal"), "{locked:?}");
    assert!(!locked.contains(&"affiliation"), "{locked:?}");

    let cleared = apply_entry_metadata_overrides(
        &merged,
        &UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "e1".into(),
            clear: Some(vec!["year".into(), "authors".into()]),
            ..Default::default()
        },
    );
    assert!(cleared["date"].get("year").is_none(), "{cleared}");
    assert_eq!(cleared["date"]["month"], 6);
    assert!(cleared.get("authors").is_none(), "{cleared}");
}

#[test]
fn entry_metadata_overrides_keep_untouched_fields() {
    let current = serde_json::json!({
        "id": "goswami2026",
        "entry_type": "Article",
        "title": "Wrong Title",
        "authors": [{"family": "Goswami", "given": "Rohit"}],
        "journal": "MethodsX",
        "date": {"year": 2020, "month": 4},
        "issue": "3"
    });
    let args = UpdateEntryMetadataArgs {
        collection: "Refs".into(),
        entry_id: "e1".into(),
        title: Some("Right Title".into()),
        year: Some(2026),
        ..Default::default()
    };
    let merged = apply_entry_metadata_overrides(&current, &args);
    assert_eq!(merged["title"], serde_json::json!("Right Title"));
    assert_eq!(merged["date"]["year"], serde_json::json!(2026));
    // Required fields the caller never mentioned survive the replace.
    assert_eq!(merged["id"], serde_json::json!("goswami2026"));
    assert_eq!(merged["entry_type"], serde_json::json!("Article"));
    assert_eq!(merged["journal"], serde_json::json!("MethodsX"));
    assert_eq!(merged["issue"], serde_json::json!("3"));
    // Month is part of the same DateValue and must not be dropped by a year edit.
    assert_eq!(merged["date"]["month"], serde_json::json!(4));
    assert_eq!(merged["authors"][0]["family"], serde_json::json!("Goswami"));
}

#[test]
fn batch_resolve_body_tags_every_input_as_text() {
    let body = batch_resolve_request_body(&["Einstein 1905".into(), "10.1/x".into()], true);
    let inputs = body["inputs"].as_array().expect("inputs array");
    assert_eq!(inputs.len(), 2);
    assert_eq!(inputs[0]["input"]["kind"], serde_json::json!("text"));
    assert_eq!(
        inputs[0]["input"]["text"],
        serde_json::json!("Einstein 1905")
    );
    assert_eq!(
        inputs[1]["options"]["use_live_queries"],
        serde_json::json!(true)
    );
    assert!(
        body.get("async").is_none(),
        "sync batch must not request a job: {body}"
    );
}

#[test]
fn batch_resolve_results_follow_input_order() {
    let citations = vec![
        "Goswami 2021 PRL, nucleation of sheared systems".to_string(),
        "second".to_string(),
        "third".to_string(),
    ];
    // Server returns them out of order, tagged by index; one errored and one
    // never came back at all.
    let payload = serde_json::json!({
        "results": [
            {
                "index": 2,
                "status": "error",
                "message": "no candidates"
            },
            {
                "index": 0,
                "status": "ok",
                "paper": {
                    "title": "Universal Nucleation Behavior of Sheared Systems",
                    "doi": "10.1103/physrevlett.126.195702",
                    "journal": "PRL",
                    "date": {"year": 2021},
                    "authors": [{"family": "Goswami"}]
                }
            }
        ]
    });
    let lines = format_batch_resolve_results(&citations, &payload);
    assert_eq!(lines.len(), 3);
    assert!(lines[0].starts_with("1. RESOLVED"), "{}", lines[0]);
    assert!(lines[0].contains("doi:10.1103/physrevlett.126.195702"));
    assert!(
        lines[1].starts_with("2. NO RESULT | second"),
        "{}",
        lines[1]
    );
    assert!(
        lines[2].starts_with("3. ERROR | third | no candidates"),
        "{}",
        lines[2]
    );
}

#[test]
fn batch_resolve_marks_duplicate_response_indexes_as_aligned_errors() {
    let citations = vec!["first".to_string(), "second".to_string()];
    let payload = serde_json::json!({
        "results": [
            {
                "index": 0,
                "status": "ok",
                "paper": {"title": "First response", "doi": "10.1/first"}
            },
            {
                "index": 0,
                "status": "error",
                "message": "conflicting response"
            },
            {
                "index": 1,
                "status": "ok",
                "paper": {"title": "Second response", "doi": "10.1/second"}
            }
        ]
    });

    let lines = format_batch_resolve_results(&citations, &payload);
    assert_eq!(
        lines[0],
        "1. ERROR | first | response contained duplicate result index"
    );
    assert!(
        lines[1].starts_with("2. RESOLVED | Second response"),
        "{}",
        lines[1]
    );
    assert!(!lines[0].contains("First response"));
    assert!(!lines[0].contains("conflicting response"));
}

#[tokio::test]
async fn batch_resolve_refuses_over_the_sync_limit_without_calling_the_api() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": []
        })))
        .expect(0)
        .mount(&mock)
        .await;

    let citations: Vec<String> = (0..SYNC_BATCH_RESOLVE_LIMIT + 1)
        .map(|i| format!("citation {i}"))
        .collect();
    let out = test_server(&mock.uri())
        .batch_resolve(Parameters(BatchResolveArgs {
            citations,
            use_live_queries: false,
        }))
        .await;
    assert!(out.starts_with("REFUSED"), "{out}");
    assert!(out.contains("50-input limit"), "{out}");
}

#[tokio::test]
async fn usage_reports_the_plan_from_me_usage() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "business",
            "authenticated": true,
            "daily": {"limit": 20000, "remaining": 42}
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .usage(Parameters(UsageArgs {}))
        .await;
    assert!(out.contains("Plan: business"), "{out}");
    assert!(out.contains("42 remaining of 20000"), "{out}");
}

#[tokio::test]
async fn update_entry_metadata_sends_the_merged_record() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "c1", "name": "Refs"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/c1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "c1",
            "name": "Refs",
            "entries": [{
                "id": "e1",
                "metadata": {
                    "id": "goswami2026",
                    "entry_type": "Article",
                    "title": "Wrong Title",
                    "authors": [{"family": "Goswami"}],
                    "journal": "MethodsX"
                }
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/collections/c1/entries/e1/metadata"))
        .and(body_string_contains(r#""title":"Right Title""#))
        .and(body_string_contains(r#""entry_type":"Article""#))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "e1",
            "added_at": "2026-08-14T00:00:00Z",
            "metadata": {"title": "Right Title"}
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "e1".into(),
            title: Some("Right Title".into()),
            ..Default::default()
        }))
        .await;
    assert!(out.contains("Updated entry e1"), "{out}");
    assert!(out.contains("Right Title"), "{out}");
}

#[tokio::test]
async fn update_entry_metadata_records_a_local_override() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "c1", "name": "Refs"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/c1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "c1",
            "name": "Refs",
            "entries": [{
                "id": "e1",
                "metadata": {
                    "entry_type": "Article",
                    "title": "P<scp>ACKMOL</scp>",
                    "doi": "10.1002/JCC.21224",
                    "authors": [{"family": "Martinez"}]
                }
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/collections/c1/entries/e1/metadata"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "e1",
            "metadata": {"title": "P<scp>ACKMOL</scp>"}
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri())
        .with_overrides(overrides::OverrideStore::Enabled(dir.path().to_path_buf()));
    let out = server
        .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "e1".into(),
            citation_key: Some("martinezPackmol2009".into()),
            clear: Some(vec!["url".into()]),
            ..Default::default()
        }))
        .await;
    assert!(out.contains("Updated entry e1"), "{out}");
    assert!(
        out.contains("Saved a local override for 10.1002/JCC.21224 in collection 'Refs'."),
        "{out}"
    );
    let shown = dir.path().to_string_lossy().into_owned();
    assert!(!out.contains(&shown) && !out.contains(".json"), "{out}");

    let out = server
        .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "doi:10.1002/jcc.21224".into(),
            title: Some("{PACKMOL}: A package".into()),
            local_only: true,
            ..Default::default()
        }))
        .await;
    assert!(out.contains("The server record was not changed"), "{out}");
    assert!(!out.contains(&shown) && !out.contains(".json"), "{out}");

    let store = overrides::load_from(dir.path(), "Refs").unwrap();
    let entry = &store.entries["doi:10.1002/jcc.21224"];
    assert_eq!(
        entry.fields["citation_key"].as_deref(),
        Some("martinezPackmol2009")
    );
    assert_eq!(
        entry.fields["title"].as_deref(),
        Some("{PACKMOL}: A package")
    );
    assert_eq!(entry.fields["url"], None);
}

/// GET mocks for collection "Refs" (id c1) with one entry carrying a year.
async fn mount_refs_collection(mock: &MockServer) {
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "c1", "name": "Refs"}
        ])))
        .mount(mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/c1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "c1",
            "name": "Refs",
            "entries": [{
                "id": "e1",
                "metadata": {
                    "entry_type": "Article",
                    "title": "Packmol",
                    "doi": "10.1002/jcc.21224",
                    "journal": "Journal of Computational Chemistry",
                    "date": {"year": 2009},
                    "authors": [{"family": "Martinez", "given": "L."}]
                }
            }]
        })))
        .mount(mock)
        .await;
}

fn export_args() -> ExportCollectionArgs {
    ExportCollectionArgs {
        collection: "Refs".into(),
        format: "bib".into(),
        style: "apa".into(),
        locale: "en-US".into(),
        software_entry: "software".into(),
        eid_as: "eid".into(),
        local_overrides: true,
        enrich: false,
    }
}

#[tokio::test]
async fn shared_http_server_keeps_no_local_overrides() {
    let dir = tempfile::tempdir().unwrap();
    // A file that would change the export if it were read.
    let mut planted = overrides::CollectionOverrides::new("Refs");
    planted.record(
        "doi:10.1002/jcc.21224".into(),
        &UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "e1".into(),
            citation_key: Some("leakedKey".into()),
            ..Default::default()
        },
    );
    overrides::save_to(dir.path(), "Refs", &planted).unwrap();
    let before = std::fs::read_to_string(dir.path().join("Refs.json")).unwrap();
    let _dir = EnvGuard::set("OOKCITE_OVERRIDES_DIR", dir.path().to_str().unwrap());

    let mock = MockServer::start().await;
    mount_refs_collection(&mock).await;
    Mock::given(method("PUT"))
        .and(path("/api/v1/collections/c1/entries/e1/metadata"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "e1",
            "metadata": {"title": "Packmol"}
        })))
        .expect(1)
        .mount(&mock)
        .await;

    for auth in [
        crate::inbound_auth::HttpAuthMode::Oauth,
        crate::inbound_auth::HttpAuthMode::Bearer,
    ] {
        let store = overrides::OverrideStore::for_transport(overrides::Transport::Http(auth));
        assert_eq!(store, overrides::OverrideStore::Disabled, "{auth:?}");
    }
    let server = test_server(&mock.uri()).with_overrides(overrides::OverrideStore::for_transport(
        overrides::Transport::Http(crate::inbound_auth::HttpAuthMode::Oauth),
    ));

    let out = server
        .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "e1".into(),
            citation_key: Some("otherUserKey".into()),
            local_only: true,
            ..Default::default()
        }))
        .await;
    assert!(out.contains("not kept by this shared server"), "{out}");
    assert!(out.contains("The server record was not changed"), "{out}");

    let out = server
        .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "e1".into(),
            citation_key: Some("otherUserKey".into()),
            ..Default::default()
        }))
        .await;
    assert!(out.contains("Updated entry e1"), "{out}");
    assert!(!out.contains("local override"), "{out}");

    let bib = server.export_collection(Parameters(export_args())).await;
    assert!(bib.contains("@article{"), "{bib}");
    assert!(!bib.contains("leakedKey"), "{bib}");
    let after = std::fs::read_to_string(dir.path().join("Refs.json")).unwrap();
    assert_eq!(before, after);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[tokio::test]
async fn export_skips_a_corrupt_override_file_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Refs.json"), "{\"entries\": [oops").unwrap();
    let mock = MockServer::start().await;
    mount_refs_collection(&mock).await;
    let server = test_server(&mock.uri())
        .with_overrides(overrides::OverrideStore::Enabled(dir.path().to_path_buf()));
    let bib = server.export_collection(Parameters(export_args())).await;
    assert!(
        bib.starts_with("% Warning: the local override file for collection 'Refs'"),
        "{bib}"
    );
    assert!(bib.contains("@article{"), "{bib}");
    assert!(bib.contains("year = {2009}"), "{bib}");
    let shown = dir.path().to_string_lossy().into_owned();
    assert!(!bib.contains(&shown) && !bib.contains("Refs.json"), "{bib}");
}

#[tokio::test]
async fn local_clear_removes_the_year_from_the_export() {
    let dir = tempfile::tempdir().unwrap();
    let mock = MockServer::start().await;
    mount_refs_collection(&mock).await;
    let server = test_server(&mock.uri())
        .with_overrides(overrides::OverrideStore::Enabled(dir.path().to_path_buf()));
    let out = server
        .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "e1".into(),
            clear: Some(vec!["year".into(), "journal".into()]),
            local_only: true,
            ..Default::default()
        }))
        .await;
    assert!(out.contains("Saved a local override"), "{out}");
    let bib = server.export_collection(Parameters(export_args())).await;
    assert!(bib.contains("@article{"), "{bib}");
    assert!(!bib.contains("year ="), "{bib}");
    assert!(!bib.contains("journal ="), "{bib}");
}

#[tokio::test]
async fn update_entry_metadata_refuses_an_empty_edit() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(0)
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .update_entry_metadata(Parameters(UpdateEntryMetadataArgs {
            collection: "Refs".into(),
            entry_id: "e1".into(),
            ..Default::default()
        }))
        .await;
    assert!(out.starts_with("Nothing to update."), "{out}");
}

#[tokio::test]
async fn merge_entries_refuses_when_both_references_are_the_same_entry() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "c1", "name": "Refs"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections/c1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "c1",
            "entries": [{
                "id": "e1",
                "metadata": {"title": "A paper", "doi": "10.1/x"}
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/c1/entries/e1/merge"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({})))
        .expect(0)
        .mount(&mock)
        .await;

    // Same entry reached by its opaque id and by its DOI alias.
    let out = test_server(&mock.uri())
        .merge_entries(Parameters(MergeEntriesArgs {
            collection: "Refs".into(),
            keep_entry_id: "e1".into(),
            absorb_entry_id: "10.1/x".into(),
        }))
        .await;
    assert!(out.contains("nothing to merge"), "{out}");
}

#[tokio::test]
async fn orcid_search_needs_at_least_one_filter() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orcid/search"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({"hits": []})))
        .expect(0)
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .orcid_search(Parameters(OrcidSearchArgs {
            author: Some("   ".into()),
            affiliation: None,
            orcid: None,
            limit: None,
        }))
        .await;
    assert!(out.contains("Provide at least one of"), "{out}");
}

#[tokio::test]
async fn orcid_profile_reports_a_missing_id_plainly() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/orcid/0000-0002-2393-8056"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .orcid_profile(Parameters(OrcidProfileArgs {
            orcid_id: "0000-0002-2393-8056".into(),
        }))
        .await;
    assert_eq!(out, "No ORCID profile found for 0000-0002-2393-8056.");
}

fn structured_keys(result: &CallToolResult) -> usize {
    result
        .structured_content
        .as_ref()
        .and_then(|value| value.as_object())
        .map(|object| object.len())
        .unwrap_or(0)
}

#[test]
fn promote_moves_a_structured_marker_into_structured_content_and_strips_the_text() {
    let prose = "VALID\nDOI: 10.5555/record\nTitle: X";
    let record = serde_json::json!({
        "kind": crate::work_record::WORK_RECORD_KIND,
        "doi": "10.5555/record",
        "source": "ookcite_corpus"
    });
    let wrapped = crate::work_record::append_structured_marker(prose, &record);
    let mut result = CallToolResult::success(vec![ContentBlock::text(wrapped)]);

    promote_structured_marker(&mut result);

    let text = tool_result_text(&result);
    assert!(!text.contains("OOKCITE_STRUCTURED_JSON"), "{text}");
    assert!(text.starts_with("VALID"), "{text}");
    assert!(text.contains("Title: X"), "{text}");
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], crate::work_record::WORK_RECORD_KIND);
    assert_eq!(structured["doi"], "10.5555/record");
}

#[test]
fn finish_tool_result_keeps_the_work_record_on_a_rate_limit() {
    let message = "RATE LIMITED 10.5555/env.1 : slow down (Retry-After: 45)";
    let record = crate::work_record::build_error_record("10.5555/env.1", message);
    let text = crate::work_record::append_structured_marker(message, &record);
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    finish_tool_result(&mut result);
    assert_eq!(result.is_error, Some(true));
    let shown = tool_result_text(&result);
    assert!(!shown.contains("OOKCITE_STRUCTURED_JSON"), "{shown}");
    assert!(shown.starts_with("RATE LIMITED"), "{shown}");
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], crate::work_record::WORK_RECORD_KIND);
    assert_eq!(structured["source"], "error");
    assert_eq!(structured["error"]["kind"], "rate_limited");
    assert!(!structured["error"]["message"]
        .as_str()
        .unwrap()
        .contains("OOKCITE_STRUCTURED_JSON"));
}

#[test]
fn an_upstream_failure_replaces_a_structured_object_that_is_not_a_work_record() {
    let mut result = CallToolResult::success(vec![ContentBlock::text(
        "RATE LIMITED 10.5555/env.2 : slow (Retry-After: 9)",
    )]);
    result.structured_content = Some(serde_json::json!({"kind": "other"}));
    promote_upstream_failure(&mut result);
    assert_eq!(
        result.structured_content.as_ref().unwrap()["kind"],
        "rate_limited"
    );
}

#[test]
fn promote_leaves_an_upstream_failure_payload_in_place_when_the_text_has_no_marker() {
    let mut result = CallToolResult::success(vec![ContentBlock::text(
        "RATE LIMITED: 429 Too Many Requests: Daily limit reached (Retry-After: 30)",
    )]);
    promote_upstream_failure(&mut result);
    promote_structured_marker(&mut result);
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], "rate_limited");
}

#[test]
fn promote_marks_a_rate_limit_and_keeps_the_delay() {
    let text = "RATE LIMITED 10.2/cap : 429 Too Many Requests: Daily limit (Retry-After: 75)\nCheck remaining quota";
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    promote_upstream_failure(&mut result);
    assert_eq!(result.is_error, Some(true));
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured_keys(&result), 4);
    assert_eq!(structured["kind"], "rate_limited");
    assert_eq!(structured["http_status"], 429);
    assert_eq!(structured["retry_after"], "75");
    assert_eq!(structured["message"], text);
}

#[test]
fn promote_marks_the_unavailable_ridley_inbox_as_an_error_without_a_prefix() {
    let mut result = CallToolResult::success(vec![ContentBlock::text(
        crate::ridley_library::SAVE_INBOX_UNAVAILABLE,
    )]);
    promote_upstream_failure(&mut result);

    assert_eq!(result.is_error, Some(true));
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], "ridley_save_inbox_unavailable");
    assert_eq!(structured["http_status"], 404);
    assert_eq!(
        structured["message"],
        crate::ridley_library::SAVE_INBOX_UNAVAILABLE
    );
}

#[test]
fn promote_keeps_an_http_date_and_a_malformed_delay() {
    let date = "TIMEOUT: 504 Gateway Timeout (Retry-After: Wed, 21 Oct 2015 07:28:00 GMT)";
    let mut dated = CallToolResult::success(vec![ContentBlock::text(date)]);
    promote_upstream_failure(&mut dated);
    let structured = dated.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], "timeout");
    assert_eq!(structured["http_status"], 504);
    assert_eq!(structured["retry_after"], "Wed, 21 Oct 2015 07:28:00 GMT");
    assert_eq!(structured_keys(&dated), 4);

    let mut malformed = CallToolResult::success(vec![ContentBlock::text(
        "TEMPORARY ERROR: 503 Service Unavailable (Retry-After: not-a-delay)",
    )]);
    promote_upstream_failure(&mut malformed);
    let structured = malformed.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], "temporary_error");
    assert_eq!(structured["http_status"], 503);
    assert_eq!(structured["retry_after"], "not-a-delay");
    assert_eq!(structured_keys(&malformed), 4);
}

#[test]
fn promote_keeps_a_request_timeout_status() {
    let text =
        "TIMEOUT 10.1038/request-timeout : 408 Request Timeout: request expired (Retry-After: 4)";
    let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
    promote_upstream_failure(&mut result);

    assert_eq!(result.is_error, Some(true));
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured_keys(&result), 4);
    assert_eq!(structured["kind"], "timeout");
    assert_eq!(structured["http_status"], 408);
    assert_eq!(structured["retry_after"], "4");
    assert_eq!(structured["message"], text);
}

#[test]
fn promote_leaves_a_miss_and_records_an_absent_delay_as_null() {
    let mut miss = CallToolResult::success(vec![ContentBlock::text("Not found")]);
    promote_upstream_failure(&mut miss);
    assert_eq!(miss.is_error, Some(false));
    assert!(miss.structured_content.is_none());

    let mut absent = CallToolResult::success(vec![ContentBlock::text(
        "RATE LIMITED: 429 Too Many Requests: Daily limit reached",
    )]);
    promote_upstream_failure(&mut absent);
    let structured = absent.structured_content.as_ref().unwrap();
    assert!(structured["retry_after"].is_null());
    assert_eq!(structured_keys(&absent), 4);

    let mut transport = CallToolResult::success(vec![ContentBlock::text(
        "ERROR 10.1/x : error sending request",
    )]);
    promote_upstream_failure(&mut transport);
    assert_eq!(transport.is_error, Some(true));
    let structured = transport.structured_content.as_ref().unwrap();
    assert_eq!(structured_keys(&transport), 4);
    assert_eq!(structured["kind"], "error");
    assert!(structured["http_status"].is_null());

    let mut unregistered = CallToolResult::success(vec![ContentBlock::text(
        "UNREGISTERED 10.2307/4615733: the DOI is not registered at doi.org",
    )]);
    promote_upstream_failure(&mut unregistered);
    assert_eq!(unregistered.is_error, Some(true));
    assert_eq!(
        unregistered.structured_content.as_ref().unwrap()["kind"],
        "unregistered"
    );

    let mut unresolved = CallToolResult::success(vec![ContentBlock::text("Could not resolve")]);
    promote_upstream_failure(&mut unresolved);
    assert_eq!(unresolved.is_error, Some(false));
}

#[tokio::test]
async fn resolve_query_reports_a_rate_limit_instead_of_a_miss() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "12")
                .set_body_string("Daily limit reached"),
        )
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(Vec::<serde_json::Value>::new()))
        .expect(1)
        .mount(&mock)
        .await;

    let err = test_server(&mock.uri())
        .resolve_query_to_metadata("Wright 1931 genetics shifting balance", false)
        .await
        .expect_err("rate limit");
    assert!(err.contains("RATE LIMITED"), "{err}");
    assert!(err.contains("Daily limit reached"), "{err}");
    assert!(err.contains("(Retry-After: 12)"), "{err}");
    assert!(!err.contains("Could not resolve"), "{err}");
    assert!(!err.contains("Not found"), "{err}");
}

#[tokio::test]
async fn group_cite_reports_a_lookup_rate_limit() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "9")
                .set_body_string("Daily limit reached"),
        )
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .group_cite(Parameters(GroupCiteArgs {
            dois: vec!["10.1038/group-cap".into()],
            style: "apa".into(),
        }))
        .await;
    assert!(result.contains("RATE LIMITED"), "{result}");
    assert!(result.contains("(Retry-After: 9)"), "{result}");
    assert!(!result.contains("Group citation failed"), "{result}");
    assert!(!result.contains("Failed to resolve"), "{result}");
}

async fn mount_weak_local_reverse(mock: &MockServer) {
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "metadata": {
                    "title": "Resource allocation based on redundancy models for high availability cloud",
                    "doi": "10.1007/s00607-019-00728-1",
                    "journal": "Computing"
                },
                "score": 2.0
            }
        ])))
        .expect(1)
        .mount(mock)
        .await;
}

fn live_rate_limit(seconds: &str) -> ResponseTemplate {
    ResponseTemplate::new(429)
        .insert_header("retry-after", seconds)
        .set_body_string("Live lookup quota exhausted")
}

#[tokio::test]
async fn reverse_lookup_keeps_a_live_rate_limit_over_a_weak_hit() {
    let mock = MockServer::start().await;
    mount_weak_local_reverse(&mock).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(live_rate_limit("31"))
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Attention Is All You Need Vaswani 2017".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;
    assert!(result.contains("RATE LIMITED"), "{result}");
    assert!(result.contains("Live lookup quota exhausted"), "{result}");
    assert!(result.contains("(Retry-After: 31)"), "{result}");
    assert!(
        !result.contains("Resource allocation based on redundancy models"),
        "{result}"
    );
}

#[tokio::test]
async fn reverse_lookup_reports_a_live_rate_limit_when_local_is_empty() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(live_rate_limit("32"))
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .reverse_lookup(Parameters(ReverseArgs {
            text: "A paper the corpus does not hold".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;
    assert!(result.contains("RATE LIMITED"), "{result}");
    assert!(result.contains("Live lookup quota exhausted"), "{result}");
    assert!(result.contains("(Retry-After: 32)"), "{result}");
    assert!(!result.contains("No matches"), "{result}");
}

#[tokio::test]
async fn reverse_lookup_reports_a_live_rate_limit_when_live_is_forced() {
    let mock = MockServer::start().await;
    mount_weak_local_reverse(&mock).await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(live_rate_limit("33"))
        .expect(1)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Attention Is All You Need Vaswani 2017".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: true,
        }))
        .await;
    assert!(result.contains("RATE LIMITED"), "{result}");
    assert!(result.contains("Live lookup quota exhausted"), "{result}");
    assert!(result.contains("(Retry-After: 33)"), "{result}");
    assert!(
        !result.contains("Resource allocation based on redundancy models"),
        "{result}"
    );
}

#[tokio::test]
async fn import_plaintext_outlasts_a_restart_window() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "academic",
            "lookups_remaining": 50,
            "lookups_limit": 60
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/parse-citations"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "citations": [{"cleaned_text": "10.1038/restart-import"}]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1038/restart-import",
            "title": "Stored Once",
            "authors": [{"family": "Ada", "given": "A."}],
            "date": {"year": 2020}
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-import", "name": "femtolab", "entry_count": 1}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-import/entries/batch"))
        .respond_with(ResponseTemplate::new(503).insert_header("retry-after", "0"))
        .up_to_n_times(2)
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-import/entries/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: Some("femtolab".into()),
            content: "10.1038/restart-import".into(),
            format: "plaintext".into(),
            style: None,
        }))
        .await;
    assert!(
        result.contains("Imported into 'femtolab': 1 added"),
        "{result}"
    );
    assert!(!result.contains("Import failed"), "{result}");
}

#[tokio::test]
async fn health_check_reports_collections_down_when_a_key_is_set() {
    let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_test");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "0.1.0"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(
            ResponseTemplate::new(503)
                .insert_header("retry-after", "0")
                .set_body_string("storage down"),
        )
        .expect(3)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .health_check(Parameters(HealthCheckArgs {}))
        .await;
    assert!(result.contains("Status: ok"), "{result}");
    assert!(result.contains("Collections: HTTP 503"), "{result}");
}

#[tokio::test]
async fn health_check_omits_collections_without_a_key() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/health"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "status": "ok",
            "version": "0.1.0"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(0)
        .mount(&mock)
        .await;

    let result = test_server(&mock.uri())
        .health_check(Parameters(HealthCheckArgs {}))
        .await;
    assert!(result.contains("Status: ok"), "{result}");
    assert!(!result.contains("Collections:"), "{result}");
}

fn lossy_server_entries(bib: &str) -> Vec<serde_json::Value> {
    let entries = crate::bib_audit::parse_bibtex_raw(bib).expect("fixture parses");
    entries
        .iter()
        .enumerate()
        .map(|(index, entry)| {
            let doi = entry
                .fields
                .iter()
                .find(|(name, _)| name == "doi")
                .map(|(_, value)| value.clone());
            let entry_type = match entry.entry_type.as_str() {
                "manual" | "techreport" | "phdthesis" => "misc",
                "incollection" => "inbook",
                "misc" | "online" => "software",
                "software" => "article",
                other => other,
            };
            serde_json::json!({
                "id": format!("e{index}"),
                "render": {"citation_key": format!("gen{index}ServerKey")},
                "metadata": {
                    "title": format!("Server title {index}"),
                    "entry_type": entry_type,
                    "authors": [{"family": "Wrong", "given": "Name"}],
                    "citation_key": entry.key,
                    "doi": doi,
                    "issn": "1234-5678",
                    "url": "https://zenodo.org/records/9",
                    "publisher": "Resolver Press",
                    "abstract": "from the resolver",
                    "affiliation": "Resolver Lab",
                    "journal": "Resolver Journal"
                }
            })
        })
        .collect()
}

async fn import_and_export(collection: &str, bib: &str) -> String {
    let mock = MockServer::start().await;
    let col_id = "col-rt";
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": col_id, "name": collection}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/collections/{col_id}/import")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/collections/{col_id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": col_id,
            "name": collection,
            "entries": lossy_server_entries(bib)
        })))
        .mount(&mock)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let server = test_server(&mock.uri())
        .with_overrides(overrides::OverrideStore::Enabled(dir.path().to_path_buf()));
    let imported = server
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: Some(collection.into()),
            content: bib.into(),
            format: "bibtex".into(),
            style: None,
        }))
        .await;
    let parsed = crate::bib_audit::parse_bibtex_raw(bib).unwrap();
    assert!(
        imported.contains(&format!("Kept {} source entries for export.", parsed.len())),
        "{imported}"
    );
    server
        .export_collection(Parameters(ExportCollectionArgs {
            locale: "en-US".into(),
            collection: collection.into(),
            format: "bib".into(),
            style: "apa".into(),
            software_entry: "misc".into(),
            eid_as: "pages".into(),
            local_overrides: true,
            enrich: false,
        }))
        .await
}

fn assert_round_trip(source: &str, exported: &str) {
    let diff = crate::bib_source::diff_bibliographies(source, exported).unwrap();
    assert_eq!(diff.key_changes, 0, "{diff:?}\n{exported}");
    assert_eq!(diff.type_changes, 0, "{diff:?}");
    assert_eq!(diff.dropped_fields, 0, "{diff:?}");
    assert_eq!(diff.added_fields, 0, "{diff:?}");
    assert_eq!(diff.value_changes, 0, "{diff:?}");
    assert_eq!(diff.entries_differing, 0, "{diff:?}");
    assert_eq!(diff.export_entries, diff.source_entries, "{diff:?}");
}

fn bundled_bst_path() -> std::ffi::OsString {
    let bundled = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/bst");
    let mut path = bundled.into_os_string();
    if let Some(existing) = std::env::var_os("BSTINPUTS") {
        path.push(":");
        path.push(existing);
    }
    path
}

fn bibtex_counts(bib: &str, style: &str) -> Option<(usize, usize)> {
    if std::process::Command::new("bibtex")
        .arg("-version")
        .output()
        .is_err()
    {
        return None;
    }
    let dir = tempfile::tempdir().ok()?;
    std::fs::write(dir.path().join("refs.bib"), bib).ok()?;
    let aux = format!("\\citation{{*}}\n\\bibstyle{{{style}}}\n\\bibdata{{refs}}\n");
    std::fs::write(dir.path().join("paper.aux"), aux).ok()?;
    let output = std::process::Command::new("bibtex")
        .arg("paper")
        .current_dir(dir.path())
        .env("BSTINPUTS", bundled_bst_path())
        .output()
        .ok()?;
    let blg = std::fs::read_to_string(dir.path().join("paper.blg")).unwrap_or_default();
    let log = format!(
        "{}\n{}\n{blg}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some((
        bibtex_summary(&log, "error"),
        bibtex_summary(&log, "warning"),
    ))
}

fn bibtex_summary(log: &str, kind: &str) -> usize {
    for line in log.lines() {
        let lower = line.to_ascii_lowercase();
        if !(lower.contains("there was") || lower.contains("there were")) || !lower.contains(kind) {
            continue;
        }
        if let Some(count) = lower
            .split_whitespace()
            .find_map(|word| word.parse::<usize>().ok())
        {
            return count;
        }
    }
    0
}

#[test]
fn kept_source_note_counts_only_what_was_stored() {
    let mut matched = String::new();
    super::Server::append_kept_sources(
        &mut matched,
        &overrides::RecordedSources {
            kept: 5,
            conflicts: Vec::new(),
        },
        5,
    );
    assert_eq!(matched, " Kept 5 source entries for export.");

    let mut missed = String::new();
    super::Server::append_kept_sources(
        &mut missed,
        &overrides::RecordedSources {
            kept: 4,
            conflicts: vec![
                "Citation key nimbus110 kept the first source; a later entry with that key was not stored."
                    .into(),
            ],
        },
        5,
    );
    assert!(missed.contains("Kept 4 source entries"), "{missed}");
    assert!(
        missed.contains("1 imported entries were not stored."),
        "{missed}"
    );
    assert!(missed.contains("Citation key nimbus110"), "{missed}");

    let mut extra = String::new();
    super::Server::append_kept_sources(
        &mut extra,
        &overrides::RecordedSources {
            kept: 2,
            conflicts: Vec::new(),
        },
        1,
    );
    assert!(
        extra.contains("0 imported entries were not stored."),
        "{extra}"
    );
}

fn kept_count(message: &str) -> usize {
    let rest = message
        .split("Kept ")
        .nth(1)
        .expect("import message names the kept count");
    rest.split_whitespace()
        .next()
        .unwrap_or("0")
        .parse()
        .unwrap_or(0)
}

#[tokio::test]
async fn import_keeps_every_source_and_the_count_matches_the_store() {
    let bib = "\
@article{quartzFmt2017,
  title = {Quartz\u{2014}An efficient synthetic format},
  year = {2017},
  doi = {10.5555/synth.quartz-fmt}
}
@article{pebbleSet2020,
  title = {PebbleSet and Toolset\u{2014}Lightweight},
  year = {2020},
  doi = {10.5555/synth.pebble-set}
}
@misc{nimbusRead2026,
  title = {Nimbus\u{2014}a fast reader},
  year = {2026},
  doi = {10.5555/synth.nimbus-read}
}
@misc{nimbusHowtoLattice2026,
  title = {{Nimbus} Documentation},
  author = {{Nimbus developers}},
  year = {2026},
  howpublished = {\\url{https://example.org/Howto_lattice.html}}
}
@manual{nimbus110,
  author = {{Nimbus developers}},
  title = {Nimbus format specification version 1.1.0},
  version = {1.1.0},
  url = {https://example.org/releases/nimbus-1.1.0.html}
}
";
    let mock = MockServer::start().await;
    let col_id = "col-rt";
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": col_id, "name": "manuals"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path(format!("/api/v1/collections/{col_id}/import")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 5,
            "duplicates_skipped": 0
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/api/v1/collections/{col_id}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": col_id,
            "name": "manuals",
            "entries": [
                {
                    "id": "e-quartz",
                    "metadata": {
                        "doi": "10.5555/synth.quartz-fmt",
                        "title": "Quartz---An efficient synthetic format",
                        "entry_type": "article",
                        "year": 2017
                    }
                },
                {
                    "id": "e-pebble",
                    "metadata": {
                        "doi": "10.5555/synth.pebble-set",
                        "title": "PebbleSet and Toolset---Lightweight",
                        "entry_type": "article",
                        "year": 2020
                    }
                },
                {
                    "id": "e-nimbus-read",
                    "metadata": {
                        "doi": "10.5555/synth.nimbus-read",
                        "title": "Nimbus---a fast reader",
                        "entry_type": "misc",
                        "year": 2026
                    }
                },
                {
                    "id": "e-nimbus-doc",
                    "metadata": {
                        "citation_key": "nimbusHowtoLattice2026",
                        "title": "Nimbus Documentation",
                        "entry_type": "misc",
                        "year": 2026
                    }
                },
                {
                    "id": "nimbusdevelopersNimbusFormatSpecification",
                    "render": {"citation_key": "nimbusdevelopersNimbusFormatSpecification"},
                    "metadata": {
                        "title": "Nimbus format specification version 1.1.0",
                        "entry_type": "article",
                        "authors": [{"family": "Nimbus developers"}],
                        "url": "https://example.org/releases/nimbus-1.1.0.html"
                    }
                }
            ]
        })))
        .mount(&mock)
        .await;

    let dir = tempfile::tempdir().unwrap();
    let server = test_server(&mock.uri())
        .with_overrides(overrides::OverrideStore::Enabled(dir.path().to_path_buf()));
    let imported = server
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: Some("manuals".into()),
            content: bib.into(),
            format: "bibtex".into(),
            style: None,
        }))
        .await;
    let store = overrides::load_from(dir.path(), "manuals").unwrap();
    let mut stored_keys = Vec::new();
    for entry in store.entries.values() {
        if let Some(source) = &entry.source {
            if !stored_keys.contains(&source.key) {
                stored_keys.push(source.key.clone());
            }
        }
    }
    let exported = server
        .export_collection(Parameters(ExportCollectionArgs {
            locale: "en-US".into(),
            collection: "manuals".into(),
            format: "bib".into(),
            style: "apa".into(),
            software_entry: "misc".into(),
            eid_as: "pages".into(),
            local_overrides: true,
            enrich: false,
        }))
        .await;
    let mut problems = Vec::new();
    let kept = kept_count(&imported);
    if kept != stored_keys.len() {
        problems.push(format!(
            "kept count {kept} != stored keys {stored_keys:?} in {imported}"
        ));
    }
    if !stored_keys.iter().any(|key| key == "nimbus110") {
        problems.push(format!("nimbus110 was not stored: {stored_keys:?}"));
    }
    for needle in [
        "@manual{nimbus110,",
        "author = {{Nimbus developers}}",
        "version = {1.1.0}",
        "url = {https://example.org/releases/nimbus-1.1.0.html}",
        "Quartz\u{2014}An efficient",
        "Toolset\u{2014}Lightweight",
        "Nimbus\u{2014}a fast reader",
        r"\url{https://example.org/Howto_lattice.html}",
    ] {
        if !exported.contains(needle) {
            problems.push(format!("export missing {needle}"));
        }
    }
    if exported.contains("nimbusdevelopersNimbusFormatSpecification") {
        problems.push("export rekeyed nimbus110".into());
    }
    if exported.contains("---") {
        problems.push("export rewrote an em dash to ---".into());
    }
    if exported.contains(r"Howto\_lattice") {
        problems.push("export escaped an underscore inside \\url".into());
    }
    assert!(problems.is_empty(), "{problems:#?}\n{exported}");
}

#[tokio::test]
async fn export_says_when_an_entry_has_no_kept_source() {
    let dir = tempfile::tempdir().unwrap();
    let mut planted = overrides::CollectionOverrides::new("Refs");
    planted.entries.insert(
        "key:other".into(),
        overrides::EntryOverride {
            source: Some(crate::bib_source::BibSource {
                key: "other".into(),
                entry_type: "article".into(),
                fields: vec![("title".into(), "Unrelated specification".into())],

                separators: Vec::new(),
            }),
            ..Default::default()
        },
    );
    overrides::save_to(dir.path(), "Refs", &planted).unwrap();
    let mock = MockServer::start().await;
    mount_refs_collection(&mock).await;
    let server = test_server(&mock.uri())
        .with_overrides(overrides::OverrideStore::Enabled(dir.path().to_path_buf()));
    let bib = server.export_collection(Parameters(export_args())).await;
    assert!(bib.contains("no kept source"), "{bib}");
    assert!(bib.contains("Re-import"), "{bib}");
    assert!(!bib.contains("Unrelated specification"), "{bib}");
    assert!(bib.contains("@article{"), "{bib}");
}

#[tokio::test]
async fn import_then_export_keeps_the_source_bibliography() {
    let bib = include_str!("../../tests/fixtures/roundtrip-shapes.bib");
    let exported = import_and_export("shapes", bib).await;
    assert_eq!(exported, bib, "{exported}");
    assert_round_trip(bib, &exported);
    assert!(exported.contains("@incollection{voter2007,"), "{exported}");
    assert!(exported.contains("@manual{h5md110,"), "{exported}");
    assert!(exported.contains("@misc{ieee754,"), "{exported}");
    assert!(exported.contains("@software{chemfiles2023,"), "{exported}");
    assert!(exported.contains("De Souza, Roger A."), "{exported}");
    assert!(exported.contains("Le Roux, Nicolas"), "{exported}");
    assert!(exported.contains("S{\\o}rensen, M. R."), "{exported}");
    assert!(exported.contains("pages = {23-32}"), "{exported}");
    assert!(exported.contains("pages = {134106}"), "{exported}");
    assert!(
        exported.contains("https://github.com/aldanads/Kinetix"),
        "{exported}"
    );
    assert!(!exported.contains("@inbook"), "{exported}");
    assert!(!exported.contains("issn"), "{exported}");
    assert!(!exported.contains("zenodo.org"), "{exported}");
    assert!(!exported.contains("Resolver"), "{exported}");
    assert!(!exported.contains("Server title"), "{exported}");
    for style in ["elsarticle-num", "aipnum4-2"] {
        let Some((source_errors, source_warnings)) = bibtex_counts(bib, style) else {
            continue;
        };
        let (errors, warnings) = bibtex_counts(&exported, style).unwrap();
        assert_eq!(
            errors, 0,
            "{style} export errors, source had {source_errors}"
        );
        assert!(
            warnings <= source_warnings,
            "{style} export warnings {warnings} exceed the source {source_warnings}"
        );
    }
}

#[tokio::test]
async fn shared_server_import_does_not_keep_the_source() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-rt", "name": "shapes"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-rt/import"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .mount(&mock)
        .await;
    let bib = include_str!("../../tests/fixtures/roundtrip-shapes.bib");
    let imported = test_server(&mock.uri())
        .import_bibliography(Parameters(ImportBibliographyArgs {
            locale: "en-US".into(),
            collection: Some("shapes".into()),
            content: bib.into(),
            format: "bibtex".into(),
            style: None,
        }))
        .await;
    assert!(
        imported.contains("does not keep a local copy"),
        "{imported}"
    );
    assert!(!imported.contains("Kept "), "{imported}");
}

#[tokio::test]
async fn private_bibliographies_round_trip_when_configured() {
    let Ok(dir) = std::env::var("OOKCITE_PRIVATE_BIB_DIR") else {
        return;
    };
    let root = std::path::PathBuf::from(dir);
    if !root.is_dir() {
        return;
    }
    let mut files = Vec::new();
    collect_bib_files(&root, &mut files);
    files.sort();
    assert!(
        !files.is_empty(),
        "OOKCITE_PRIVATE_BIB_DIR has no BibTeX files"
    );
    for path in files {
        let source = std::fs::read_to_string(&path).unwrap();
        let label = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("bibliography")
            .to_string();
        let exported = import_and_export(&label, &source).await;
        let diff = crate::bib_source::diff_bibliographies(&source, &exported).unwrap();
        println!(
            "{label}: entries {} key {} type {} dropped {} added {} value {} differing {}",
            diff.source_entries,
            diff.key_changes,
            diff.type_changes,
            diff.dropped_fields,
            diff.added_fields,
            diff.value_changes,
            diff.entries_differing
        );
        assert_eq!(diff.key_changes, 0, "{label} {diff:?}");
        assert_eq!(diff.type_changes, 0, "{label} {diff:?}");
        assert_eq!(diff.dropped_fields, 0, "{label} {diff:?}");
        assert_eq!(diff.added_fields, 0, "{label} {diff:?}");
        assert_eq!(diff.value_changes, 0, "{label} {diff:?}");
        assert_eq!(diff.entries_differing, 0, "{label} {diff:?}");
        assert_eq!(diff.export_entries, diff.source_entries, "{label} {diff:?}");
        for style in ["elsarticle-num", "aipnum4-2"] {
            let Some((source_errors, source_warnings)) = bibtex_counts(&source, style) else {
                continue;
            };
            let (errors, warnings) = bibtex_counts(&exported, style).unwrap();
            assert_eq!(
                errors, 0,
                "{label} {style} errors, source had {source_errors}"
            );
            assert!(
                warnings <= source_warnings,
                "{label} {style} warnings {warnings} exceed the source {source_warnings}"
            );
        }
    }
}

fn collect_bib_files(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_bib_files(&path, out);
        } else if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("bib"))
        {
            out.push(path);
        }
    }
}

fn provider_field<'a>(bases: &'a crate::providers::ProviderBases, name: &str) -> &'a str {
    match name {
        "crossref" => &bases.crossref,
        "datacite" => &bases.datacite,
        "zenodo" => &bases.zenodo,
        "doi" => &bases.handles,
        other => panic!("unknown provider {other}"),
    }
}

#[test]
fn provider_bases_default_to_production() {
    let pairs = provider_env(&[]);
    let _env = EnvScope::apply(&pairs);
    let bases = crate::providers::ProviderBases::from_env().expect("providers stay on");
    assert!(bases.is_production());
    let server = Server::new();
    assert!(server
        .providers
        .as_ref()
        .is_some_and(|bases| bases.is_production()));
    assert!(
        Server::doctor_report_sync_prelude().contains("providers: live"),
        "{}",
        Server::doctor_report_sync_prelude()
    );
}

#[test]
fn each_provider_base_overrides_on_its_own() {
    let cases = [
        (
            "OOKCITE_CROSSREF_API",
            "http://127.0.0.1:9/crossref/",
            "http://127.0.0.1:9/crossref",
            "crossref",
        ),
        (
            "OOKCITE_DATACITE_API",
            "http://127.0.0.1:9/datacite",
            "http://127.0.0.1:9/datacite",
            "datacite",
        ),
        (
            "OOKCITE_ZENODO_API",
            "http://127.0.0.1:9/zenodo/",
            "http://127.0.0.1:9/zenodo",
            "zenodo",
        ),
        (
            "OOKCITE_DOI_API",
            "http://127.0.0.1:9/doi",
            "http://127.0.0.1:9/doi",
            "doi",
        ),
    ];
    for (key, raw, want, field) in cases {
        let pairs = provider_env(&[(key, Some(raw))]);
        let _env = EnvScope::apply(&pairs);
        let bases = crate::providers::ProviderBases::from_env().expect(key);
        assert_eq!(provider_field(&bases, field), want, "{key}");
        let production = crate::providers::ProviderBases::production();
        for other in ["crossref", "datacite", "zenodo", "doi"] {
            if other == field {
                continue;
            }
            assert_eq!(
                provider_field(&bases, other),
                provider_field(&production, other),
                "{key} moved {other}"
            );
        }
        let stored = Server::new().providers.expect(key);
        assert_eq!(provider_field(&stored, field), want, "{key}");
    }
}

#[test]
fn provider_off_values_ignore_base_overrides() {
    for word in ["off", "OFF", " none ", "disabled", "0", "false", "no"] {
        let pairs = provider_env(&[
            ("OOKCITE_PROVIDERS", Some(word)),
            ("OOKCITE_CROSSREF_API", Some("https://api.crossref.org")),
            ("OOKCITE_DOI_API", Some("https://doi.org/api")),
        ]);
        let _env = EnvScope::apply(&pairs);
        assert!(
            crate::providers::ProviderBases::from_env().is_none(),
            "{word}"
        );
        assert!(Server::new().providers.is_none(), "{word}");
        let line = crate::providers::summary_line();
        assert!(line.starts_with("providers: off"), "{word}: {line}");
    }
}

#[test]
fn empty_provider_switch_stays_live_and_summary_hides_userinfo() {
    let blank = provider_env(&[
        ("OOKCITE_PROVIDERS", Some("   ")),
        ("OOKCITE_DOI_API", Some("   ")),
    ]);
    let _env = EnvScope::apply(&blank);
    assert!(crate::providers::ProviderBases::from_env()
        .expect("blank switch")
        .is_production());
    drop(_env);

    let pairs = provider_env(&[
        ("OOKCITE_PROVIDERS", Some("on")),
        (
            "OOKCITE_CROSSREF_API",
            Some("http://user:secret@127.0.0.1:9/crossref/"),
        ),
    ]);
    let _env = EnvScope::apply(&pairs);
    let line = crate::providers::summary_line();
    assert!(line.contains("http://127.0.0.1:9/crossref"), "{line}");
    assert!(!line.contains("secret"), "{line}");
    assert!(!line.contains("user:"), "{line}");
}

fn record_without_volume(doi: &str) -> serde_json::Value {
    serde_json::json!({
        "doi": doi,
        "title": "A record with no volume",
        "authors": [{"family": "Maiman", "given": "T. H."}],
        "date": {"year": 1960},
        "journal": "Nature",
        "pages": "493-494",
        "entry_type": "article"
    })
}

fn volume_claim() -> BibliographicClaim {
    BibliographicClaim {
        year: Some(1960),
        journal: Some("Nature".into()),
        volume: Some("187".into()),
        ..BibliographicClaim::default()
    }
}

fn assert_incomplete(result: &str) {
    assert!(result.starts_with("INCOMPLETE"), "{result}");
    assert!(
        result.contains("volume: claimed 187, record has none"),
        "{result}"
    );
    assert!(!result.contains("MISMATCH"), "{result}");
    assert!(!result.contains("VALID"), "{result}");
    assert!(!result.contains("ERROR"), "{result}");
    assert!(!result.contains("UNREGISTERED"), "{result}");
    for host in [
        "crossref.org",
        "datacite.org",
        "zenodo.org",
        "doi.org",
        "turtletech",
    ] {
        assert!(!result.to_ascii_lowercase().contains(host), "{result}");
    }
}

struct RecordingDns {
    seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl reqwest::dns::Resolve for RecordingDns {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        if let Ok(ip) = host.parse::<std::net::IpAddr>() {
            let addr = std::net::SocketAddr::new(ip, 0);
            return Box::pin(async move {
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(
                    Box::new(std::iter::once(addr)) as reqwest::dns::Addrs
                )
            });
        }
        self.seen
            .lock()
            .unwrap_or_else(|err| err.into_inner())
            .push(host);
        Box::pin(async move {
            Err(
                Box::new(std::io::Error::other("host is outside the local fixture"))
                    as Box<dyn std::error::Error + Send + Sync>,
            )
        })
    }
}

fn local_only_client(seen: std::sync::Arc<std::sync::Mutex<Vec<String>>>) -> reqwest::Client {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .connect_timeout(std::time::Duration::from_secs(2))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .dns_resolver(std::sync::Arc::new(RecordingDns { seen }))
        .build()
        .expect("local-only HTTP client")
}

fn assert_no_outside_name(seen: &std::sync::Mutex<Vec<String>>) {
    let names = seen.lock().unwrap_or_else(|err| err.into_inner());
    let outside: Vec<_> = names
        .iter()
        .filter(|name| name.parse::<std::net::IpAddr>().is_err())
        .cloned()
        .collect();
    assert!(
        outside.is_empty(),
        "a lookup resolved a name outside the fixture: {outside:?}"
    );
}

fn assert_fixture_only(requests: &[wiremock::Request], allowed: &[&str]) {
    assert!(!requests.is_empty(), "the fixture saw no request");
    for request in requests {
        let host = request.url.host_str().unwrap_or("");
        assert!(
            host == "127.0.0.1" || host == "localhost",
            "request left the fixture: {}",
            request.url
        );
        let path = request.url.path();
        assert!(
            allowed.iter().any(|prefix| path.starts_with(prefix)),
            "unexpected fixture path {path} in {}",
            request.url
        );
        let rendered = request.url.to_string().to_ascii_lowercase();
        for host in [
            "crossref.org",
            "datacite.org",
            "zenodo.org",
            "doi.org",
            "turtletech",
        ] {
            assert!(!rendered.contains(host), "{}", request.url);
        }
    }
}

#[tokio::test]
async fn providers_off_reaches_incomplete_without_an_outside_request() {
    let mock = MockServer::start().await;
    let doi = "10.5555/offline-incomplete";
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(record_without_volume(doi)))
        .expect(1)
        .mount(&mock)
        .await;

    let uri = mock.uri();
    let pairs = provider_env(&[
        ("OOKCITE_PROVIDERS", Some("off")),
        ("OOKCITE_API", Some(uri.as_str())),
        ("OOKCITE_API_KEY", Some("ookc_offline_incomplete")),
        ("OOKCITE_CROSSREF_API", Some("https://api.crossref.org")),
        ("OOKCITE_DATACITE_API", Some("https://api.datacite.org")),
        ("OOKCITE_ZENODO_API", Some("https://zenodo.org/api")),
        ("OOKCITE_DOI_API", Some("https://doi.org/api")),
    ]);
    let _env = EnvScope::apply(&pairs);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut server = Server::new();
    assert!(server.providers.is_none());
    server.http = local_only_client(seen.clone());
    server.provider_http = local_only_client(seen.clone());
    server.doi_cache = DoiResponseCache::with_default_ttl();

    let result = server
        .verify_references(Parameters(VerifyArgs {
            dois: vec![doi.into()],
            claims: vec![volume_claim()],
        }))
        .await;
    assert_incomplete(&result);
    assert_no_outside_name(&seen);
    let requests = mock.received_requests().await.expect("recorded requests");
    assert_fixture_only(
        &requests,
        &["/api/v1/me", "/api/v1/collections", "/api/v1/lookup/doi"],
    );
}

#[tokio::test]
async fn local_provider_stubs_reach_incomplete_without_an_outside_request() {
    let mock = MockServer::start().await;
    let doi = "10.5555/stub-incomplete";
    let encoded = super::encode_path_segment(doi);
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(record_without_volume(doi)))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/handles/{encoded}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "responseCode": 1,
            "handle": doi
        })))
        .expect(1)
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(format!("/works/{encoded}")))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "message": {
                "type": "journal-article",
                "title": ["A record with no volume"],
                "container-title": ["Nature"],
                "page": "493-494",
                "author": [{"family": "Maiman", "given": "T. H."}],
                "issued": {"date-parts": [[1960]]},
                "DOI": doi
            }
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let uri = mock.uri();
    let pairs = provider_env(&[
        ("OOKCITE_PROVIDERS", Some("on")),
        ("OOKCITE_API", Some(uri.as_str())),
        ("OOKCITE_CROSSREF_API", Some(uri.as_str())),
        ("OOKCITE_DATACITE_API", Some(uri.as_str())),
        ("OOKCITE_ZENODO_API", Some(uri.as_str())),
        ("OOKCITE_DOI_API", Some(uri.as_str())),
    ]);
    let _env = EnvScope::apply(&pairs);
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut server = Server::new();
    let bases = server.providers.clone().expect("stubs stay enabled");
    assert_eq!(bases.crossref, uri);
    assert_eq!(bases.datacite, uri);
    assert_eq!(bases.zenodo, uri);
    assert_eq!(bases.handles, uri);
    server.http = local_only_client(seen.clone());
    server.provider_http = local_only_client(seen.clone());
    server.doi_cache = DoiResponseCache::with_default_ttl();

    let result = server
        .validate_doi(Parameters(DoiArgs {
            doi: doi.into(),
            claim: volume_claim(),
        }))
        .await;
    assert_incomplete(&result);
    assert_no_outside_name(&seen);
    let requests = mock.received_requests().await.expect("recorded requests");
    assert_fixture_only(&requests, &["/api/v1/lookup/doi", "/handles/", "/works/"]);
    let paths: Vec<_> = requests
        .iter()
        .map(|request| request.url.path().to_string())
        .collect();
    assert!(
        paths.iter().any(|path| path.starts_with("/handles/")),
        "{paths:?}"
    );
    assert!(
        paths.iter().any(|path| path.starts_with("/works/")),
        "{paths:?}"
    );
    assert!(
        paths
            .iter()
            .all(|path| !path.starts_with("/dois/") && !path.starts_with("/records/")),
        "{paths:?}"
    );
}

#[tokio::test]
async fn key_status_formats_scope_workspace_pin_and_per_key_cap() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/key"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "label": "alice",
                "limit": 100000,
                "limit_reset": "monthly",
                "limit_remaining": 98800,
                "usage": 1200,
                "usage_daily": 510,
                "usage_monthly": 1200,
                "is_free_tier": false,
                "wallet_calls": 250,
                "scope": "collections_write",
                "key_id": "k_lab_mcp",
                "daily_cap": 200,
                "daily_cap_remaining": 158,
                "workspace_id": "ws_femtolab"
            }
        })))
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .key_status(Parameters(KeyStatusArgs {}))
        .await;
    assert!(out.contains("Account: alice (tier: paid)"), "{out}");
    assert!(out.contains("k_lab_mcp"), "{out}");
    assert!(out.contains("Scope: collections_write"), "{out}");
    assert!(out.contains("Workspace pin: ws_femtolab"), "{out}");
    assert!(out.contains("42/200 used (158 remaining)"), "{out}");
    assert!(
        out.contains("Account monthly allowance: 1200/100000 used (98800 remaining)"),
        "{out}"
    );
    assert!(
        out.contains("Account usage: 510 today, 1200 this month"),
        "{out}"
    );
    assert!(out.contains("Wallet calls: 250"), "{out}");
}

#[tokio::test]
async fn workspace_lifecycle_wire_formats_match_ttech_cite() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/workspaces"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": "ws_femtolab",
            "name": "FemtoLab Shared",
            "seat_limit": 5
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/workspaces"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "id": "ws_femtolab",
                "name": "FemtoLab Shared",
                "my_role": "owner",
                "member_count": 3,
                "seat_limit": 5
            }
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/workspaces/ws_femtolab"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "ws_femtolab",
            "name": "FemtoLab Shared",
            "description": "Shared group bibliography",
            "owner": "alice",
            "seat_limit": 5,
            "members": [
                { "username": "alice", "role": "owner" },
                { "username": "bob", "role": "editor" }
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/workspaces/ws_femtolab/invites"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "token": "ws-invite|tok123",
            "invite_url": "https://ookcite.turtletech.us/workspaces/invite?token=ws-invite%7Ctok123",
            "role": "editor"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/workspaces/invites/ws-invite%7Ctok123/accept"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "ws_femtolab",
            "name": "FemtoLab Shared",
            "seat_limit": 5,
            "members": [
                { "username": "alice", "role": "owner" },
                { "username": "bob", "role": "editor" }
            ]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("PATCH"))
        .and(path("/api/v1/workspaces/ws_femtolab/members/bob"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "ws_femtolab"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("DELETE"))
        .and(path("/api/v1/workspaces/ws_femtolab/members/bob"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "removed": "bob"
        })))
        .mount(&mock)
        .await;

    let srv = test_server(&mock.uri());

    let created = srv
        .create_workspace(Parameters(CreateWorkspaceArgs {
            name: "FemtoLab Shared".into(),
            description: Some("Shared group bibliography".into()),
        }))
        .await;
    assert!(
        created.contains(
            "Created shared workspace 'FemtoLab Shared' (id: ws_femtolab, seat_limit: 5)."
        ),
        "{created}"
    );

    let listed = srv.list_workspaces(Parameters(ListWorkspacesArgs {})).await;
    assert!(
        listed.contains("FemtoLab Shared (id: ws_femtolab, role: owner, seats: 3/5)"),
        "{listed}"
    );

    let detail = srv
        .get_workspace(Parameters(GetWorkspaceArgs {
            workspace_id: Some("ws_femtolab".into()),
        }))
        .await;
    assert!(detail.contains("seats: 2/5"), "{detail}");
    assert!(detail.contains("- bob (editor)"), "{detail}");

    let invited = srv
        .invite_workspace_member(Parameters(InviteWorkspaceMemberArgs {
            workspace_id: Some("ws_femtolab".into()),
            role: "editor".into(),
            invitee: Some("bob".into()),
            expires_in_hours: Some(168),
        }))
        .await;
    assert!(invited.contains("Token: ws-invite|tok123"), "{invited}");
    assert!(invited.contains("Invite URL: https://"), "{invited}");

    let accepted = srv
        .accept_workspace_invite(Parameters(AcceptWorkspaceInviteArgs {
            token: "ws-invite|tok123".into(),
        }))
        .await;
    assert!(
        accepted.contains("Joined workspace 'FemtoLab Shared' (ws_femtolab; seats: 2/5)."),
        "{accepted}"
    );

    let promoted = srv
        .update_workspace_member_role(Parameters(WorkspaceMemberRoleArgs {
            workspace_id: Some("ws_femtolab".into()),
            username: "bob".into(),
            role: "admin".into(),
        }))
        .await;
    assert!(
        promoted.contains("Updated bob to role 'admin'"),
        "{promoted}"
    );

    let removed = srv
        .remove_workspace_member(Parameters(RemoveWorkspaceMemberArgs {
            workspace_id: Some("ws_femtolab".into()),
            username: "bob".into(),
        }))
        .await;
    assert!(
        removed.contains("Removed bob from workspace ws_femtolab."),
        "{removed}"
    );
}

#[tokio::test]
async fn workspace_collections_handle_export_batch_add_and_409_conflict() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/workspaces/ws_femtolab/collections"))
        .respond_with(ResponseTemplate::new(201).set_body_json(serde_json::json!({
            "id": "col_optics",
            "name": "Ultrafast Optics",
            "updated_at": "2026-12-14T10:00:00Z"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v1/workspaces/ws_femtolab/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {
                "id": "col_optics",
                "name": "Ultrafast Optics",
                "entry_count": 12,
                "updated_at": "2026-12-14T10:00:00Z"
            }
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("GET"))
        .and(path(
            "/api/v1/workspaces/ws_femtolab/collections/col_optics/export.bib",
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_string("@article{goswami2026,\n  title = {Femto},\n}\n"),
        )
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "doi": "10.1000/test",
            "title": "Test Paper"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/workspaces/ws_femtolab/collections/col_optics/entries/batch",
        ))
        .and(wiremock::matchers::header(
            "If-Match",
            "\"2026-12-14T10:00:00Z\"",
        ))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0,
            "total": 13,
            "updated_at": "2026-12-14T10:05:00Z"
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path(
            "/api/v1/workspaces/ws_femtolab/collections/col_optics/entries/batch",
        ))
        .and(wiremock::matchers::header("If-Match", "\"stale-ts\""))
        .respond_with(ResponseTemplate::new(409).set_body_json(serde_json::json!({
            "error": "collection_conflict",
            "message": "Collection was modified by another lab member"
        })))
        .mount(&mock)
        .await;

    let srv = test_server(&mock.uri());

    let created = srv
        .create_workspace_collection(Parameters(WorkspaceCreateCollectionArgs {
            workspace_id: Some("ws_femtolab".into()),
            name: "Ultrafast Optics".into(),
            description: Some("Lab collection".into()),
        }))
        .await;
    assert!(
        created.contains(
            "Created workspace collection 'Ultrafast Optics' in ws_femtolab (id: col_optics, updated_at: 2026-12-14T10:00:00Z)."
        ),
        "{created}"
    );

    let cols = srv
        .list_workspace_collections(Parameters(WorkspaceCollectionsArgs {
            workspace_id: Some("ws_femtolab".into()),
        }))
        .await;
    assert!(
        cols.contains(
            "Ultrafast Optics (id: col_optics, entries: 12, updated_at: 2026-12-14T10:00:00Z)"
        ),
        "{cols}"
    );

    let bib = srv
        .export_workspace_collection(Parameters(WorkspaceExportCollectionArgs {
            workspace_id: Some("ws_femtolab".into()),
            collection_id: "col_optics".into(),
        }))
        .await;
    assert!(bib.contains("@article{goswami2026"), "{bib}");

    let ok = srv
        .add_to_workspace_collection(Parameters(WorkspaceAddEntriesArgs {
            workspace_id: Some("ws_femtolab".into()),
            collection_id: "col_optics".into(),
            dois: vec!["10.1000/test".into()],
            expected_updated_at: Some("2026-12-14T10:00:00Z".into()),
        }))
        .await;
    assert!(
        ok.contains("added 1, skipped 0 duplicates (total 13)"),
        "{ok}"
    );
    assert!(ok.contains("New updated_at: 2026-12-14T10:05:00Z"), "{ok}");

    let conflict = srv
        .add_to_workspace_collection(Parameters(WorkspaceAddEntriesArgs {
            workspace_id: Some("ws_femtolab".into()),
            collection_id: "col_optics".into(),
            dois: vec!["10.1000/test".into()],
            expected_updated_at: Some("stale-ts".into()),
        }))
        .await;
    assert!(conflict.contains("Conflict (409)"), "{conflict}");
    assert!(
        conflict.contains("list_workspace_collections"),
        "{conflict}"
    );
}

#[tokio::test]
async fn workspace_path_segments_reject_dot_traversal_and_blank_inputs() {
    let mock = MockServer::start().await;
    let srv = test_server(&mock.uri());

    let bad_wid = srv
        .get_workspace(Parameters(GetWorkspaceArgs {
            workspace_id: Some("..".into()),
        }))
        .await;
    assert!(bad_wid.contains("dot path segment"), "{bad_wid}");

    let bad_user = srv
        .remove_workspace_member(Parameters(RemoveWorkspaceMemberArgs {
            workspace_id: Some("ws_femtolab".into()),
            username: "..".into(),
        }))
        .await;
    assert!(bad_user.contains("dot path segment"), "{bad_user}");

    let bad_cid = srv
        .export_workspace_collection(Parameters(WorkspaceExportCollectionArgs {
            workspace_id: Some("ws_femtolab".into()),
            collection_id: "   ".into(),
        }))
        .await;
    assert!(bad_cid.contains("collection_id is required"), "{bad_cid}");
}

#[tokio::test]
async fn add_to_workspace_collection_propagates_auth_throttle_and_handles_blank_dois() {
    let blank_mock = MockServer::start().await;
    let blank_srv = test_server(&blank_mock.uri());
    let blank = blank_srv
        .add_to_workspace_collection(Parameters(WorkspaceAddEntriesArgs {
            workspace_id: Some("ws_femtolab".into()),
            collection_id: "col_optics".into(),
            dois: vec!["   ".into(), "\t".into()],
            expected_updated_at: None,
        }))
        .await;
    assert_eq!(blank, "No DOIs supplied.");

    let auth_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": "unauthorized",
            "message": "Invalid API key"
        })))
        .mount(&auth_mock)
        .await;
    let unauth = test_server(&auth_mock.uri())
        .add_to_workspace_collection(Parameters(WorkspaceAddEntriesArgs {
            workspace_id: Some("ws_femtolab".into()),
            collection_id: "col_optics".into(),
            dois: vec!["10.1000/test".into()],
            expected_updated_at: None,
        }))
        .await;
    assert!(
        unauth.contains("Authentication required") || unauth.contains("Sign in is required"),
        "{unauth}"
    );

    let limit_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("retry-after", "30")
                .set_body_json(serde_json::json!({
                    "error": "rate_limited",
                    "message": "Daily cap reached"
                })),
        )
        .mount(&limit_mock)
        .await;
    let throttled = test_server(&limit_mock.uri())
        .add_to_workspace_collection(Parameters(WorkspaceAddEntriesArgs {
            workspace_id: Some("ws_femtolab".into()),
            collection_id: "col_optics".into(),
            dois: vec!["10.1000/test".into()],
            expected_updated_at: None,
        }))
        .await;
    assert!(throttled.contains("RATE LIMITED"), "{throttled}");
    let Some(report) = crate::http_error::upstream_failure_report(&throttled) else {
        panic!("429 must promote to upstream failure: {throttled}");
    };
    assert_eq!(report.http_status, Some(429));
    assert_eq!(report.retry_after.as_deref(), Some("30"));
}

fn tool_result_after_promotion(text: &str) -> CallToolResult {
    let mut result = CallToolResult::success(vec![ContentBlock::text(text.to_string())]);
    finish_tool_result(&mut result);
    result
}

#[tokio::test]
async fn a_rejected_format_call_is_a_tool_error() {
    let mock = MockServer::start().await;
    let doi = "10.5555/format.reject.1";
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "id": "e1",
            "doi": doi,
            "title": "A paper the format route refuses",
            "entry_type": "Article",
            "authors": [{"family": "Example", "given": "A."}],
            "date": {"year": 2026}
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(ResponseTemplate::new(422).set_body_json(serde_json::json!({
            "message": "entries[0].entry_type: unknown variant"
        })))
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .format_citation(Parameters(FormatArgs {
            doi: doi.into(),
            style: "apa".into(),
            locale: "en-US".into(),
            format: "csl".into(),
        }))
        .await;

    assert!(text.starts_with("Format failed: 422"), "{text}");
    let result = tool_result_after_promotion(&text);
    assert_eq!(result.is_error, Some(true), "{text}");
    let structured = result.structured_content.as_ref().unwrap();
    assert_eq!(structured["kind"], "operation_failed");
    assert_eq!(structured["http_status"], 422);
    assert_eq!(structured_keys(&result), 4);
}

#[test]
fn every_operation_failure_head_is_a_tool_error() {
    // Refresh with: grep -rhoE '"[A-Za-z ]+ failed' src --include=*.rs
    let heads = [
        "Style search failed",
        "Parse citations failed",
        "Debug resolve failed",
        "Format failed",
        "Group citation failed",
        "Batch format failed",
        "Resolve failed",
        "Reverse failed",
        "Reverse lookup failed",
        "Import failed",
        "Duplicate check failed",
        "Batch add failed",
        "Merge failed",
        "Batch move failed",
        "Citation key generation failed",
        "Journal expansion failed",
        "Batch resolve failed",
        "Normalization failed",
        "Enhanced search failed",
        "ORCID search failed",
        "ORCID profile lookup failed",
        "ORCID ingest failed",
        "List libraries failed",
    ];
    for head in heads {
        let rejected =
            tool_result_after_promotion(&format!("{head}: 422 Unprocessable Entity: nope"));
        assert_eq!(rejected.is_error, Some(true), "{head}");
        let structured = rejected.structured_content.as_ref().unwrap();
        assert_eq!(structured["http_status"], 422, "{head}");
        let transport =
            tool_result_after_promotion(&format!("{head}: error sending request for url"));
        assert_eq!(transport.is_error, Some(true), "{head}");
        assert!(
            transport.structured_content.as_ref().unwrap()["http_status"].is_null(),
            "{head}"
        );
    }
}

#[test]
fn a_miss_and_a_partial_answer_are_not_tool_errors() {
    for text in [
        "Not found",
        "Could not resolve: 10.1/x",
        "Resolved 2 of 3 citations.\nBatch format failed: 404 Not Found",
        "[1] Not found: a title\n[2] VALID 10.1/ok : A paper",
    ] {
        let result = tool_result_after_promotion(text);
        assert_eq!(result.is_error, Some(false), "{text}");
        assert!(result.structured_content.is_none(), "{text}");
    }
}

/// A Rust mirror of the server's `EntryType` deserializer: the variant names and
/// the aliases ttech-cite accepts. Any other string is an unknown variant.
const SERVER_ENTRY_NAMES: [(&str, &[&str]); 11] = [
    (
        "Article",
        &[
            "Article",
            "article",
            "article-journal",
            "article-magazine",
            "article-newspaper",
        ],
    ),
    ("Book", &["Book", "book"]),
    ("InBook", &["InBook", "in-book", "inbook"]),
    (
        "InCollection",
        &["InCollection", "in-collection", "incollection", "chapter"],
    ),
    (
        "InProceedings",
        &[
            "InProceedings",
            "in-proceedings",
            "inproceedings",
            "paper-conference",
            "proceedings-article",
            "conference-paper",
        ],
    ),
    (
        "Thesis",
        &["Thesis", "thesis", "phdthesis", "mastersthesis"],
    ),
    ("Report", &["Report", "report", "techreport"]),
    (
        "Webpage",
        &[
            "Webpage",
            "webpage",
            "web",
            "page",
            "post",
            "post-weblog",
            "online",
        ],
    ),
    ("Patent", &["Patent", "patent"]),
    ("Dataset", &["Dataset", "dataset"]),
    ("Software", &["Software", "software"]),
];

fn server_entry_type_check(value: &serde_json::Value) -> Result<(), String> {
    match value {
        serde_json::Value::String(name) => {
            if SERVER_ENTRY_NAMES
                .iter()
                .any(|(_, names)| names.contains(&name.as_str()))
            {
                Ok(())
            } else {
                Err(format!("unknown variant `{name}`"))
            }
        }
        serde_json::Value::Object(map)
            if map.len() == 1 && map.get("Other").is_some_and(serde_json::Value::is_string) =>
        {
            Ok(())
        }
        other => Err(format!("invalid type: {other}, expected an entry type")),
    }
}

/// What the server checks before it formats: `entries` is a list, and each entry has
/// the required fields and a type its enum accepts.
fn server_format_check(body: &serde_json::Value) -> Result<(), String> {
    let entries = body["entries"]
        .as_array()
        .ok_or("missing field `entries`")?;
    for (index, entry) in entries.iter().enumerate() {
        for field in ["id", "entry_type", "title", "authors"] {
            if entry.get(field).is_none() {
                return Err(format!("entries[{index}]: missing field `{field}`"));
            }
        }
        server_entry_type_check(&entry["entry_type"])
            .map_err(|error| format!("entries[{index}].entry_type: {error}"))?;
    }
    Ok(())
}

/// A /format responder that answers `reply` for a body the server would accept
/// and a 422 for one it would reject.
fn strict_server(
    reply: serde_json::Value,
) -> impl Fn(&wiremock::Request) -> ResponseTemplate + Send + Sync + 'static {
    move |request: &wiremock::Request| {
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap_or_default();
        match server_format_check(&body) {
            Ok(()) => ResponseTemplate::new(200).set_body_json(reply.clone()),
            Err(message) => {
                ResponseTemplate::new(422).set_body_json(serde_json::json!({ "message": message }))
            }
        }
    }
}

fn typed_record(doi: &str, entry_type: &str) -> serde_json::Value {
    serde_json::json!({
        "id": format!("rec-{doi}"),
        "doi": doi,
        "title": "A record with a provider type",
        "entry_type": entry_type,
        "authors": [{"family": "Example", "given": "A."}],
        "date": {"year": 2026}
    })
}

async fn mount_typed_lookup(mock: &MockServer, doi: &str, entry_type: &str) {
    Mock::given(method("POST"))
        .and(path("/api/v1/lookup/doi"))
        .and(body_string_contains(doi))
        .respond_with(ResponseTemplate::new(200).set_body_json(typed_record(doi, entry_type)))
        .mount(mock)
        .await;
}

fn posted_bodies(requests: &[wiremock::Request], route: &str) -> Vec<serde_json::Value> {
    requests
        .iter()
        .filter(|request| request.url.path() == route)
        .map(|request| serde_json::from_slice(&request.body).unwrap())
        .collect()
}

#[test]
fn the_strict_server_mirror_rejects_what_the_server_rejects() {
    assert!(server_entry_type_check(&serde_json::json!("journal-article")).is_err());
    assert!(server_entry_type_check(&serde_json::json!("Other")).is_err());
    assert!(server_entry_type_check(&serde_json::json!("Article")).is_ok());
    assert!(server_entry_type_check(&serde_json::json!("chapter")).is_ok());
    assert!(server_entry_type_check(&serde_json::json!({"Other": "misc"})).is_ok());
    assert!(server_entry_type_check(&serde_json::json!("misc")).is_err());
    let missing = server_format_check(&serde_json::json!({
        "entries": [{"id": "e1", "entry_type": "Article", "title": "T"}]
    }));
    assert_eq!(missing.unwrap_err(), "entries[0]: missing field `authors`");
}

#[tokio::test]
async fn format_citation_sends_a_type_the_server_accepts() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    let doi = "10.5555/wire.format.1";
    mount_typed_lookup(&mock, doi, "book-chapter").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(strict_server(serde_json::json!({
            "plain": "Example (2026).",
            "citations": [{"plain": "(Example, 2026)"}]
        })))
        .mount(&mock)
        .await;
    let server = test_server(&mock.uri());
    let args = |format: &str| FormatArgs {
        doi: doi.into(),
        style: "apa".into(),
        locale: "en-US".into(),
        format: format.into(),
    };

    let csl = server.format_citation(Parameters(args("csl"))).await;
    assert!(csl.contains("Reference: Example (2026)."), "{csl}");
    let requests = mock.received_requests().await.expect("recorded");
    let bodies = posted_bodies(&requests, "/api/v1/format");
    assert_eq!(bodies.len(), 1);
    assert_eq!(bodies[0]["entries"][0]["entry_type"], "InCollection");

    // BibTeX and RIS still read the raw provider type.
    let ris = server.format_citation(Parameters(args("ris"))).await;
    assert!(ris.contains("TY  - CHAP"), "{ris}");
}

#[tokio::test]
async fn an_unknown_provider_type_is_sent_under_other() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    let doi = "10.5555/wire.format.2";
    mount_typed_lookup(&mock, doi, "peer-review").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(strict_server(serde_json::json!({
            "plain": "Review (2026).",
            "citations": [{"plain": "(Review, 2026)"}]
        })))
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .format_citation(Parameters(FormatArgs {
            doi: doi.into(),
            style: "apa".into(),
            locale: "en-US".into(),
            format: "csl".into(),
        }))
        .await;

    assert!(text.contains("Reference: Review (2026)."), "{text}");
    let requests = mock.received_requests().await.expect("recorded");
    let bodies = posted_bodies(&requests, "/api/v1/format");
    assert_eq!(
        bodies[0]["entries"][0]["entry_type"],
        serde_json::json!({"Other": "peer-review"})
    );
}

#[tokio::test]
async fn group_cite_sends_a_type_the_server_accepts() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    let doi = "10.5555/wire.group.1";
    mount_typed_lookup(&mock, doi, "journal-article").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format/group-cite"))
        .respond_with(strict_server(
            serde_json::json!({"plain": "(Example, 2026)"}),
        ))
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .group_cite(Parameters(GroupCiteArgs {
            dois: vec![doi.into()],
            style: "apa".into(),
        }))
        .await;

    assert_eq!(text, "Grouped Citation: (Example, 2026)");
    let requests = mock.received_requests().await.expect("recorded");
    let bodies = posted_bodies(&requests, "/api/v1/format/group-cite");
    assert_eq!(bodies[0]["entries"][0]["entry_type"], "Article");
}

#[tokio::test]
async fn batch_format_sends_a_type_the_server_accepts() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    let doi = "10.5555/wire.batch.1";
    mount_typed_lookup(&mock, doi, "proceedings-article").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(strict_server(serde_json::json!({
            "entries": [{"intext_plain": "[1]", "bib_plain": "Example (2026)."}]
        })))
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .batch_format(Parameters(crate::tool_args::BatchArgs {
            citations: vec![doi.into()],
            style: default_style(),
            locale: "en-US".into(),
            use_live_queries: false,
        }))
        .await;

    assert!(text.starts_with("[1] Example (2026)."), "{text}");
    let requests = mock.received_requests().await.expect("recorded");
    let bodies = posted_bodies(&requests, "/api/v1/format");
    assert_eq!(bodies[0]["entries"][0]["entry_type"], "InProceedings");
}

#[tokio::test]
async fn citation_keys_send_a_type_the_server_accepts() {
    let _key = EnvGuard::unset("OOKCITE_API_KEY");
    let mock = MockServer::start().await;
    let doi = "10.5555/wire.keys.1";
    mount_typed_lookup(&mock, doi, "book-chapter").await;
    Mock::given(method("POST"))
        .and(path("/api/v1/citation-keys"))
        .respond_with(strict_server(serde_json::json!({"keys": ["example2026"]})))
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .generate_citation_keys(Parameters(GenerateCitationKeysArgs {
            dois: vec![doi.into()],
        }))
        .await;

    assert!(text.contains("example2026"), "{text}");
    let requests = mock.received_requests().await.expect("recorded");
    let bodies = posted_bodies(&requests, "/api/v1/citation-keys");
    assert_eq!(bodies[0]["entries"][0]["entry_type"], "InCollection");
}

#[tokio::test]
async fn batch_add_sends_a_type_the_server_accepts() {
    let mock = MockServer::start().await;
    let doi = "10.5555/wire.add.1";
    mount_typed_lookup(&mock, doi, "journal-article").await;
    Mock::given(method("GET"))
        .and(path("/api/v1/collections"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
            {"id": "col-1", "name": "Wire"}
        ])))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/collections/col-1/entries/batch"))
        .respond_with(strict_server(serde_json::json!({
            "added": 1,
            "duplicates_skipped": 0
        })))
        .mount(&mock)
        .await;

    let text = test_server(&mock.uri())
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "Wire".into(),
            queries: vec![doi.into()],
            use_live_queries: false,
        }))
        .await;

    assert!(text.contains("Added 1 to 'Wire'"), "{text}");
    let requests = mock.received_requests().await.expect("recorded");
    let bodies = posted_bodies(&requests, "/api/v1/collections/col-1/entries/batch");
    assert_eq!(bodies[0]["entries"][0]["entry_type"], "Article");
}

#[tokio::test]
async fn format_entries_csl_sends_a_type_the_server_accepts() {
    let mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/format"))
        .respond_with(strict_server(
            serde_json::json!({"plain": "Thesis (2026)."}),
        ))
        .mount(&mock)
        .await;
    let entry = typed_record("10.5555/wire.csl.1", "dissertation");

    let text = test_server(&mock.uri())
        .format_entries_csl(std::slice::from_ref(&entry), "apa", "en-US")
        .await;

    assert_eq!(text.unwrap(), "Thesis (2026).");
    let requests = mock.received_requests().await.expect("recorded");
    let bodies = posted_bodies(&requests, "/api/v1/format");
    assert_eq!(bodies[0]["entries"][0]["entry_type"], "Thesis");
    assert_eq!(entry["entry_type"], "dissertation");
}

#[tokio::test]
async fn usage_for_an_unlimited_plan_says_unlimited() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "operator",
            "authenticated": true,
            "daily": {"limit": 4294967295u64, "remaining": 4294967295u64}
        })))
        .expect(1)
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .usage(Parameters(UsageArgs {}))
        .await;

    assert!(out.contains("Plan: operator"), "{out}");
    assert!(out.contains("Daily lookups: unlimited"), "{out}");
    assert!(!out.contains("4294967295"), "{out}");
    assert!(!out.contains("Near"), "{out}");
}

#[tokio::test]
async fn usage_near_the_cap_still_warns() {
    let mock = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v1/me/usage"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "plan": "free",
            "authenticated": true,
            "daily": {"limit": 60, "remaining": 6}
        })))
        .mount(&mock)
        .await;

    let out = test_server(&mock.uri())
        .usage(Parameters(UsageArgs {}))
        .await;

    assert!(out.contains("Daily lookups: 6 remaining of 60"), "{out}");
    assert!(out.contains("(6/60)"), "{out}");
}

#[tokio::test]
async fn render_collection_bib_preserves_entry_order_under_concurrent_execution() {
    let mock = MockServer::start().await;
    let delayed_items = [
        (
            "10.5555/order.1",
            "Alpha ordering study",
            "Alpha",
            2021,
            120u64,
        ),
        (
            "10.5555/order.2",
            "Beta ordering study",
            "Beta",
            2022,
            80u64,
        ),
        (
            "10.5555/order.3",
            "Gamma ordering study",
            "Gamma",
            2023,
            40u64,
        ),
        (
            "10.5555/order.4",
            "Delta ordering study",
            "Delta",
            2024,
            0u64,
        ),
    ];

    for (doi, title, family, year, delay_ms) in delayed_items {
        mount_registered(&mock, doi).await;
        Mock::given(method("GET"))
            .and(path(doi_http_path("/works", doi)))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_delay(std::time::Duration::from_millis(delay_ms))
                    .set_body_json(serde_json::json!({
                        "message": {
                            "type": "journal-article",
                            "title": [title],
                            "container-title": ["Journal of Ordering"],
                            "DOI": doi,
                            "author": [{"given": "A.", "family": family}],
                            "issued": {"date-parts": [[year]]}
                        }
                    })),
            )
            .expect(1)
            .mount(&mock)
            .await;
    }

    let entries = vec![
        serde_json::json!({
            "id": "e1",
            "metadata": {
                "entry_type": "article",
                "title": "Alpha ordering study",
                "doi": "10.5555/order.1",
                "journal": "Journal of Ordering",
                "authors": [{"family": "Alpha", "given": "A."}],
                "date": {"year": 2021}
            }
        }),
        serde_json::json!({
            "id": "e2",
            "metadata": {
                "entry_type": "article",
                "title": "Beta ordering study",
                "doi": "10.5555/order.2",
                "journal": "Journal of Ordering",
                "authors": [{"family": "Beta", "given": "A."}],
                "date": {"year": 2022}
            }
        }),
        serde_json::json!({
            "id": "e-local",
            "metadata": {
                "entry_type": "misc",
                "title": "Local interleaved note",
                "authors": [{"family": "Middle", "given": "M."}],
                "date": {"year": 2022}
            }
        }),
        serde_json::json!({
            "id": "e3",
            "metadata": {
                "entry_type": "article",
                "title": "Gamma ordering study",
                "doi": "10.5555/order.3",
                "journal": "Journal of Ordering",
                "authors": [{"family": "Gamma", "given": "A."}],
                "date": {"year": 2023}
            }
        }),
        serde_json::json!({
            "id": "e4",
            "metadata": {
                "entry_type": "article",
                "title": "Delta ordering study",
                "doi": "10.5555/order.4",
                "journal": "Journal of Ordering",
                "authors": [{"family": "Delta", "given": "A."}],
                "date": {"year": 2024}
            }
        }),
    ];

    let bib = test_server(&mock.uri())
        .with_providers(mock.uri())
        .render_collection_bib(&entries, BibOptions::default())
        .await;

    let expected_titles = [
        "Alpha ordering study",
        "Beta ordering study",
        "Local interleaved note",
        "Gamma ordering study",
        "Delta ordering study",
    ];
    let positions: Vec<usize> = expected_titles
        .iter()
        .map(|title| {
            bib.find(title)
                .unwrap_or_else(|| panic!("missing {title:?} in rendered BibTeX:\n{bib}"))
        })
        .collect();
    assert!(
        positions.windows(2).all(|pair| pair[0] < pair[1]),
        "rendered BibTeX must preserve entry order: positions={positions:?}\n{bib}"
    );
    for (doi, _, _, _, _) in delayed_items {
        assert!(
            bib.contains(doi),
            "missing {doi} in rendered BibTeX:\n{bib}"
        );
    }
}

#[tokio::test]
async fn read_capped_api_json_parses_within_cap_and_rejects_oversized_2xx() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mock = MockServer::start().await;
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("build local test client");

    // Valid JSON within cap parses cleanly.
    Mock::given(method("GET"))
        .and(path("/ok"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_json(serde_json::json!({"title": "Small Record", "count": 3})),
        )
        .expect(1)
        .mount(&mock)
        .await;
    let ok_resp = client
        .get(format!("{}/ok", mock.uri()))
        .send()
        .await
        .expect("send /ok");
    let parsed: serde_json::Value = read_capped_api_json(ok_resp, 256)
        .await
        .expect("valid JSON within cap should parse");
    assert_eq!(parsed["title"], "Small Record");
    assert_eq!(parsed["count"], 3);

    // Exact boundary (`body.len() == max_bytes`) is accepted.
    let exact_body = br#"{"ok":true}"#;
    Mock::given(method("GET"))
        .and(path("/exact"))
        .respond_with(ResponseTemplate::new(200).set_body_bytes(exact_body.to_vec()))
        .expect(1)
        .mount(&mock)
        .await;
    let exact_resp = client
        .get(format!("{}/exact", mock.uri()))
        .send()
        .await
        .expect("send /exact");
    let exact: serde_json::Value = read_capped_api_json(exact_resp, exact_body.len())
        .await
        .expect("exact boundary body should parse");
    assert_eq!(exact["ok"], true);

    // Oversized 2xx response with Content-Length is rejected cleanly.
    let oversized = serde_json::json!({"pad": "x".repeat(128)}).to_string();
    assert!(oversized.len() > 64);
    Mock::given(method("GET"))
        .and(path("/too-big"))
        .respond_with(ResponseTemplate::new(200).set_body_string(oversized))
        .expect(1)
        .mount(&mock)
        .await;
    let big_resp = client
        .get(format!("{}/too-big", mock.uri()))
        .send()
        .await
        .expect("send /too-big");
    let err = read_capped_api_json::<serde_json::Value>(big_resp, 64)
        .await
        .expect_err("oversized 2xx body must be rejected");
    assert!(err.contains("exceeded 64 bytes"), "{err}");

    // Chunked 2xx stream without Content-Length is aborted as soon as
    // cumulative streamed bytes pass the cap.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind chunked listener");
    let addr = listener.local_addr().expect("listener addr");
    tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let mut req_buf = [0u8; 1024];
        let _ = socket.read(&mut req_buf).await;
        let head =
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n";
        if socket.write_all(head.as_bytes()).await.is_err() {
            return;
        }
        let chunk = format!("{:x}\r\n{}\r\n", 48, "x".repeat(48));
        while socket.write_all(chunk.as_bytes()).await.is_ok() {}
    });
    let chunked_resp = client
        .get(format!("http://{addr}/stream"))
        .send()
        .await
        .expect("send chunked stream");
    let chunked_err = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        read_capped_api_json::<serde_json::Value>(chunked_resp, 64),
    )
    .await
    .expect("capped reader must not hang on endless chunked stream")
    .expect_err("oversized chunked 2xx stream must be rejected");
    assert!(chunked_err.contains("exceeded 64 bytes"), "{chunked_err}");
}

#[tokio::test(flavor = "current_thread")]
async fn overrides_async_load_and_update_round_trip_off_worker() {
    use fs4::FileExt;

    let dir = tempfile::tempdir().expect("create override tempdir");
    let server = test_server("http://127.0.0.1:9")
        .with_overrides(overrides::OverrideStore::Enabled(dir.path().to_path_buf()));

    // Round-trip an async off-worker metadata edit.
    let saved = server
        .record_local_override(
            UpdateEntryMetadataArgs {
                collection: "paper".into(),
                entry_id: "e1".into(),
                title: Some("{PACKMOL}: A package".into()),
                citation_key: Some("martinezPackmol2009".into()),
                ..Default::default()
            },
            "e1",
            &serde_json::json!({"doi": "10.1002/jcc.21224"}),
        )
        .await;
    match saved {
        LocalOverride::Saved(msg) => {
            assert!(msg.contains("10.1002/jcc.21224"), "{msg}");
            assert!(msg.contains("collection 'paper'"), "{msg}");
        }
        LocalOverride::Off => panic!("expected LocalOverride::Saved, got Off"),
        LocalOverride::Failed(err) => panic!("expected LocalOverride::Saved, got Failed({err})"),
    }

    // Round-trip async off-worker source persistence.
    let recorded = server
        .record_override_sources(
            "paper",
            vec![crate::bib_source::PairedSource {
                entry_id: Some("e2".into()),
                doi: None,
                source: crate::bib_source::BibSource {
                    key: "nimbus110".into(),
                    entry_type: "manual".into(),
                    fields: vec![("title".into(), "Nimbus specification".into())],
                    separators: Vec::new(),
                },
            }],
        )
        .await
        .expect("record_override_sources should succeed off-worker");
    assert_eq!(recorded.kept, 1, "{recorded:?}");

    let overrides::Loaded::Store(loaded) = server.load_overrides_for_export("paper").await else {
        panic!("expected overrides::Loaded::Store for 'paper'");
    };
    let doi_entry = loaded
        .entries
        .get("doi:10.1002/jcc.21224")
        .expect("metadata override must persist");
    assert_eq!(
        doi_entry.fields.get("title").and_then(|v| v.as_deref()),
        Some("{PACKMOL}: A package")
    );
    assert_eq!(
        doi_entry
            .fields
            .get("citation_key")
            .and_then(|v| v.as_deref()),
        Some("martinezPackmol2009")
    );
    let source_entry = loaded
        .entries
        .get("id:e2")
        .expect("source override must persist");
    assert_eq!(
        source_entry.source.as_ref().map(|src| src.key.as_str()),
        Some("nimbus110")
    );

    // Verify flock contention runs on Tokio's blocking pool rather than
    // stalling the current-thread runtime worker.
    let lock_path = dir
        .path()
        .join(format!("{}.lock", overrides::file_name("contended")));
    let lock_file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .expect("open lock file");
    FileExt::lock(&lock_file).expect("acquire test advisory lock");

    let writer = server.clone();
    let write_task = tokio::spawn(async move {
        let current = serde_json::json!({});
        writer
            .record_local_override(
                UpdateEntryMetadataArgs {
                    collection: "contended".into(),
                    entry_id: "e9".into(),
                    title: Some("Unblocked write".into()),
                    ..Default::default()
                },
                "e9",
                &current,
            )
            .await
    });

    // If `record_local_override` blocked the current-thread worker directly,
    // this timer would never fire and the lock would never be released.
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    let _ = FileExt::unlock(&lock_file);
    drop(lock_file);

    let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), write_task)
        .await
        .expect("off-worker override update must not stall the runtime")
        .expect("write task join");
    assert!(
        matches!(outcome, LocalOverride::Saved(_)),
        "contended override write should save once lock is released"
    );

    let overrides::Loaded::Store(contended) = server.load_overrides_for_export("contended").await
    else {
        panic!("expected overrides::Loaded::Store for 'contended'");
    };
    let entry = contended
        .entries
        .get("id:e9")
        .expect("contended override must persist");
    assert_eq!(
        entry.fields.get("title").and_then(|v| v.as_deref()),
        Some("Unblocked write")
    );
}

#[tokio::test]
async fn batch_resolve_preserves_ambiguous_conflict_disagreement_and_order_for_preprint_cases() {
    let cases = [
        (
            "Preprint One Benchmarking Reasoning Under Shift",
            serde_json::json!({
                "status": "ok",
                "query_type": "text",
                "match_type": "candidate_list",
                "verification": {"status": "ambiguous", "confidence": 0.630},
                "candidates": [{
                    "score": 0.630,
                    "metadata": work(
                        "Preprint One Benchmarking Reasoning Under Shift",
                        "Chen",
                        2024,
                        "10.18653/v1/2024.emnlp-main.840"
                    )
                }],
                "field_validation": [{"field": "year", "outcome": "disagree"}]
            }),
            "10.18653/v1/2024.emnlp-main.840",
            Some("0.630"),
            true,
        ),
        (
            "Preprint Two Structured Citation Extraction",
            serde_json::json!({
                "status": "ok",
                "query_type": "text",
                "match_type": "candidate_list",
                "verification": {"status": "ambiguous", "confidence": 0.630},
                "candidates": [{
                    "score": 0.630,
                    "metadata": work(
                        "Preprint Two Structured Citation Extraction",
                        "Patel",
                        2021,
                        "10.1109/jcdl52503.2021.00029"
                    )
                }],
                "field_validation": [{"field": "year", "outcome": "disagree"}]
            }),
            "10.1109/jcdl52503.2021.00029",
            Some("0.630"),
            true,
        ),
        (
            "Preprint Three Open Literature Synthesis",
            serde_json::json!({
                "status": "ok",
                "query_type": "text",
                "match_type": "candidate_list",
                "verification": {"status": "ambiguous", "confidence": 0.496},
                "candidates": [{
                    "score": 0.496,
                    "metadata": work(
                        "Unrelated Book Chapter",
                        "Keller",
                        2020,
                        "10.5281/zenodo.4242134"
                    )
                }]
            }),
            "10.5281/zenodo.4242134",
            Some("0.496"),
            false,
        ),
        (
            "Preprint Four Exact Title Matching Intended Work",
            serde_json::json!({
                "status": "ok",
                "query_type": "text",
                "match_type": "candidate_list",
                "verification": {"status": "ambiguous", "confidence": 0.630},
                "candidates": [{
                    "score": 0.630,
                    "metadata": work(
                        "Preprint Four Exact Title Matching Intended Work",
                        "Singh",
                        2023,
                        "10.48550/arXiv.2310.04678"
                    )
                }]
            }),
            "10.48550/arxiv.2310.04678",
            Some("0.630"),
            false,
        ),
    ];

    for reversed in [false, true] {
        let mut ordered: Vec<_> = cases.iter().collect();
        if reversed {
            ordered.reverse();
        }
        let citations: Vec<String> = ordered
            .iter()
            .map(|(title, _, _, _, _)| (*title).to_string())
            .chain([
                "Preprint Four Exact Title Matching Intended Work 10.48550/arxiv.2612.23488"
                    .to_string(),
                "Missing Index Citation".to_string(),
            ])
            .collect();

        let mut results: Vec<serde_json::Value> = ordered
            .iter()
            .enumerate()
            .rev()
            .map(|(idx, (_, body, _, _, _))| {
                let mut item = body.clone();
                item["index"] = serde_json::json!(idx);
                item
            })
            .collect();
        results.push(serde_json::json!({
            "index": 4,
            "status": "ok",
            "match_type": "exact",
            "verification": {"status": "verified", "confidence": 1.0},
            "paper": work(
                "Preprint Four Exact Title Matching Intended Work",
                "Singh",
                2023,
                "10.48550/arXiv.2310.04678"
            )
        }));
        results.push(serde_json::json!({
            "index": 99,
            "status": "ok",
            "match_type": "exact",
            "verification": {"status": "verified", "confidence": 1.0},
            "paper": work("Out Of Range", "Ghost", 2020, "10.5555/out.of.range")
        }));

        let mock = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/v1/resolve/batch"))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "results": results })),
            )
            .expect(1)
            .mount(&mock)
            .await;

        let out = test_server(&mock.uri())
            .batch_resolve(Parameters(BatchResolveArgs {
                citations: citations.clone(),
                use_live_queries: false,
            }))
            .await;
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), 6, "{out}");
        for (idx, (title, _, expected_doi, conf, has_year_disagree)) in ordered.iter().enumerate() {
            let line = lines[idx];
            assert!(
                line.starts_with(&format!(
                    "{}. AMBIGUOUS | {title} | top candidate:",
                    idx + 1
                )),
                "{line}"
            );
            assert!(!line.contains("RESOLVED"), "{line}");
            assert!(line.contains(expected_doi), "{line}");
            if let Some(conf) = conf {
                assert!(line.contains(&format!("(confidence: {conf})")), "{line}");
            }
            assert_eq!(
                line.contains("disagrees: year"),
                *has_year_disagree,
                "{line}"
            );
        }
        assert!(
            lines[4].starts_with("5. NO CONFIDENT MATCH | "),
            "{}",
            lines[4]
        );
        assert!(!lines[4].contains("RESOLVED"), "{}", lines[4]);
        assert_eq!(lines[5], "6. NO RESULT | Missing Index Citation");
    }
}

#[tokio::test]
async fn ambiguous_and_incomplete_resolve_never_auto_saves_and_surfaces_retry_hint() {
    let hint = crate::resolve_helpers::INCOMPLETE_RETRY_HINT;
    let candidate = work(
        "Partial Match Candidate Title",
        "Singh",
        2026,
        "10.48550/arxiv.2612.23488",
    );
    let ambiguous_partial = serde_json::json!({
        "query_type": "text",
        "match_type": "partial_candidate_list",
        "verification": {"status": "ambiguous", "confidence": 0.630},
        "incomplete": true,
        "candidates": [{"score": 0.630, "metadata": candidate}],
    });

    let mock = MockServer::start().await;
    mount_search(&mock, ambiguous_partial.clone(), serde_json::json!([])).await;
    for route in [
        "/api/v1/format",
        "/api/v1/collections/col-1/entries",
        "/api/v1/collections/col-1/entries/batch",
    ] {
        Mock::given(method("POST"))
            .and(path(route))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
    }
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve/batch"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "results": [{
                "index": 0,
                "status": "ok",
                "query_type": "text",
                "match_type": "partial_candidate_list",
                "verification": {"status": "ambiguous", "confidence": 0.630},
                "incomplete": true,
                "candidates": [{"score": 0.630, "metadata": candidate}]
            }]
        })))
        .mount(&mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve/debug"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "cleaned_query": "Partial Match Candidate Title",
            "search_query": "Partial Match Candidate Title",
            "weight_source": "built_in",
            "final_response": ambiguous_partial,
            "backends": []
        })))
        .mount(&mock)
        .await;

    let server = test_server(&mock.uri());
    let added_one = server
        .add_to_collection(Parameters(AddToCollectionArgs {
            collection: "Lab".into(),
            query: "Partial Match Candidate Title".into(),
            use_live_queries: false,
        }))
        .await;
    assert!(added_one.starts_with("Ambiguous match for "), "{added_one}");
    assert!(added_one.contains(hint), "{added_one}");

    let batch_added = server
        .batch_add_to_collection(Parameters(BatchAddArgs {
            collection: "Lab".into(),
            queries: vec!["Partial Match Candidate Title".into()],
            use_live_queries: false,
        }))
        .await;
    assert!(
        batch_added.starts_with("No citations resolved."),
        "{batch_added}"
    );
    assert!(batch_added.contains(hint), "{batch_added}");

    let formatted = server
        .batch_format(Parameters(BatchArgs {
            citations: vec!["Partial Match Candidate Title".into()],
            style: "apa".into(),
            locale: "en-US".into(),
            use_live_queries: false,
        }))
        .await;
    assert!(
        formatted.starts_with("No citations resolved."),
        "{formatted}"
    );
    assert!(formatted.contains(hint), "{formatted}");

    let batch_resolved = server
        .batch_resolve(Parameters(BatchResolveArgs {
            citations: vec!["Partial Match Candidate Title".into()],
            use_live_queries: false,
        }))
        .await;
    assert!(
        batch_resolved.starts_with("1. AMBIGUOUS | "),
        "{batch_resolved}"
    );
    assert!(batch_resolved.contains(hint), "{batch_resolved}");

    let debugged = server
        .debug_resolve(Parameters(DebugResolveArgs {
            text: "Partial Match Candidate Title".into(),
        }))
        .await;
    assert!(debugged.contains("Incomplete: true"), "{debugged}");
    assert!(debugged.contains(hint), "{debugged}");

    let reverse_mock = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/api/v1/reverse"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .expect(1)
        .mount(&reverse_mock)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v1/resolve"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "query_type": "text",
            "match_type": "partial_candidate_list",
            "verification": {"status": "unresolved"},
            "incomplete": true,
            "candidates": []
        })))
        .expect(1)
        .mount(&reverse_mock)
        .await;
    let empty_incomplete = test_server(&reverse_mock.uri())
        .reverse_lookup(Parameters(ReverseArgs {
            text: "Timed Out Query Title".into(),
            author: None,
            journal: None,
            year: None,
            orcid: None,
            use_live_queries: false,
        }))
        .await;
    assert!(
        empty_incomplete.contains("No matches found"),
        "{empty_incomplete}"
    );
    assert!(empty_incomplete.contains(hint), "{empty_incomplete}");
}
