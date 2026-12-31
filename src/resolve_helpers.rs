//! Reverse-lookup and free-text resolve helpers.

use tokio::time::{sleep, Duration};

use crate::constants::rate_limit_hint;
use crate::http_error::{error_detail, failure_rank};
use crate::named_record::{choose, describe, field_validation_disagreements, TextMatch};
use crate::tool_args::ReverseArgs;
use ookcite_mcp::endpoints;

pub const INCOMPLETE_RETRY_HINT: &str =
    "incomplete: a source failed or timed out; retrying the same request may find more";

pub fn payload_is_incomplete(payload: &serde_json::Value) -> bool {
    payload["incomplete"].as_bool() == Some(true)
        || payload["match_type"]
            .as_str()
            .is_some_and(|mt| mt.eq_ignore_ascii_case("partial_candidate_list"))
}

#[derive(Debug)]
pub struct ReverseLookupMatch {
    pub output: String,
    pub top_score: f64,
    /// DOI of the hit that `top_score` describes, when that hit has one.
    pub top_doi: Option<String>,
}

pub fn format_reverse_lookup_payload(payload: &serde_json::Value) -> Option<ReverseLookupMatch> {
    // /api/v1/reverse returns a bare array; /api/v1/resolve returns an object
    // with candidates/paper. Accept both so reverse_lookup can use reverse.
    let array_candidates: Vec<serde_json::Value> = if let Some(arr) = payload.as_array() {
        arr.clone()
    } else {
        payload
            .get("candidates")
            .and_then(|value| value.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let mut out = Vec::new();
    let mut top_score = f64::NEG_INFINITY;
    let mut top_doi = None;
    // `/api/v1/resolve` answers with the chosen `paper` *and* keeps that
    // same record in `candidates`. Rendering both printed every top hit
    // twice, which read as the corpus holding duplicate works rather
    // than as a formatting bug. Remember what `paper` claimed so the
    // candidate loop can skip it. The paper's confidence is that
    // candidate's score. A fixed 100 hid a weak hit from the live fallback.
    let mut seen: Option<(String, String)> = None;
    let mut saw_paper = false;
    if let Some(paper) = payload.get("paper") {
        saw_paper = true;
        let title = paper["title"].as_str().unwrap_or("?");
        let doi = paper["doi"].as_str().unwrap_or("?");
        let journal = paper["journal"].as_str().unwrap_or("N/A");
        let authors = format_author_list(paper);
        let score = paper_candidate_score(paper, &array_candidates);
        out.push(format!(
            "1. [confidence:{score:.0}] title: {title} | {authors} | {journal} (doi:{doi})"
        ));
        top_score = score;
        top_doi = real_doi(doi);
        seen = Some((
            doi.trim().to_ascii_lowercase(),
            title.trim().to_ascii_lowercase(),
        ));
    }
    for c in array_candidates.iter() {
        let meta = c.get("metadata").unwrap_or(c);
        let title = meta["title"].as_str().unwrap_or("?");
        let doi = meta["doi"].as_str().unwrap_or("?");
        let journal = meta["journal"].as_str().unwrap_or("N/A");
        let authors = format_author_list(meta);
        let score = c["score"].as_f64().unwrap_or(0.0);
        if let Some((seen_doi, seen_title)) = seen.as_ref() {
            let cand_doi = doi.trim().to_ascii_lowercase();
            let cand_title = title.trim().to_ascii_lowercase();
            // Match on DOI when both carry one, else fall back to the
            // title: aggregator rows routinely arrive with no DOI at
            // all, and those are exactly the ones that duplicated.
            let same = if cand_doi != "?" && *seen_doi != "?" {
                cand_doi == *seen_doi
            } else {
                cand_title == *seen_title
            };
            if same {
                continue;
            }
        }
        if !saw_paper {
            if score > top_score {
                top_score = score;
                top_doi = real_doi(doi);
            } else if top_doi.is_none() {
                top_doi = real_doi(doi);
            }
        }
        out.push(format!(
            "{}. [confidence:{:.0}] title: {title} | {authors} | {journal} (doi:{doi})",
            out.len() + 1,
            score
        ));
    }
    if out.is_empty() {
        None
    } else {
        if payload_is_incomplete(payload) {
            out.push(format!("Note: {INCOMPLETE_RETRY_HINT}."));
        }
        if !top_score.is_finite() {
            top_score = 0.0;
        }
        Some(ReverseLookupMatch {
            output: out.join("\n"),
            top_score,
            top_doi,
        })
    }
}

fn real_doi(doi: &str) -> Option<String> {
    let doi = doi.trim();
    if doi.is_empty() || doi == "?" {
        None
    } else {
        Some(doi.to_string())
    }
}

fn paper_candidate_score(paper: &serde_json::Value, candidates: &[serde_json::Value]) -> f64 {
    let paper_doi = paper["doi"]
        .as_str()
        .unwrap_or("?")
        .trim()
        .to_ascii_lowercase();
    let paper_title = paper["title"]
        .as_str()
        .unwrap_or("?")
        .trim()
        .to_ascii_lowercase();
    candidates
        .iter()
        .find_map(|candidate| {
            let meta = candidate.get("metadata").unwrap_or(candidate);
            let doi = meta["doi"]
                .as_str()
                .unwrap_or("?")
                .trim()
                .to_ascii_lowercase();
            let title = meta["title"]
                .as_str()
                .unwrap_or("?")
                .trim()
                .to_ascii_lowercase();
            let same = if paper_doi != "?" && doi != "?" {
                paper_doi == doi
            } else {
                paper_title == title
            };
            if same {
                Some(candidate["score"].as_f64().unwrap_or(0.0))
            } else {
                None
            }
        })
        .unwrap_or(0.0)
}

fn format_author_list(meta: &serde_json::Value) -> String {
    let Some(authors) = meta.get("authors").and_then(|a| a.as_array()) else {
        return "Unknown author".into();
    };
    let names: Vec<String> = authors
        .iter()
        .take(3)
        .map(|a| {
            let given = a["given"].as_str().unwrap_or("").trim();
            let family = a["family"].as_str().unwrap_or("").trim();
            format!("{given} {family}").trim().to_string()
        })
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        "Unknown author".into()
    } else {
        names.join("; ")
    }
}

pub async fn classify_reverse_lookup_response(
    response: Result<reqwest::Response, reqwest::Error>,
) -> Result<Option<ReverseLookupMatch>, String> {
    classify_reverse_lookup_response_with_status(response)
        .await
        .map(|(hit, _)| hit)
}

pub async fn classify_reverse_lookup_response_with_status(
    response: Result<reqwest::Response, reqwest::Error>,
) -> Result<(Option<ReverseLookupMatch>, bool), String> {
    match response {
        Ok(resp) if resp.status().is_success() => {
            let bytes = crate::server::read_capped_api_body(resp, "reverse lookup").await?;
            let payload: serde_json::Value = serde_json::from_slice(&bytes)
                .map_err(|_| "ERROR reverse lookup : response was not valid JSON".to_string())?;
            let incomplete = payload_is_incomplete(&payload);
            Ok((format_reverse_lookup_payload(&payload), incomplete))
        }
        Ok(r) if r.status().as_u16() == 429 => Err(format!(
            "RATE LIMITED: {}\n{}",
            error_detail(r).await,
            rate_limit_hint()
        )),
        Ok(r) if matches!(r.status().as_u16(), 401 | 403) => {
            Err(format!("ACCESS DENIED: {}", error_detail(r).await))
        }
        Ok(r) if r.status().as_u16() == 504 || r.status().as_u16() == 408 => {
            Err(format!("TIMEOUT: {}", error_detail(r).await))
        }
        Ok(r) if r.status().is_server_error() => {
            Err(format!("TEMPORARY ERROR: {}", error_detail(r).await))
        }
        Ok(r) => Err(format!("CLIENT ERROR: {}", error_detail(r).await)),
        Err(e) => Err(format!(
            "Reverse lookup failed: {}",
            crate::policy::scrub_error(&e)
        )),
    }
}

/// Body for `/api/v1/reverse` — folds structured filters into free text so
/// author/orcid/year hints still bias the lexical search (same approach as
/// the OokCite web client).
pub fn reverse_lookup_body(args: &ReverseArgs) -> serde_json::Value {
    let mut parts = vec![args.text.trim().to_string()];
    if let Some(author) = &args.author {
        if !author.trim().is_empty() {
            parts.push(author.trim().to_string());
        }
    }
    if let Some(journal) = &args.journal {
        if !journal.trim().is_empty() {
            parts.push(journal.trim().to_string());
        }
    }
    if let Some(year) = args.year {
        parts.push(year.to_string());
    }
    if let Some(orcid) = &args.orcid {
        if !orcid.trim().is_empty() {
            parts.push(orcid.trim().to_string());
        }
    }
    serde_json::json!({
        "text": parts.join(" ").trim(),
        "use_neural": false
    })
}

/// Body for `/api/v1/resolve` when structured filters + live queries are needed.
pub fn reverse_lookup_resolve_body(
    args: &ReverseArgs,
    use_live_queries: bool,
) -> serde_json::Value {
    let mut body = resolve_text_body(&args.text, use_live_queries);
    let mut filters = serde_json::Map::new();
    if let Some(author) = &args.author {
        filters.insert("author".into(), serde_json::json!(author));
    }
    if let Some(journal) = &args.journal {
        filters.insert("journal".into(), serde_json::json!(journal));
    }
    if let Some(year) = args.year {
        filters.insert("year".into(), serde_json::json!(year));
    }
    if let Some(orcid) = &args.orcid {
        filters.insert("orcid".into(), serde_json::json!(orcid));
    }
    if !filters.is_empty() {
        body["filters"] = serde_json::Value::Object(filters);
    }
    body
}

/// Characters of a citation repeated in the line that calls it unresolved.
const EXCERPT_CHARS: usize = 60;

/// The start of a citation for an error line, cut between two characters.
/// Counted in bytes, the cut falls inside a letter as soon as a name before
/// it has an accent, and slicing there panics.
pub fn excerpt(citation: &str) -> &str {
    citation
        .char_indices()
        .nth(EXCERPT_CHARS)
        .map_or(citation, |(end, _)| &citation[..end])
}

pub fn format_resolve_candidates(
    query: &str,
    candidates: &[serde_json::Value],
    incomplete: bool,
) -> String {
    let mut lines = vec![format!("Ambiguous match for '{}'. Top candidates:", query)];
    for (idx, candidate) in candidates.iter().take(5).enumerate() {
        let meta = candidate.get("metadata").unwrap_or(candidate);
        let title = meta["title"].as_str().unwrap_or("?");
        let doi = meta["doi"].as_str().unwrap_or("?");
        let year = meta["date"]["year"]
            .as_i64()
            .map(|y| format!(" ({y})"))
            .unwrap_or_default();
        let journal = meta["journal"].as_str().unwrap_or("N/A");
        lines.push(format!(
            "{}. {}{} | {} | doi:{}",
            idx + 1,
            title,
            year,
            journal,
            doi
        ));
    }
    if incomplete {
        lines.push(format!("Note: {INCOMPLETE_RETRY_HINT}."));
    }
    lines.join("\n")
}

pub fn resolve_payload_metadata(payload: &serde_json::Value) -> Option<serde_json::Value> {
    if let Some(paper) = payload.get("paper").cloned() {
        return Some(paper);
    }

    let verified = payload
        .get("verification")
        .and_then(|value| value.get("status"))
        .and_then(|value| value.as_str())
        .is_some_and(|status| status.eq_ignore_ascii_case("verified"));

    if !verified {
        return None;
    }

    payload
        .get("candidates")
        .and_then(|value| value.as_array())
        .and_then(|candidates| candidates.first())
        .and_then(|candidate| candidate.get("metadata"))
        .cloned()
}

/// The DOI a metadata object names, lowercased and bare.
pub fn metadata_doi(metadata: &serde_json::Value) -> Option<String> {
    metadata
        .get("doi")
        .and_then(|value| value.as_str())
        .map(|doi| {
            doi.trim()
                .to_ascii_lowercase()
                .trim_start_matches("doi:")
                .to_string()
        })
        .filter(|doi| !doi.is_empty())
}

/// Whether the resolver's answer survives comparison with the ranked
/// candidates from `/api/v1/reverse`.
///
/// The two paths used to answer independently: whatever `/resolve`
/// returned was taken, and `/reverse` was consulted only when it
/// returned nothing. So a citation could format as a paper the ranker
/// placed third while its own top hit scored more than twice as high.
///
/// A resolver answer is kept when the ranker did not run, returned
/// nothing, or lists that DOI anywhere in its candidates. It loses only
/// when the ranker produced a set that does not contain it at all: an
/// answer absent from the ranked set was never ranked.
pub fn resolver_answer_agrees_with_ranking(
    resolved: &serde_json::Value,
    ranked: &[serde_json::Value],
) -> bool {
    if ranked.is_empty() {
        return true;
    }
    let Some(resolved_doi) = metadata_doi(resolved) else {
        return true;
    };
    ranked
        .iter()
        .filter_map(|item| item.get("metadata").and_then(metadata_doi))
        .any(|doi| doi == resolved_doi)
}

pub fn resolve_text_body(query: &str, use_live_queries: bool) -> serde_json::Value {
    serde_json::json!({
        "input": { "kind": "text", "text": query },
        "filters": {},
        "options": {
            "max_candidates": 5,
            "prefer_exact_identifier": true,
            "use_live_queries": use_live_queries
        }
    })
}

/// Body for `POST /api/v1/resolve/batch` in synchronous mode.
///
/// Each citation becomes one `ResolveRequest` with the same options
/// `resolve_text_body` uses for the single-citation path, so a batch and a
/// sequence of single calls rank identically. The `async` flag is left off:
/// async mode answers with a job id, and this server exposes no job-polling
/// tool to collect one.
pub fn batch_resolve_request_body(
    citations: &[String],
    use_live_queries: bool,
) -> serde_json::Value {
    let inputs: Vec<serde_json::Value> = citations
        .iter()
        .map(|c| resolve_text_body(c, use_live_queries))
        .collect();
    serde_json::json!({ "inputs": inputs })
}

/// One agent-facing line per input, in the order the caller supplied them.
///
/// The API returns each result tagged with its `index` in the request array and
/// failures do not abort the batch, so an item missing from `results` is
/// reported rather than silently dropped.
pub fn format_batch_resolve_results(
    citations: &[String],
    payload: &serde_json::Value,
) -> Vec<String> {
    let results = payload["results"].as_array().cloned().unwrap_or_default();
    let mut by_index: Vec<Option<&serde_json::Value>> = vec![None; citations.len()];
    let mut duplicate_index = vec![false; citations.len()];
    for r in &results {
        if let Some(idx) = r["index"]
            .as_u64()
            .and_then(|idx| usize::try_from(idx).ok())
            .filter(|idx| *idx < citations.len())
        {
            if by_index[idx].is_some() {
                duplicate_index[idx] = true;
            } else {
                by_index[idx] = Some(r);
            }
        }
    }
    citations
        .iter()
        .enumerate()
        .map(|(i, citation)| {
            let n = i + 1;
            if duplicate_index[i] {
                return format!(
                    "{n}. ERROR | {citation} | response contained duplicate result index"
                );
            }
            let Some(result) = by_index[i] else {
                return format!("{n}. NO RESULT | {citation}");
            };
            if result["status"].as_str() == Some("error") {
                let msg = result["message"].as_str().unwrap_or("resolve failed");
                return format!("{n}. ERROR | {citation} | {msg}");
            }
            let incomplete = payload_is_incomplete(result);
            let service_status = result["verification"]["status"].as_str();
            let match_type = result["match_type"].as_str();
            let disagreements = field_validation_disagreements(result);
            let explicit_ambiguous = service_status
                .is_some_and(|status| status.eq_ignore_ascii_case("ambiguous"))
                || (service_status.is_none()
                    && match_type.is_some_and(|mt| {
                        mt.eq_ignore_ascii_case("candidate_list")
                            || mt.eq_ignore_ascii_case("partial_candidate_list")
                    }));
            match choose(citation, result, &[]) {
                TextMatch::Named(meta) => {
                    let title = meta["title"].as_str().unwrap_or("?");
                    let doi = meta["doi"].as_str().unwrap_or("?");
                    let journal = meta["journal"].as_str().unwrap_or("N/A");
                    let year = meta["date"]["year"]
                        .as_i64()
                        .map(|y| format!(" ({y})"))
                        .unwrap_or_default();
                    let authors = format_author_list(&meta);
                    let mut line = format!(
                        "{n}. RESOLVED | {title}{year} | {authors} | {journal} | doi:{doi}"
                    );
                    if incomplete {
                        line.push_str(&format!(" | {INCOMPLETE_RETRY_HINT}"));
                    }
                    line
                }
                TextMatch::Closest(record) => {
                    let mut line = if explicit_ambiguous {
                        let conf = result["verification"]["confidence"]
                            .as_f64()
                            .map(|c| format!(" (confidence: {c:.3})"))
                            .unwrap_or_default();
                        format!(
                            "{n}. AMBIGUOUS | {citation} | top candidate: {}{conf}",
                            describe(&record)
                        )
                    } else {
                        format!(
                            "{n}. NO CONFIDENT MATCH | {citation} | closest record: {}",
                            describe(&record)
                        )
                    };
                    if !disagreements.is_empty() {
                        line.push_str(&format!(" | disagrees: {}", disagreements.join(", ")));
                    }
                    if incomplete {
                        line.push_str(&format!(" | {INCOMPLETE_RETRY_HINT}"));
                    }
                    line
                }
                TextMatch::Missing => {
                    let mut line = format!("{n}. NO CONFIDENT MATCH | {citation}");
                    if !disagreements.is_empty() {
                        line.push_str(&format!(" | disagrees: {}", disagreements.join(", ")));
                    }
                    if incomplete {
                        line.push_str(&format!(" | {INCOMPLETE_RETRY_HINT}"));
                    }
                    line
                }
            }
        })
        .collect()
}

/// The record for one citation of a batch.
#[derive(Debug)]
pub struct BatchItem {
    pub record: serde_json::Value,
    /// What the record puts differently than the citation.
    pub doubt: Option<String>,
}

impl From<serde_json::Value> for BatchItem {
    fn from(record: serde_json::Value) -> Self {
        Self {
            record,
            doubt: None,
        }
    }
}

/// What a batch of citations came to, in the order the caller gave them.
#[derive(Debug, Default)]
pub struct BatchOutcome {
    pub entries: Vec<serde_json::Value>,
    pub doubts: Vec<String>,
    /// A throttle or an outage comes before a citation that has no record.
    pub errors: Vec<String>,
}

impl BatchOutcome {
    pub fn of(items: impl IntoIterator<Item = Result<BatchItem, String>>) -> Self {
        let mut outcome = Self::default();
        for item in items {
            match item {
                Ok(BatchItem { record, doubt }) => {
                    outcome.entries.push(record);
                    outcome.doubts.extend(doubt);
                }
                Err(error) => outcome.errors.push(error),
            }
        }
        outcome.errors.sort_by_key(|error| failure_rank(error));
        outcome
    }
}

fn is_retryable_lookup_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 502..=504)
}

/// 503 search pressure and 504 budget timeout on `/reverse`.
pub fn is_reverse_pressure_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 503 | 504)
}

const DEFAULT_REVERSE_RETRY_SECS: u64 = 2;
const REVERSE_RETRY_CAP: Duration = Duration::from_secs(5);

/// Wait `Retry-After` seconds when that header is a delay, otherwise 2s,
/// without letting an upstream hold the tool call longer than five seconds.
pub fn reverse_retry_delay(retry_after: Option<&reqwest::header::HeaderValue>) -> Duration {
    retry_after
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(DEFAULT_REVERSE_RETRY_SECS))
        .min(REVERSE_RETRY_CAP)
}

/// POST `/reverse` once, then at most one more time after 503/504.
pub async fn send_reverse_with_one_retry(
    http: &reqwest::Client,
    api_base: &str,
    body: &serde_json::Value,
) -> Result<reqwest::Response, reqwest::Error> {
    let first = crate::inbound_auth::apply_api_bearer(
        http.post(endpoints::REVERSE.url(api_base, &[])).json(body),
        api_base,
        endpoints::REVERSE,
    )
    .send()
    .await?;
    if !is_reverse_pressure_status(first.status()) {
        return Ok(first);
    }
    sleep(reverse_retry_delay(
        first.headers().get(reqwest::header::RETRY_AFTER),
    ))
    .await;
    crate::inbound_auth::apply_api_bearer(
        http.post(endpoints::REVERSE.url(api_base, &[])).json(body),
        api_base,
        endpoints::REVERSE,
    )
    .send()
    .await
}

/// Attempts a repeatable request gets before its 502/503/504 is reported.
const IDEMPOTENT_READ_ATTEMPTS: u8 = 3;
/// Longest wait between two attempts, whatever `Retry-After` asks for.
const IDEMPOTENT_RETRY_CAP: Duration = Duration::from_secs(5);

/// Delay before the next attempt of a repeatable request.
pub fn idempotent_retry_delay(retry_after: Option<&reqwest::header::HeaderValue>) -> Duration {
    reverse_retry_delay(retry_after).min(IDEMPOTENT_RETRY_CAP)
}

/// Send a request that is safe to repeat, again after 502/503/504.
///
/// A restart of the API answers every route with 503 for about a minute and
/// a half, so one refusal says nothing about the store behind the route.
/// Callers pass a read, or a write the server itself treats as a duplicate.
pub async fn send_idempotent_with_retry<F>(make: F) -> Result<reqwest::Response, reqwest::Error>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let mut attempt = 1u8;
    loop {
        let response = make().send().await?;
        if attempt >= IDEMPOTENT_READ_ATTEMPTS || !is_retryable_lookup_status(response.status()) {
            return Ok(response);
        }
        attempt += 1;
        sleep(idempotent_retry_delay(
            response.headers().get(reqwest::header::RETRY_AFTER),
        ))
        .await;
    }
}

/// POST `/lookup/doi` with the same three attempts and `Retry-After` cap
/// as [`send_idempotent_with_retry`].
pub async fn lookup_doi_with_retry(
    http: &reqwest::Client,
    api_base: &str,
    doi: &str,
) -> Result<reqwest::Response, reqwest::Error> {
    send_idempotent_with_retry(|| {
        crate::inbound_auth::apply_api_bearer(
            http.post(endpoints::LOOKUP_DOI.url(api_base, &[]))
                .json(&serde_json::json!({ "doi": doi })),
            api_base,
            endpoints::LOOKUP_DOI,
        )
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::is_retryable_lookup_status;
    use super::{classify_reverse_lookup_response, format_reverse_lookup_payload};
    use reqwest::StatusCode;

    fn response(status: u16, body: &str) -> reqwest::Response {
        reqwest::Response::from(
            http::Response::builder()
                .status(status)
                .body(body.to_string())
                .unwrap(),
        )
    }

    #[tokio::test]
    async fn reverse_lookup_does_not_turn_client_failures_into_an_empty_result() {
        let unauthorized = classify_reverse_lookup_response(Ok(response(401, "expired token")))
            .await
            .expect_err("401 must reach the caller");
        assert!(unauthorized.starts_with("ACCESS DENIED:"), "{unauthorized}");
        assert!(unauthorized.contains("expired token"), "{unauthorized}");

        let invalid_request = classify_reverse_lookup_response(Ok(response(400, "invalid filter")))
            .await
            .expect_err("400 must reach the caller");
        assert!(
            invalid_request.starts_with("CLIENT ERROR:"),
            "{invalid_request}"
        );
        assert!(
            invalid_request.contains("invalid filter"),
            "{invalid_request}"
        );
    }

    #[tokio::test]
    async fn reverse_lookup_rejects_a_malformed_success_body() {
        let error = classify_reverse_lookup_response(Ok(response(200, "not json")))
            .await
            .expect_err("a malformed success body is an upstream failure");
        assert!(error.contains("not valid JSON"), "{error}");
    }

    #[tokio::test]
    async fn reverse_lookup_rejects_an_oversized_success_body() {
        let body = serde_json::json!({
            "candidates": [],
            "padding": "x".repeat(crate::constants::PROVIDER_BODY_LIMIT)
        })
        .to_string();
        let error = classify_reverse_lookup_response(Ok(response(200, &body)))
            .await
            .expect_err("an oversized success body is an upstream failure");
        assert!(
            error.contains(&crate::constants::PROVIDER_BODY_LIMIT.to_string()),
            "{error}"
        );
    }

    #[test]
    fn idempotent_retry_delay_is_capped() {
        let long = reqwest::header::HeaderValue::from_static("120");
        assert_eq!(
            super::idempotent_retry_delay(Some(&long)),
            std::time::Duration::from_secs(5)
        );
        assert_eq!(
            super::idempotent_retry_delay(None),
            std::time::Duration::from_secs(2)
        );
    }

    #[test]
    fn reverse_retry_delay_is_capped() {
        let long = reqwest::header::HeaderValue::from_static("120");
        assert_eq!(
            super::reverse_retry_delay(Some(&long)),
            std::time::Duration::from_secs(5)
        );
    }

    #[test]
    fn resolve_payload_does_not_repeat_the_chosen_paper() {
        // /api/v1/resolve returns the chosen record as `paper` and also
        // leaves it in `candidates`. Both were rendered, so every top
        // hit printed twice and read as a duplicated corpus record.
        let payload = serde_json::json!({
            "paper": {
                "title": "Nanometre-scale thermometry in a living cell",
                "journal": "RePEc: Research Papers in Economics"
            },
            "candidates": [{
                "score": 10000.0,
                "metadata": {
                    "title": "Nanometre-scale thermometry in a living cell",
                    "journal": "RePEc: Research Papers in Economics"
                }
            }]
        });
        let out = format_reverse_lookup_payload(&payload).expect("formatted");
        assert_eq!(
            out.output.lines().count(),
            1,
            "chosen paper must not repeat as a candidate: {}",
            out.output
        );
    }

    #[test]
    fn resolve_payload_keeps_genuinely_distinct_candidates() {
        let payload = serde_json::json!({
            "paper": { "title": "A", "doi": "10.1/a" },
            "candidates": [
                { "score": 9.0, "metadata": { "title": "A", "doi": "10.1/a" } },
                { "score": 5.0, "metadata": { "title": "B", "doi": "10.1/b" } }
            ]
        });
        let out = format_reverse_lookup_payload(&payload).expect("formatted");
        let lines: Vec<&str> = out.output.lines().collect();
        assert_eq!(
            lines.len(),
            2,
            "distinct candidate must survive: {}",
            out.output
        );
        assert!(
            lines[1].starts_with("2. "),
            "numbering must stay sequential: {}",
            lines[1]
        );
        assert!(lines[0].contains("[confidence:9]"));
        assert!(lines[0].contains("title: A"));
    }

    #[test]
    fn reverse_lookup_payload_names_confidence_and_title() {
        let payload = serde_json::json!([{
            "score": 95.0,
            "metadata": {
                "title": "Stimulated Optical Radiation in Ruby",
                "doi": "10.1038/187493a0",
                "journal": "Nature",
                "authors": [{"family": "Maiman", "given": "T. H."}]
            }
        }]);
        let out = format_reverse_lookup_payload(&payload).expect("formatted");
        assert!(out.output.contains("[confidence:95]"));
        assert!(out
            .output
            .contains("title: Stimulated Optical Radiation in Ruby"));
        assert!(!out.output.contains("[score:"));
    }

    #[test]
    fn lookup_retry_policy_stops_on_rate_limit() {
        assert!(!is_retryable_lookup_status(StatusCode::TOO_MANY_REQUESTS));
    }

    #[test]
    fn lookup_retry_policy_keeps_transient_gateway_retries() {
        for status in [
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert!(is_retryable_lookup_status(status), "status {status}");
        }
    }

    #[test]
    fn reverse_retry_policy_is_pressure_and_timeout_only() {
        use super::is_reverse_pressure_status;
        assert!(is_reverse_pressure_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_reverse_pressure_status(StatusCode::GATEWAY_TIMEOUT));
        assert!(!is_reverse_pressure_status(StatusCode::BAD_GATEWAY));
        assert!(!is_reverse_pressure_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(!is_reverse_pressure_status(StatusCode::REQUEST_TIMEOUT));
    }

    #[test]
    fn reverse_retry_delay_uses_retry_after_seconds_else_two() {
        use super::reverse_retry_delay;
        use reqwest::header::HeaderValue;
        use tokio::time::Duration;

        assert_eq!(reverse_retry_delay(None), Duration::from_secs(2));
        let zero = HeaderValue::from_static("0");
        assert_eq!(reverse_retry_delay(Some(&zero)), Duration::from_secs(0));
        let five = HeaderValue::from_static("5");
        assert_eq!(reverse_retry_delay(Some(&five)), Duration::from_secs(5));
        let padded = HeaderValue::from_static(" 3 ");
        assert_eq!(reverse_retry_delay(Some(&padded)), Duration::from_secs(3));
        let http_date = HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT");
        assert_eq!(
            reverse_retry_delay(Some(&http_date)),
            Duration::from_secs(2)
        );
    }
}

#[cfg(test)]
mod pooled_candidate_tests {
    use super::*;
    use serde_json::json;

    fn ranked(dois: &[&str]) -> Vec<serde_json::Value> {
        dois.iter()
            .map(|doi| json!({"metadata": {"doi": doi}}))
            .collect()
    }

    #[test]
    fn a_resolver_answer_the_ranker_also_lists_is_kept() {
        let resolved = json!({"doi": "10.1145/2009916.2010048"});
        assert!(resolver_answer_agrees_with_ranking(
            &resolved,
            &ranked(&["10.1145/3626772.3657906", "10.1145/2009916.2010048"]),
        ));
    }

    /// The shape that formatted a citation as the wrong paper: the
    /// resolver returned a record the ranker placed nowhere, while the
    /// ranker's own top hit was the paper asked for.
    #[test]
    fn a_resolver_answer_absent_from_the_ranking_loses() {
        let resolved = json!({"doi": "10.18653/v1/d19-1261"});
        assert!(!resolver_answer_agrees_with_ranking(
            &resolved,
            &ranked(&["10.1007/978-3-030-15712-8_23", "10.18653/v1/d19-1612"]),
        ));
    }

    #[test]
    fn an_empty_ranking_cannot_overrule_the_resolver() {
        let resolved = json!({"doi": "10.1145/2009916.2010048"});
        assert!(resolver_answer_agrees_with_ranking(&resolved, &[]));
    }

    #[test]
    fn an_answer_without_a_doi_is_left_alone() {
        assert!(resolver_answer_agrees_with_ranking(
            &json!({"title": "A paper with no DOI"}),
            &ranked(&["10.1145/2009916.2010048"]),
        ));
    }

    #[test]
    fn doi_comparison_ignores_case_and_the_doi_prefix() {
        let resolved = json!({"doi": "DOI:10.1145/2009916.2010048"});
        assert!(resolver_answer_agrees_with_ranking(
            &resolved,
            &ranked(&["10.1145/2009916.2010048"]),
        ));
        assert_eq!(
            metadata_doi(&json!({"doi": " doi:10.1/AB "})).as_deref(),
            Some("10.1/ab")
        );
    }
}
