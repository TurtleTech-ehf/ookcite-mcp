//! Provider HTTP client helpers, capped response reading, handle verdicts, and
//! DOI lookup provenance structures shared across MCP tool handlers.

use super::discovery;
use crate::constants::build_provider_client;
use std::time::Instant;

pub(super) fn provider_client(
    bases: Option<&crate::providers::ProviderBases>,
    timeout_secs: u64,
) -> Result<reqwest::Client, reqwest::Error> {
    let hosts = bases
        .map(crate::providers::ProviderBases::hosts)
        .unwrap_or_default();
    build_provider_client(timeout_secs, hosts)
}

pub(super) enum ProviderRead {
    TooLarge,
    Redirect,
    /// The request or the body read failed in transport. Holds the cause.
    Failed(String),
    /// A non-success answer. It keeps its status and `Retry-After`.
    Status(discovery::ProviderStatus),
}

pub(super) struct AuditAccess {
    pub(super) has_key: bool,
    pub(super) remaining: Option<u32>,
    pub(super) limit: Option<u32>,
    pub(super) plan: String,
    /// `/me` returned 2xx, or there is no key to check.
    pub(super) checked: bool,
    pub(super) rejected: Option<String>,
}

impl AuditAccess {
    pub(super) fn anonymous() -> Self {
        Self {
            has_key: false,
            remaining: None,
            limit: None,
            plan: String::new(),
            checked: true,
            rejected: None,
        }
    }

    pub(super) fn unchecked() -> Self {
        Self {
            has_key: true,
            remaining: None,
            limit: None,
            plan: String::new(),
            checked: false,
            rejected: None,
        }
    }
}

pub(super) fn provider_failure(doi: &str, error: ProviderRead) -> String {
    match error {
        ProviderRead::TooLarge => format!(
            "ERROR {doi} : provider response exceeded {} bytes",
            crate::constants::PROVIDER_BODY_LIMIT
        ),
        ProviderRead::Redirect => format!("ERROR {doi} : provider redirect refused"),
        ProviderRead::Failed(cause) => format!("UNREACHABLE {doi} : {cause}"),
        ProviderRead::Status(status) => status.text(&format!("{} for doi:{doi}", status.host())),
    }
}

/// doi.org's handle API answers `responseCode` 1 for a registered handle and
/// 100 for one that does not exist. Anything else, including a body that is
/// not JSON, a missing or non-numeric code, or another code (2 is a server
/// error, 200 is "values not found"), says nothing about the DOI. It is an
/// error, not a verdict, so it can never become "not registered".
pub(super) fn handle_verdict(bytes: &[u8]) -> Result<bool, String> {
    let body: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|_| "the body is not JSON".to_string())?;
    let code = match body.get("responseCode") {
        Some(serde_json::Value::Number(number)) => number.as_i64().or_else(|| {
            number
                .as_f64()
                .filter(|value| value.fract() == 0.0)
                .map(|value| value as i64)
        }),
        Some(_) => None,
        None => return Err("it has no responseCode".to_string()),
    };
    match code {
        Some(1) => Ok(true),
        Some(100) => Ok(false),
        Some(other) => Err(format!("responseCode {other}")),
        None => Err("responseCode is not a number".to_string()),
    }
}

pub(super) fn provider_send_error(doi: &str, error: &reqwest::Error) -> String {
    provider_failure(doi, provider_read_error(error))
}

pub(super) fn provider_read_error(error: &reqwest::Error) -> ProviderRead {
    if error.is_redirect() || error.to_string().contains("provider redirect refused") {
        ProviderRead::Redirect
    } else {
        ProviderRead::Failed(transport_cause(error))
    }
}

/// Why a provider request failed, without the URL: what happened, to which
/// host, and the underlying causes. A timeout, a refused connection and a
/// DNS failure read differently, and the caller needs to know which.
pub(crate) fn transport_cause(error: &reqwest::Error) -> String {
    let host = error
        .url()
        .and_then(|url| url.host_str())
        .unwrap_or("the provider");
    let what = if error.is_timeout() {
        format!("timed out reading {host}")
    } else if error.is_connect() {
        format!("could not connect to {host}")
    } else if error.is_body() || error.is_decode() {
        format!("the response from {host} ended early")
    } else {
        format!("the request to {host} failed")
    };
    let mut causes: Vec<String> = Vec::new();
    let mut source = std::error::Error::source(error);
    while let Some(inner) = source {
        let text = inner.to_string();
        if !text.is_empty() && !causes.contains(&text) {
            causes.push(text);
        }
        source = inner.source();
    }
    let detail: String = causes.join(": ").chars().take(160).collect();
    if detail.is_empty() {
        what
    } else {
        format!("{what} ({detail})")
    }
}

/// Read a provider body until it ends or it passes [`PROVIDER_BODY_LIMIT`].
pub(super) async fn read_capped_body(
    mut response: reqwest::Response,
) -> Result<Vec<u8>, ProviderRead> {
    let mut buf = Vec::new();
    loop {
        let next = response
            .chunk()
            .await
            .map_err(|error| provider_read_error(&error))?;
        let Some(chunk) = next else {
            return Ok(buf);
        };
        if buf.len().saturating_add(chunk.len()) > crate::constants::PROVIDER_BODY_LIMIT {
            return Err(ProviderRead::TooLarge);
        }
        buf.extend_from_slice(&chunk);
    }
}

pub(crate) async fn read_capped_api_body(
    response: reqwest::Response,
    source: &str,
) -> Result<Vec<u8>, String> {
    read_capped_body(response)
        .await
        .map_err(|error| provider_failure(source, error))
}

pub(crate) struct DoiLookup {
    pub metadata: serde_json::Value,
    pub retrieved_at: Instant,
    pub from_cache: bool,
    /// Where the record came from.
    ///
    /// `Corpus` is a hit on `/api/v1/lookup/doi`. `NotInCorpus` is a 404 on
    /// that lookup paired with a publisher record: the DOI is registered
    /// and the registrar answered, but OokCite's corpus did not. The verify
    /// head used to print INVALID for that case; the answer is NOT-IN-CORPUS
    /// because the paper exists and the fields below are the publisher's.
    pub source: DoiSource,
    /// The raw OokCite corpus response for this DOI, before provider fields
    /// were merged in. `None` when the corpus had no entry (NotInCorpus).
    /// Used to compute per-field provenance for the structured work record.
    pub stored_before_merge: Option<serde_json::Value>,
    /// The raw provider record (`{"crossref": ..}`, `{"datacite": ..}` or
    /// `{"zenodo": ..}`) that was merged into the metadata, when any.
    pub provider_record: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DoiSource {
    Corpus,
    NotInCorpus,
}

impl DoiLookup {
    pub(super) fn freshness_line(&self) -> String {
        let age_secs = self.retrieved_at.elapsed().as_secs();
        let source = if self.from_cache { "cached" } else { "live" };
        let origin = match self.source {
            DoiSource::Corpus => "ookcite corpus",
            DoiSource::NotInCorpus => {
                "publisher record (not in OokCite corpus; Crossref or DataCite)"
            }
        };
        format!("Metadata: {source} (retrieved {age_secs}s ago) from {origin}")
    }
}

/// Only an OokCite 404 continues to the publisher. A 429, 401, or 5xx stays an error.
pub(super) fn corpus_response_is_a_miss(status: reqwest::StatusCode) -> bool {
    status.as_u16() == 404
}

pub(super) fn member_failure_is_degraded(reason: &str) -> bool {
    reason.contains("RATE LIMITED")
        || reason.contains("TIMEOUT")
        || reason.contains("TEMPORARY ERROR")
        || reason.contains("UNREACHABLE")
        || reason.contains("PAYMENT REQUIRED")
        || reason.contains("ACCESS DENIED")
        || reason.starts_with("ERROR ")
        || reason.starts_with("UNREGISTERED")
        || reason.starts_with("CLIENT ERROR")
}
