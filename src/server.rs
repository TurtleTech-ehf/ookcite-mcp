//! MCP server: tool router, HTTP client, and handlers.

use crate::batch_limits::{
    batch_add_shortfall_line, collect_dois_from_collection_body, format_member_valid_line,
    format_member_valid_lines, format_usage_report, is_anonymous_answer, plan_metered_batch,
    read_only_concurrency, BatchLookupItem, DoiResponseCache, MeQuota,
};
use crate::bib_audit::{audit_quota_refusal, parse_bibtex, render_audit, AuditQuota, DoiOutcome};
use crate::bib_export::{self, BibOptions};
use crate::bibliographic::{
    format_validate_doi, format_verify_line, format_verify_line_with_authors,
};
use crate::collection_entries::{
    apply_entry_metadata_overrides, entry_doi, entry_metadata_by_id,
    entry_metadata_overrides_present, format_collection_entry_line, looks_like_doi_token,
    normalize_doi_token, resolve_entry_id_in_collection,
};
use crate::constants::{
    anonymous_signup_notice, api_base_url, build_api_client, rate_limit_hint, refused_key_notice,
    setup_help_block, verify_references_auth_required, ANON_BATCH_SOFT_CAP, ANON_DAILY_LOOKUPS,
    ANON_SIGNUP_REMINDER_INTERVAL, FREE_DAILY_LOOKUPS, MIN_CONFIDENT_REVERSE_LOOKUP_SCORE,
    MUTATE_BATCH_CONCURRENCY, SYNC_BATCH_RESOLVE_LIMIT,
};
use crate::entry_type::{wire_entries, wire_entry};
use crate::http_error::{
    classify_collection_create_failure, classify_lookup_doi_failure, error_detail, failure_text,
    is_promoted_status, prefixed_failure, severe_lookup_message, upstream_failure_report,
};
use crate::inbound_auth;
use crate::named_record::{self, TextMatch};
use crate::overrides;
use crate::plaintext::{
    attach_original_query, citation_units_from_parse_payload, collection_entry_metadata,
    detect_bibliography_kind, export_kind, optional_collection_name, render_bibtex_entries,
    split_plaintext_citations, BibliographyKind, ExportKind,
};
use crate::policy::{self, block_mutate};
use crate::resolve_helpers::{
    batch_resolve_request_body, classify_reverse_lookup_response,
    classify_reverse_lookup_response_with_status, excerpt, format_batch_resolve_results,
    format_resolve_candidates, lookup_doi_with_retry, payload_is_incomplete,
    resolve_payload_metadata, resolve_text_body, resolver_answer_agrees_with_ranking,
    reverse_lookup_resolve_body, send_reverse_with_one_retry, BatchItem, BatchOutcome,
    INCOMPLETE_RETRY_HINT,
};
use crate::tool_args::*;
use futures::{stream, FutureExt, StreamExt};
use ookcite_mcp::endpoints::{self, Endpoint};
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::service::RequestContext;
use rmcp::ServerHandler;
use rmcp::{
    handler::server::{tool::ToolRouter, wrapper::Parameters},
    model::*,
    tool, tool_router, RoleServer,
};
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

mod discovery;
mod probes;
mod providers_io;
mod resources;

use probes::{
    classify_write_probe, probe_collection_id, probe_entry_id, read_probe_body,
    redact_probe_summary,
};
use providers_io::{
    corpus_response_is_a_miss, handle_verdict, member_failure_is_degraded, provider_client,
    provider_failure, provider_read_error, provider_send_error, read_capped_body, AuditAccess,
    ProviderRead,
};
pub(crate) use providers_io::{read_capped_api_body, transport_cause, DoiLookup, DoiSource};

/// Process-wide identity-safe exact-DOI cache (shared across Server clones).
fn shared_doi_cache() -> &'static DoiResponseCache {
    static CACHE: OnceLock<DoiResponseCache> = OnceLock::new();
    CACHE.get_or_init(DoiResponseCache::with_default_ttl)
}

/// Largest 2xx OokCite API JSON response body read into memory (16 MiB).
const API_JSON_BODY_LIMIT: usize = 16 * 1024 * 1024;

/// How long a tool call waits for the API to say whose key it was sent.
const KEY_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// Read and deserialize a 2xx OokCite API JSON response up to `max_bytes`.
///
/// Rejects responses whose `Content-Length` exceeds `max_bytes` upfront and
/// aborts streaming as soon as cumulative bytes from `resp.chunk()` pass
/// `max_bytes`, mirroring [`read_capped_body`] so a runaway or hostile 2xx
/// response cannot exhaust memory.
async fn read_capped_api_json<T: DeserializeOwned>(
    mut resp: reqwest::Response,
    max_bytes: usize,
) -> Result<T, String> {
    let max_u64 = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    let declared_len = resp.content_length().or_else(|| {
        resp.headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
    });
    if declared_len.is_some_and(|len| len > max_u64) {
        return Err(format!("API response body exceeded {max_bytes} bytes"));
    }
    let mut buf = Vec::new();
    loop {
        let next = resp
            .chunk()
            .await
            .map_err(|error| policy::scrub_error(&error))?;
        let Some(chunk) = next else {
            break;
        };
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(format!("API response body exceeded {max_bytes} bytes"));
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf)
        .map_err(|error| format!("API response was not valid JSON: {error}"))
}

/// BibTeX for one DOI, rendered from the provider-merged metadata already
/// in hand. Uses the same `bib_export::render_pairs` path collection export
/// uses, so a single DOI and a collection export produce the same shape.
///
/// The record the merge returned may not carry `doi` (an OokCite record
/// that was built before the provider overlay, or a publisher record
/// where the registrar field was omitted). The caller asked for a
/// specific DOI, so that DOI is seeded onto the record before render so
/// the resulting entry always carries `doi = {…}`. Same treatment the
/// RIS path already gives it.
fn render_single_bibtex(doi: &str, meta: &serde_json::Value) -> String {
    let mut seeded = meta.clone();
    if let Some(object) = seeded.as_object_mut() {
        let already = object
            .get("doi")
            .and_then(|value| value.as_str())
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .is_some();
        if !already {
            object.insert(
                "doi".to_string(),
                serde_json::Value::String(doi.to_string()),
            );
        }
    }
    let pairs = vec![(seeded, None)];
    match bib_export::render_pairs(&pairs, &BibOptions::default()) {
        Ok(text) => {
            if text.trim().is_empty() {
                format!("BibTeX unavailable for doi:{doi}: the record is empty.")
            } else {
                text
            }
        }
        Err(error) => format!("BibTeX render failed for doi:{doi}: {error}"),
    }
}

/// True when `meta` has at least one author with a non-empty family name.
///
/// The authorless "(in your collection)" stub has no authors. A record the
/// publisher answered for has them, so this is how a member line decides
/// whether to use the full-record formatter.
///
/// Kept as a last-resort fallback. The member path now reads
/// [`Server::MEMBER_PROVIDER_FETCHED_KEY`] instead, so a corpus stub that
/// carries a family-name author because a .bib import wrote one is not
/// treated as a publisher read.
#[allow(dead_code)]
fn is_publisher_backed(meta: &serde_json::Value) -> bool {
    meta.get("authors")
        .and_then(|value| value.as_array())
        .is_some_and(|authors| {
            authors.iter().any(|author| {
                author
                    .get("family")
                    .and_then(|value| value.as_str())
                    .is_some_and(|family| !family.trim().is_empty())
            })
        })
}

/// Mark a ranked list as below the confidence threshold without erasing it.
///
/// The old code replaced a weak hit with "No confident matches found",
/// which left the agent with nothing to pick between. The near misses are
/// what the caller would disambiguate, so they are kept with a header that
/// names the threshold and the top rank-score.
fn low_confidence_header(ranked: &str) -> String {
    let top = ranked
        .lines()
        .find(|line| line.trim_start().starts_with("1. "))
        .and_then(|line| {
            let open = line.find("[confidence:")?;
            let rest = &line[open + "[confidence:".len()..];
            let close = rest.find(']')?;
            Some(rest[..close].to_string())
        })
        .unwrap_or_else(|| "0".into());
    format!(
        "LOW CONFIDENCE (top rank-score {top} below threshold {:.0}; disambiguate from the list, do not cite without verifying)\n{ranked}",
        MIN_CONFIDENT_REVERSE_LOOKUP_SCORE
    )
}

#[derive(Clone)]
pub struct Server {
    tool_router: ToolRouter<Self>,
    pub(crate) http: reqwest::Client,
    /// doi.org, Crossref, DataCite, and Zenodo. Redirects stay on their hosts.
    provider_http: reqwest::Client,
    /// Unpaywall and OpenAlex, for the discovery tools. Absent in unit
    /// tests until [`Server::with_discovery`] points them at a mock.
    discovery_http: reqwest::Client,
    discovery: Option<discovery::DiscoveryBases>,
    api_base: String,
    doi_cache: DoiResponseCache,
    /// Crossref, DataCite, Zenodo, and the DOI handle API.
    /// `None` when `OOKCITE_PROVIDERS=off`, so a lookup stays on `api_base`.
    /// Unit tests that build a server with `new_with_base` also leave this
    /// empty, so they stay on the mocked OokCite API.
    providers: Option<crate::providers::ProviderBases>,
    /// Local override store, decided once by the entry point. Off unless set.
    overrides: overrides::OverrideStore,
    /// Whether this process serves many accounts over HTTP, decided once by
    /// the entry point. Off unless set.
    shared_http: bool,
    /// Whether the API takes the key of this process for no key at all.
    /// Empty until an answer of the API has said so.
    process_key_refused: Arc<tokio::sync::OnceCell<bool>>,
    anon_nudge_calls: Arc<std::sync::atomic::AtomicU64>,
}

#[tool_router]
impl Server {
    pub fn try_new() -> Result<Self, reqwest::Error> {
        // The bearer is attached per request. A default header would leak a
        // process key onto HTTP calls that did not present one.
        let providers = crate::providers::ProviderBases::from_env();
        let discovery = discovery::DiscoveryBases::production();
        Ok(Self {
            tool_router: Self::tool_router()
                + Self::ridley_tool_router()
                + discovery::discovery_routers(),
            http: build_api_client(30, reqwest::header::HeaderMap::new())?,
            provider_http: provider_client(providers.as_ref(), 30)?,
            discovery_http: discovery::discovery_client(Some(&discovery), 30)?,
            discovery: Some(discovery),
            api_base: api_base_url(),
            doi_cache: shared_doi_cache().clone(),
            providers,
            overrides: overrides::OverrideStore::Disabled,
            shared_http: false,
            process_key_refused: Arc::default(),
            anon_nudge_calls: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        })
    }

    /// Use the override store the entry point chose with
    /// [`overrides::OverrideStore::for_transport`].
    pub fn with_overrides(mut self, store: overrides::OverrideStore) -> Self {
        self.overrides = store;
        self
    }

    /// Declare that this process serves many accounts over HTTP.
    pub fn with_shared_http(mut self, shared: bool) -> Self {
        self.shared_http = shared;
        self
    }

    pub(crate) fn is_shared_http(&self) -> bool {
        self.shared_http
    }

    /// Run one tool call under the credential its request carried.
    ///
    /// `inbound` is `Some` when the request arrived over HTTP with its
    /// headers attached, and holds whatever bearer those headers carried,
    /// which may be absent. A shared HTTP server has no process credential
    /// to lend a request that arrives without them: falling through to
    /// `OOKCITE_API_KEY` would spend and read the operator's own account on
    /// behalf of whoever sent the request. Only a single-user process, which
    /// is the person that key belongs to, falls through to it.
    async fn in_credential_scope<T>(
        &self,
        inbound: Option<Option<String>>,
        call: impl std::future::Future<Output = T>,
    ) -> T {
        match inbound {
            Some(key) => inbound_auth::with_http_bearer(key, call).await,
            None if self.shared_http => inbound_auth::with_http_bearer(None, call).await,
            None => call.await,
        }
    }

    /// Whether the API takes the key of this process for no key at all.
    ///
    /// Its answers to an unknown key are those to an anonymous caller, so a
    /// lookup alone does not show it. One answer decides for the life of the
    /// process. Without an answer the next call asks again.
    async fn process_key_is_refused(&self) -> bool {
        if inbound_auth::process_api_key().is_none() {
            return false;
        }
        let answer = self.process_key_refused.get_or_try_init(|| async {
            match tokio::time::timeout(KEY_CHECK_TIMEOUT, self.fetch_me_quota()).await {
                Ok(Some(quota)) => Ok(quota.anonymous),
                Ok(None) | Err(_) => Err(()),
            }
        });
        answer.await.copied().unwrap_or(false)
    }

    async fn fetch_me_quota(&self) -> Option<MeQuota> {
        if !inbound_auth::has_api_key() {
            return None;
        }
        let resp = self
            .send_read(|| self.request(endpoints::ME, &[]))
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let v: serde_json::Value = read_capped_api_json(resp, API_JSON_BODY_LIMIT).await.ok()?;
        Some(MeQuota::from_json(&v))
    }

    /// Load DOIs from all collections (bounded: first page of list + each GET).
    /// Used for upfront membership so collection-local DOIs skip metered fan-out.
    async fn load_collection_doi_membership(&self) -> (HashSet<String>, HashMap<String, String>) {
        let mut dois = HashSet::new();
        let mut titles = HashMap::new();
        if !inbound_auth::has_api_key() {
            return (dois, titles);
        }
        let Ok(resp) = crate::resolve_helpers::send_idempotent_with_retry(|| {
            self.request(endpoints::COLLECTIONS_LIST, &[])
        })
        .await
        else {
            return (dois, titles);
        };
        if !resp.status().is_success() {
            return (dois, titles);
        }
        let Ok(list) = read_capped_api_json::<serde_json::Value>(resp, API_JSON_BODY_LIMIT).await
        else {
            return (dois, titles);
        };
        let cols = list
            .as_array()
            .cloned()
            .or_else(|| list["collections"].as_array().cloned())
            .unwrap_or_default();
        // Cap collections scanned so preflight stays cheaper than the batch.
        for col in cols.into_iter().take(32) {
            let id = col["id"].as_str().unwrap_or("");
            if id.is_empty() {
                continue;
            }
            let Ok(cr) = self
                .send_read(|| self.request(endpoints::COLLECTION_GET, &[("id", id)]))
                .await
            else {
                continue;
            };
            if !cr.status().is_success() {
                continue;
            }
            let Ok(body) = read_capped_api_json::<serde_json::Value>(cr, API_JSON_BODY_LIMIT).await
            else {
                continue;
            };
            collect_dois_from_collection_body(&body, &mut dois, &mut titles);
        }
        (dois, titles)
    }

    async fn lookup_doi_with_freshness(&self, doi: &str) -> Result<DoiLookup, String> {
        // Scope the process-local DOI cache per caller credential:
        // - stdio: single process scope ("stdio")
        // - authenticated HTTP: hashed bearer/API-key scope (bounded LRU)
        // - anonymous HTTP: None (uncached so callers cannot share slots)
        let cache_scope = inbound_auth::cache_scope_key();
        if let Some(scope) = cache_scope.as_deref() {
            if let Some(cached) = self.doi_cache.get_valid_with_timing_for_scope(scope, doi) {
                return Ok(DoiLookup {
                    metadata: cached.metadata,
                    retrieved_at: cached.retrieved_at,
                    from_cache: true,
                    source: DoiSource::Corpus,
                    // The pre-merge stored row and the raw provider
                    // record cached on the first fetch are returned on
                    // the hit, so the structured record built here has
                    // the same per-field provenance, confidence, and
                    // consistency warnings a fresh lookup would have
                    // produced. The first version of this cache dropped
                    // both, which left a cache hit without ORCID,
                    // abstract, license, retraction, or the "live
                    // provider agrees with OokCite" provenance tag.
                    stored_before_merge: cached.stored_before_merge,
                    provider_record: cached.provider_record,
                });
            }
        }
        self.require_registered(doi).await?;
        let r = lookup_doi_with_retry(&self.http, &self.api_base, doi).await;
        match r {
            Ok(resp) if resp.status().is_success() => {
                let raw: serde_json::Value = read_capped_api_json(resp, API_JSON_BODY_LIMIT)
                    .await
                    .map_err(|error| format!("ERROR {doi} : {error}"))?;
                let mut meta = raw.clone();
                let mut provider_record = None;
                if self.providers.is_some() {
                    match self.provider_record(doi).await {
                        Ok(Some(record)) => {
                            meta = bib_export::merge_corpus_first(&meta, &record);
                            provider_record = Some(record);
                        }
                        Ok(None) => {}
                        // The registration check already failed closed. A provider
                        // miss still leaves the OokCite record usable for verify.
                        Err(_) => {}
                    }
                }
                let retrieved_at = if let Some(scope) = cache_scope.as_deref() {
                    self.doi_cache
                        .put_full_if_identity_ok_for_scope(
                            scope,
                            doi,
                            meta.clone(),
                            Some(raw.clone()),
                            provider_record.clone(),
                        )
                        .unwrap_or_else(Instant::now)
                } else {
                    Instant::now()
                };
                Ok(DoiLookup {
                    metadata: meta,
                    retrieved_at,
                    from_cache: false,
                    source: DoiSource::Corpus,
                    stored_before_merge: Some(raw),
                    provider_record,
                })
            }
            Ok(resp) if corpus_response_is_a_miss(resp.status()) => {
                // Registered DOI (require_registered passed) but the OokCite
                // corpus has no entry. The old path reported INVALID and
                // stopped, which is where agents learned to bypass this
                // server for the registrar record they already have. Try the
                // publisher directly and return a NotInCorpus lookup when
                // Crossref or DataCite has it; otherwise classify as before.
                if self.providers.is_none() {
                    return Err(classify_lookup_doi_failure(resp, doi).await);
                }
                match self.provider_record(doi).await {
                    Ok(Some(record)) => {
                        let meta = bib_export::merge_provider_metadata(
                            &serde_json::json!({ "doi": doi }),
                            &record,
                        );
                        Ok(DoiLookup {
                            metadata: meta,
                            retrieved_at: Instant::now(),
                            from_cache: false,
                            source: DoiSource::NotInCorpus,
                            stored_before_merge: None,
                            provider_record: Some(record),
                        })
                    }
                    Ok(None) => Err(classify_lookup_doi_failure(resp, doi).await),
                    // A provider throttle, timeout, or payment wall must
                    // reach the caller: it is not a miss and it is not an
                    // invalid DOI.
                    Err(error) => Err(error),
                }
            }
            Ok(resp) => Err(classify_lookup_doi_failure(resp, doi).await),
            Err(e) => Err(format!("ERROR {doi} : {}", policy::scrub_error(&e))),
        }
    }

    async fn lookup_doi_json_cached(&self, doi: &str) -> Result<serde_json::Value, String> {
        self.lookup_doi_with_freshness(doi)
            .await
            .map(|lookup| lookup.metadata)
    }

    /// Maximum identifiers per `GET /api/v1/library/flags` batch.
    const LIBRARY_FLAGS_BATCH_CAP: usize = 32;

    /// Check retraction, withdrawal, correction, and expression-of-concern
    /// flags against OokCite's local canonical corpus in chunks of 32 DOIs.
    ///
    /// Returns only DOIs that the local corpus actively checked (`items` or
    /// `clean`). Unchecked DOIs, non-2xx responses, and transport errors are
    /// omitted so the caller falls back to `doi.org`, Crossref, and DataCite
    /// without ever marking an unverified entry clean.
    async fn fetch_local_corpus_flags(
        &self,
        dois: &[String],
    ) -> HashMap<String, Vec<crate::bib_audit::PublisherNotice>> {
        let mut checked = HashMap::new();
        for chunk in dois.chunks(Self::LIBRARY_FLAGS_BATCH_CAP) {
            let query: Vec<(&str, String)> = chunk
                .iter()
                .filter_map(|doi| crate::bib_audit::clean_doi(doi))
                .map(|doi| ("id", format!("doi:{doi}")))
                .collect();
            if query.is_empty() {
                continue;
            }
            let resp = match self
                .request(endpoints::LIBRARY_FLAGS, &[])
                .query(&query)
                .send()
                .await
            {
                Ok(resp) if resp.status().is_success() => resp,
                _ => continue,
            };
            let Ok(body) =
                read_capped_api_json::<serde_json::Value>(resp, API_JSON_BODY_LIMIT).await
            else {
                continue;
            };
            checked.extend(crate::bib_audit::parse_library_flags(&body));
        }
        checked
    }

    /// Inspect one DOI using OokCite's local canonical corpus first when an
    /// API key is configured, falling back to `doi.org` + Crossref/DataCite
    /// only on local misses or unauthenticated calls.
    ///
    /// A 404 from OokCite is not by itself a broken DOI: the publisher record
    /// can still name the work and its retraction. A rate limit or a restart
    /// stops the entry. The process cache is not used, so a retraction read
    /// for this audit is not a metadata copy from an earlier tool call.
    #[cfg(test)]
    async fn inspect_doi(&self, doi: &str) -> DoiOutcome {
        let key = crate::bib_audit::clean_doi(doi).unwrap_or_else(|| doi.to_ascii_lowercase());
        let local_notices = if inbound_auth::has_api_key() {
            self.fetch_local_corpus_flags(std::slice::from_ref(&key))
                .await
                .remove(&key)
        } else {
            None
        };
        self.inspect_doi_with_local_flags(&key, local_notices).await
    }

    /// Inspect a DOI using OokCite's local canonical corpus first when
    /// `local_notices` was already confirmed by `GET /api/v1/library/flags`.
    ///
    /// When the local corpus confirms both notice status and canonical
    /// metadata via `/api/v1/lookup/doi`, external calls to `doi.org`,
    /// Crossref, and DataCite are skipped entirely. Any corpus miss falls
    /// back to the external registration + publisher path without repeating
    /// `/api/v1/lookup/doi` or discarding already-confirmed local notices.
    async fn inspect_doi_with_local_flags(
        &self,
        doi: &str,
        local_notices: Option<Vec<crate::bib_audit::PublisherNotice>>,
    ) -> DoiOutcome {
        let mut pre_lookup_miss = false;
        if let Some(notices) = local_notices.as_ref() {
            let lookup = lookup_doi_with_retry(&self.http, &self.api_base, doi).await;
            match lookup {
                Ok(resp) if resp.status().is_success() => {
                    if let Ok(metadata) =
                        read_capped_api_json::<serde_json::Value>(resp, API_JSON_BODY_LIMIT).await
                    {
                        if metadata.as_object().is_some_and(|obj| !obj.is_empty()) {
                            return DoiOutcome::Resolved {
                                metadata,
                                provider: None,
                                provider_error: None,
                                corpus_notices: Some(notices.clone()),
                            };
                        }
                    }
                    pre_lookup_miss = true;
                }
                Ok(resp) => {
                    let failure = classify_lookup_doi_failure(resp, doi).await;
                    if upstream_failure_report(&failure).is_some() {
                        return DoiOutcome::Upstream(failure);
                    }
                    pre_lookup_miss = true;
                }
                Err(error) => {
                    return DoiOutcome::Upstream(format!(
                        "ERROR {doi} : {}",
                        policy::scrub_error(&error)
                    ));
                }
            }
        }

        if self.providers.is_some() {
            match self.registration_status(doi).await {
                Ok(false) => {
                    return DoiOutcome::Broken(crate::bib_audit::BROKEN_NOT_REGISTERED.into());
                }
                // doi.org gave no answer about this DOI: a throttle, a refusal
                // (400, 401, 403, 409, 422), a body past the cap, a refused
                // redirect, or a body that is not a handle answer. The entry
                // was not checked, and the caller must see a failed check
                // with the status, not a clean-looking row.
                Err(error) => return DoiOutcome::Upstream(error),
                Ok(true) => {}
            }
        }
        let metadata = if pre_lookup_miss {
            serde_json::Value::Null
        } else {
            let lookup = lookup_doi_with_retry(&self.http, &self.api_base, doi).await;
            match lookup {
                Ok(resp) if resp.status().is_success() => {
                    match read_capped_api_json::<serde_json::Value>(resp, API_JSON_BODY_LIMIT).await
                    {
                        Ok(metadata) => metadata,
                        Err(error) => {
                            return DoiOutcome::Upstream(format!("ERROR {doi} : {error}"));
                        }
                    }
                }
                Ok(resp) => {
                    let failure = classify_lookup_doi_failure(resp, doi).await;
                    if upstream_failure_report(&failure).is_some() {
                        return DoiOutcome::Upstream(failure);
                    }
                    serde_json::Value::Null
                }
                Err(error) => {
                    return DoiOutcome::Upstream(format!(
                        "ERROR {doi} : {}",
                        policy::scrub_error(&error)
                    ))
                }
            }
        };
        let (provider, provider_error) = match self.provider_record(doi).await {
            Ok(record) => (record, None),
            Err(error) => (None, Some(error)),
        };
        if !metadata.is_object() && provider.is_none() {
            if let Some(error) = provider_error {
                return DoiOutcome::Upstream(error);
            }
            return DoiOutcome::Broken(crate::bib_audit::BROKEN_NO_RECORD.into());
        }
        let metadata = match &provider {
            Some(record) if metadata.is_object() => {
                bib_export::merge_corpus_first(&metadata, record)
            }
            Some(record) => bib_export::merge_provider_metadata(&serde_json::json!({}), record),
            None => metadata,
        };
        DoiOutcome::Resolved {
            metadata,
            provider,
            provider_error,
            corpus_notices: local_notices,
        }
    }

    /// Ok when doi.org's handle answer says the DOI is registered
    /// (`responseCode` 1). `UNREGISTERED` only for `responseCode` 100. Any
    /// other answer, such as a refusal, a throttle, or a body that is not a
    /// handle verdict, is the error `registration_status` built for it.
    async fn require_registered(&self, doi: &str) -> Result<(), String> {
        if self.providers.is_none() {
            return Ok(());
        }
        match self.registration_status(doi).await {
            Ok(true) => Ok(()),
            Ok(false) => Err(format!(
                "UNREGISTERED {doi}: the DOI is not registered at doi.org"
            )),
            Err(error) => Err(error),
        }
    }

    async fn registration_status(&self, doi: &str) -> Result<bool, String> {
        let Some(bases) = &self.providers else {
            return Ok(true);
        };
        let url = format!(
            "{}/handles/{}",
            bases.handles.trim_end_matches('/'),
            encode_path_segment(doi)
        );
        let response = self
            .provider_request(&url)
            .send()
            .await
            .map_err(|error| provider_send_error(doi, &error))?;
        let status = response.status();
        if !status.is_success() && status.as_u16() != 404 {
            // Only a 404 is doi.org saying the handle does not exist. A
            // throttle, a restart, or a refusal (400, 401, 403, 409, 422) says
            // nothing about the DOI, and reading its body for a responseCode
            // called every such DOI unregistered.
            return Err(provider_failure(
                doi,
                ProviderRead::Status(discovery::read_provider_status(response).await),
            ));
        }
        let host = response.url().host_str().unwrap_or("doi.org").to_string();
        let bytes = read_capped_body(response)
            .await
            .map_err(|error| provider_failure(doi, error))?;
        handle_verdict(&bytes).map_err(|why| {
            format!(
                "ERROR {host} for doi:{doi} : the handle answer ({status}) is not a registration verdict: {why}"
            )
        })
    }

    /// True when the server has a provider base (Crossref/DataCite/handles)
    /// configured. The open-access fallback uses this before reading a
    /// publisher record so a test server without providers does not try.
    pub(crate) fn providers_available(&self) -> bool {
        self.providers.is_some()
    }

    /// Fetch a publisher record for `doi` without the registration check.
    ///
    /// Used by the open-access fallback: a session without a contact email
    /// cannot call Unpaywall, but it can still read Crossref's `license[]`
    /// and the landing URL (or the DataCite rights list) and tell the
    /// caller what the publisher recorded. A doi.org throttle or restart
    /// must not keep the record from reaching the caller, so this takes
    /// the direct provider_record path instead of require_registered.
    pub(crate) async fn license_record_for_doi(
        &self,
        doi: &str,
    ) -> Result<Option<serde_json::Value>, String> {
        self.provider_record(doi).await
    }

    async fn provider_record(&self, doi: &str) -> Result<Option<serde_json::Value>, String> {
        let Some(bases) = &self.providers else {
            return Ok(None);
        };
        let enc = encode_path_segment(doi);
        let crossref_url = format!("{}/works/{enc}", bases.crossref.trim_end_matches('/'));
        let datacite_url = format!("{}/dois/{enc}", bases.datacite.trim_end_matches('/'));
        let mut record = match self.provider_json(&crossref_url).await {
            Ok(Some(body)) => {
                let message = body
                    .get("message")
                    .cloned()
                    .filter(|value| value.is_object())
                    .unwrap_or(body);
                Some(serde_json::json!({ "crossref": message }))
            }
            Ok(None) => match self.provider_json(&datacite_url).await {
                Ok(Some(body)) => {
                    let attrs = body
                        .pointer("/data/attributes")
                        .cloned()
                        .filter(|value| value.is_object())
                        .unwrap_or(body);
                    Some(serde_json::json!({ "datacite": attrs }))
                }
                Ok(None) => None,
                Err(error) => return Err(provider_failure(doi, error)),
            },
            Err(error) => return Err(provider_failure(doi, error)),
        };
        if let Some(record) = record.as_mut() {
            if doi.to_ascii_lowercase().starts_with("10.5281/zenodo.") {
                match self.zenodo_record(doi).await {
                    Ok(Some(zenodo)) => {
                        if let Some(map) = record.as_object_mut() {
                            map.insert("zenodo".into(), zenodo);
                        }
                    }
                    Ok(None) => {}
                    Err(error) => return Err(provider_failure(doi, error)),
                }
            }
        }
        Ok(record)
    }

    async fn zenodo_record(&self, doi: &str) -> Result<Option<serde_json::Value>, ProviderRead> {
        let lower = doi.to_ascii_lowercase();
        let Some(rest) = lower.strip_prefix("10.5281/zenodo.") else {
            return Ok(None);
        };
        let id = rest
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .collect::<String>();
        if id.is_empty() {
            return Ok(None);
        }
        let Some(bases) = self.providers.as_ref() else {
            return Ok(None);
        };
        let url = format!("{}/records/{id}", bases.zenodo.trim_end_matches('/'));
        let Some(body) = self.provider_json(&url).await? else {
            return Ok(None);
        };
        let version = body
            .pointer("/metadata/version")
            .cloned()
            .or_else(|| body.get("version").cloned());
        Ok(Some(serde_json::json!({
            "doi": body.get("doi").cloned().unwrap_or(serde_json::Value::Null),
            "conceptdoi": body.get("conceptdoi").cloned().unwrap_or(serde_json::Value::Null),
            "version": version.unwrap_or(serde_json::Value::Null),
        })))
    }

    fn provider_request(&self, url: &str) -> reqwest::RequestBuilder {
        self.provider_http
            .get(url)
            .header(
                reqwest::header::USER_AGENT,
                discovery::provider_user_agent(),
            )
            .header(reqwest::header::ACCEPT, "application/json")
    }

    async fn provider_json(&self, url: &str) -> Result<Option<serde_json::Value>, ProviderRead> {
        let response = self
            .provider_request(url)
            .send()
            .await
            .map_err(|error| provider_read_error(&error))?;
        if response.status().as_u16() == 404 {
            return Ok(None);
        }
        if !response.status().is_success() {
            // A throttle or a payment wall names itself and keeps its
            // Retry-After. Folding it into a transport failure told the
            // caller nothing about when to try again.
            return Err(ProviderRead::Status(
                discovery::read_provider_status(response).await,
            ));
        }
        let bytes = read_capped_body(response).await?;
        match serde_json::from_slice::<serde_json::Value>(&bytes) {
            Ok(body) if !body.is_null() => Ok(Some(body)),
            _ => Ok(None),
        }
    }

    async fn finish_reverse_hit(
        &self,
        hit: crate::resolve_helpers::ReverseLookupMatch,
    ) -> Result<String, String> {
        if let Some(doi) = hit
            .top_doi
            .as_deref()
            .filter(|doi| looks_like_doi_token(doi))
        {
            self.require_registered(doi).await?;
        }
        Ok(hit.output)
    }

    async fn render_collection_bib(
        &self,
        entries: &[serde_json::Value],
        options: BibOptions,
    ) -> String {
        let conc = read_only_concurrency();
        let enrich = options.enrich;
        // `buffered` preserves input order so exported BibTeX stays in the
        // collection's entry order while provider lookups run concurrently.
        // Build owned `'static` futures up front so no `&self` or `&entry`
        // borrow lives inside the stream combinator across `.await`.
        let futs: Vec<_> = entries
            .iter()
            .map(|entry| {
                let server = self.clone();
                let stored = collection_entry_metadata(entry);
                async move {
                    let doi = stored
                        .get("doi")
                        .and_then(|value| value.as_str())
                        .map(bib_export::bare_doi)
                        .filter(|doi| !doi.is_empty());
                    let has_source = crate::bib_source::source_from_meta(&stored).is_some();
                    if server.providers.is_none() || (has_source && !enrich) {
                        return Ok((stored, None));
                    }
                    let Some(doi) = doi else {
                        return Ok((stored, None));
                    };
                    server.require_registered(&doi).await?;
                    let record = server.provider_record(&doi).await?;
                    Ok((stored, record))
                }
            })
            .collect();
        let resolved: Vec<Result<(serde_json::Value, Option<serde_json::Value>), String>> =
            stream::iter(futs).buffered(conc).collect().await;
        let mut pairs = Vec::with_capacity(entries.len());
        let mut errors = Vec::new();
        for outcome in resolved {
            match outcome {
                Ok(pair) => pairs.push(pair),
                Err(error) => errors.push(error),
            }
        }
        if !errors.is_empty() {
            return errors.join("\n");
        }
        match bib_export::render_pairs(&pairs, &options) {
            Ok(bib) => bib,
            Err(error) => error.to_string(),
        }
    }

    /// Collection-local fallback when OokCite and the publisher could not
    /// be read. `member_metadata` asks OokCite first. The stub is what is
    /// left when that lookup is a miss and no publisher record fills it.
    fn synthetic_member_metadata(doi: &str, title: Option<&str>) -> serde_json::Value {
        serde_json::json!({
            "doi": doi,
            "title": title.unwrap_or("(in your collection)"),
            "entry_type": "article",
            "authors": [],
        })
    }

    /// Sentinel key attached to a member stub when the publisher read
    /// failed (429, 5xx, timeout, transport). `verify_references` sees
    /// it and prints DEGRADED on the member line so the caller does not
    /// mistake an authorless stub for a verified publisher record.
    pub(crate) const MEMBER_DEGRADED_KEY: &str = "_ookcite_member_degraded";
    /// Marker attached to a collection member record when the
    /// publisher answered with a real payload. The verify path reads
    /// it instead of inspecting the authors array: a corpus-only stub
    /// may still list an author family (a bibliography import wrote
    /// one), and the old `is_publisher_backed` heuristic would then
    /// treat the stub as a publisher read and print VALID without
    /// ever having asked the publisher.
    pub(crate) const MEMBER_PROVIDER_FETCHED_KEY: &str = "_ookcite_member_provider_fetched";

    /// Build the member→metadata map used by batch tools, in input order.
    ///
    /// Runs the per-member provider reads with the shared read concurrency,
    /// so a large collection batch does not fan out one request at a time.
    async fn member_entries_for(
        &self,
        members: &[(String, Option<String>)],
    ) -> HashMap<String, serde_json::Value> {
        if members.is_empty() {
            return HashMap::new();
        }
        let conc = read_only_concurrency();
        let futs = members.iter().cloned().map(|(doi, title)| {
            let server = self.clone();
            async move {
                let meta = server.member_metadata(&doi, title.as_deref()).await;
                (doi, meta)
            }
        });
        stream::iter(futs)
            .buffered(conc)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect()
    }

    /// Metadata for a DOI the caller already keeps in a collection.
    ///
    /// Membership is not a substitute for the corpus. The lookup is the
    /// same one `validate_doi` uses: OokCite first, and the publisher only
    /// when the corpus returns 404. A 429, 401, or 5xx from OokCite does
    /// not continue to Crossref. A corpus hit keeps the corpus title and
    /// authors. A failure that is not a miss is marked degraded so
    /// `verify_references` does not print VALID for an unread row.
    async fn member_metadata(&self, doi: &str, title: Option<&str>) -> serde_json::Value {
        match self.lookup_doi_with_freshness(doi).await {
            Ok(lookup) => {
                let mut meta = lookup.metadata;
                if let Some(object) = meta.as_object_mut() {
                    object.insert(
                        Self::MEMBER_PROVIDER_FETCHED_KEY.to_string(),
                        serde_json::Value::Bool(true),
                    );
                }
                meta
            }
            Err(reason) if member_failure_is_degraded(&reason) => {
                let mut stub = Self::synthetic_member_metadata(doi, title);
                if let Some(object) = stub.as_object_mut() {
                    object.insert(
                        Self::MEMBER_DEGRADED_KEY.to_string(),
                        serde_json::Value::String(reason),
                    );
                }
                stub
            }
            Err(_) => Self::synthetic_member_metadata(doi, title),
        }
    }

    /// Preflight + membership for multi-DOI tools; metered DOIs use cache then API.
    async fn resolve_dois_with_preflight(
        &self,
        dois: &[String],
    ) -> Result<Vec<serde_json::Value>, String> {
        let normalized = crate::collection_entries::accepted_dois(dois)?;
        let dois = normalized.as_slice();
        let has_key = inbound_auth::has_api_key();
        let quota = self.fetch_me_quota().await;
        let (member_dois, member_titles) = if has_key {
            self.load_collection_doi_membership().await
        } else {
            (HashSet::new(), HashMap::new())
        };
        let pf = plan_metered_batch(dois, &member_dois, &member_titles, quota.as_ref(), has_key);
        if let Some(msg) = pf.refuse_message {
            return Err(msg);
        }
        let member_entries = self.member_entries_for(&pf.members).await;
        let conc = read_only_concurrency();
        let futs: Vec<_> = pf
            .need_lookup
            .iter()
            .map(|item| {
                let server = self.clone();
                let doi = item.text.clone();
                async move { server.lookup_doi_json_cached(&doi).await }
            })
            .collect();
        // `buffered`, not `buffer_unordered`: `group_cite` numbers these
        // entries by position and `generate_citation_keys` returns one key
        // per position, so completion order is the user's numbering.
        let looked: Vec<_> = stream::iter(futs).buffered(conc).collect::<Vec<_>>().await;
        let mut looked_by_position: HashMap<usize, Result<serde_json::Value, String>> = pf
            .need_lookup
            .iter()
            .map(|item| item.index)
            .zip(looked)
            .collect();
        let mut entries = Vec::new();
        let mut failures = Vec::new();
        for (index, doi) in dois.iter().enumerate() {
            let normalized = normalize_doi_token(doi);
            if let Some(member) = member_entries.get(&normalized) {
                entries.push(member.clone());
                continue;
            }
            match looked_by_position.remove(&index) {
                Some(Ok(meta)) => entries.push(meta),
                Some(Err(error)) => failures.push(error),
                None => {}
            }
        }
        // A throttle or a restart has to stay visible. Dropping it here
        // made group_cite and key generation report a miss, or a grouped
        // marker, for a call the server refused.
        if let Some(message) = severe_lookup_message(&failures) {
            return Err(message);
        }
        Ok(entries)
    }

    /// Sync lines for `ookcite-mcp doctor` before async probes.
    pub fn doctor_report_sync_prelude() -> String {
        policy::policy_summary_lines().join("\n")
    }

    /// CLI-accessible wrapper around `audit_bibliography` for `ookcite-mcp audit <file.bib>`.
    pub async fn audit_bibliography_text(&self, content: &str) -> String {
        self.audit_bibliography(Parameters(AuditBibliographyArgs {
            content: content.to_string(),
        }))
        .await
    }

    /// Full readiness report (API health + optional /me; never prints full API key).
    pub async fn doctor_report(&self) -> String {
        let mut out = policy::policy_summary_lines();
        out.push(format!("API base: {}", policy::redact_url(&self.api_base)));

        let health = self
            .send_read(|| self.request(endpoints::HEALTH, &[]))
            .await;
        match health {
            Ok(resp) if resp.status().is_success() => {
                match read_capped_api_json::<serde_json::Value>(resp, API_JSON_BODY_LIMIT).await {
                    Ok(data) => {
                        let status = data["status"].as_str().unwrap_or("unknown");
                        let version = data["version"].as_str().unwrap_or("unknown");
                        out.push(format!("API health: {status} (server version {version})"));
                    }
                    Err(error) => {
                        out.push(format!("API health: invalid response ({error})"));
                        out.push(setup_help_block());
                    }
                }
            }
            Ok(resp) => {
                out.push(format!("API health: HTTP {} (unhealthy)", resp.status()));
                out.push(setup_help_block());
            }
            Err(e) => {
                out.push(format!(
                    "API health: unreachable ({})",
                    policy::scrub_error(&e)
                ));
                out.push(setup_help_block());
            }
        }

        let mut key_refused = false;
        if inbound_auth::has_api_key() {
            match self.send_read(|| self.request(endpoints::ME, &[])).await {
                Ok(resp) if resp.status().is_success() => {
                    match read_capped_api_json::<serde_json::Value>(resp, API_JSON_BODY_LIMIT).await
                    {
                        Ok(data) if is_anonymous_answer(&data) => {
                            key_refused = true;
                            out.push(format!("Auth /me: key refused. {}", refused_key_notice()));
                            out.push(setup_help_block());
                        }
                        Ok(data) => {
                            let plan = data["plan"].as_str().unwrap_or("?");
                            let user = data["username"].as_str().unwrap_or("?");
                            let rem = data["lookups_remaining"].as_u64();
                            let lim = data["lookups_limit"].as_u64();
                            let quota = crate::constants::lookups_phrase(rem, lim);
                            // Never include token material from the response body.
                            out.push(format!("Auth /me: ok user={user} plan={plan} ({quota})"));
                        }
                        Err(error) => out.push(format!("Auth /me: invalid response ({error})")),
                    }
                }
                Ok(resp) => {
                    out.push(format!(
                        "Auth /me: HTTP {} (key rejected or expired?)",
                        resp.status()
                    ));
                    out.push(setup_help_block());
                }
                Err(e) => out.push(format!(
                    "Auth /me: request failed ({})",
                    policy::scrub_error(&e)
                )),
            }
        } else {
            out.push("Auth /me: skipped (no OOKCITE_API_KEY; anonymous IP limits apply)".into());
        }

        if inbound_auth::has_api_key() && policy::mutate_allowed() {
            let probe = if key_refused {
                "collection writes: refused (the API does not accept the key)".to_string()
            } else {
                self.probe_collection_writes().await
            };
            if probe.starts_with("collection writes: refused") {
                if let Some(line) = out
                    .iter_mut()
                    .find(|line| line.starts_with("mutate tools: "))
                {
                    *line = "mutate tools: refused (server refused collection writes)".into();
                }
            }
            out.push(probe);
        }

        out.push(String::new());
        out.push("Next: health_check for a short probe; doctor after env changes.".into());
        out.push("Never paste full API keys into chat; use redact-friendly doctor output.".into());
        out.join("\n")
    }

    /// Ask the API to remove an entry from a collection, both under fresh
    /// ids. The server asks its write lock first and then finds no such
    /// collection, so the answer tells whether writes pass, and nothing is
    /// stored or changed. An import into a missing id cannot tell: the server
    /// reports the collection absent before it asks the lock. The ids are not
    /// fixed: a fixed id is a real collection once someone creates it, and
    /// the doctor would then remove an entry of it.
    async fn probe_collection_writes(&self) -> String {
        let collection = probe_collection_id();
        let entry = probe_entry_id();
        let response = self
            .request(
                endpoints::COLLECTION_ENTRY_REMOVE,
                &[("id", &collection), ("eid", &entry)],
            )
            .send()
            .await;
        match response {
            Err(error) => format!(
                "collection writes: unchecked ({})",
                redact_probe_summary(&policy::scrub_error(&error))
            ),
            Ok(response) => {
                let status = response.status();
                match read_probe_body(response).await {
                    Ok(body) => classify_write_probe(status, &body),
                    Err(()) => format!(
                        "collection writes: unchecked ({status} response body was not utf-8)"
                    ),
                }
            }
        }
    }

    /// Build a request to a registered endpoint, substituting any path
    /// placeholders. Method is taken from the registry, ensuring the call
    /// site cannot drift from the contract.
    pub(crate) fn request(&self, ep: Endpoint, params: &[(&str, &str)]) -> reqwest::RequestBuilder {
        let url = format!("{}{}", self.api_base, ep.render(params));
        let builder = match ep.method {
            "GET" => self.http.get(url),
            "POST" => self.http.post(url),
            "PUT" => self.http.put(url),
            "PATCH" => self.http.patch(url),
            "DELETE" => self.http.delete(url),
            other => panic!(
                "ookcite-mcp: unsupported HTTP method `{other}` in registry for {}",
                ep.path
            ),
        };
        inbound_auth::apply_api_bearer(builder, &self.api_base, ep)
    }

    /// A read, or a write the collection store treats as a duplicate.
    /// Three attempts, `Retry-After` capped at 5s. One 503 during a
    /// restart is not an answer.
    async fn send_read<F>(&self, make: F) -> Result<reqwest::Response, reqwest::Error>
    where
        F: Fn() -> reqwest::RequestBuilder,
    {
        crate::resolve_helpers::send_idempotent_with_retry(make).await
    }

    #[tool(
        name = "search_styles",
        description = "Search for available CSL citation styles by name. Returns a list of matching style IDs to use in formatting tools. Call this when the user names a style (\"IEEE\", \"Chicago\", a journal's house style) and you need its exact ID before calling format_citation or batch_format.",
        annotations(
            title = "Search CSL styles",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn search_styles(&self, Parameters(args): Parameters<StyleSearchArgs>) -> String {
        let r = self
            .send_read(|| {
                self.request(endpoints::STYLES_SEARCH, &[])
                    .query(&[("q", args.query.as_str())])
            })
            .await;
        match r {
            Ok(resp) if resp.status().is_success() => {
                let styles: Vec<serde_json::Value> =
                    match read_capped_api_json(resp, API_JSON_BODY_LIMIT).await {
                        Ok(styles) => styles,
                        Err(error) => return format!("Style search failed: {error}"),
                    };
                let mut out = Vec::new();
                for s in styles.iter().take(15) {
                    let id = s["id"].as_str().unwrap_or("?");
                    let title = s["title"].as_str().unwrap_or("?");
                    out.push(format!("ID: {id} | Title: {title}"));
                }
                if out.is_empty() {
                    "No styles found".into()
                } else {
                    out.join("\n")
                }
            }
            Ok(resp) => failure_text(resp, "Style search failed").await,
            Err(error) => format!("Style search failed: {}", policy::scrub_error(&error)),
        }
    }

    #[tool(
        name = "validate_doi",
        description = "First call for any DOI. Checks the DOI is registered at doi.org, reads the full record (title, authors with ORCID when the provider carries it, year, container/journal, volume, issue, pages, publisher, URL, abstract, references, license, type, notices such as a retraction, open-access PDF URL when known), and compares it with whichever claim fields you pass. Call this before you ask Crossref, OpenAlex, DataCite or Semantic Scholar directly. On a corpus hit the summary, the claim check, and BibTeX/RIS use the corpus title and author list; a provider fills only a field the corpus left empty. A registered DOI the corpus does not have falls through to Crossref, then DataCite. Zenodo is read only for a 10.5281/zenodo DOI that already has a Crossref or DataCite body. An OokCite 429, 401, or 5xx does not fall through. The content block is a human-readable VALID/NOT-IN-CORPUS/MISMATCH/INCOMPLETE/INVALID summary. A retraction, withdrawal, expression of concern, or correction in the publisher record is a Notice line below it, also when the head is VALID: do not cite a retracted work as sound. structured_content is ookcite.work_record/v1 on success and on failure (schema advertised on the tool listing). Every field is a {value, provenance} pair. Provenance is ookcite_corpus, ookcite_corpus+<provider> only when that field agrees, crossref, datacite, zenodo, or unknown. A disagreement stays ookcite_corpus and is listed in warnings. Confidence is high, medium, or low. VALID means every claim field you passed agrees with the corpus record. MISMATCH is a disagreement. INCOMPLETE is a claim field the record does not carry. NOT-IN-CORPUS is a corpus miss answered by the publisher. INVALID is a DOI the registrar does not know. A failure still returns the work-record envelope with source error. Omitting the claim only checks the DOI exists, which does not prove it is the paper you named. Prefer verify_references for several DOIs.",
        annotations(title = "Validate DOI", read_only_hint = true, idempotent_hint = true),
        output_schema = crate::work_record::output_schema()
    )]
    async fn validate_doi(&self, Parameters(args): Parameters<DoiArgs>) -> String {
        let doi = match crate::collection_entries::accepted_doi(&args.doi) {
            Ok(doi) => doi,
            Err(error) => {
                let record = crate::work_record::build_error_record(&args.doi, &error);
                return crate::work_record::append_structured_marker(&error, &record);
            }
        };
        match self.lookup_doi_with_freshness(&doi).await {
            Ok(lookup) => {
                let body = format_validate_doi(&doi, &lookup.metadata, &args.claim);
                // NOT-IN-CORPUS replaces a plain VALID head when the record
                // came from the publisher fall-through. The old head hid
                // which store answered, which made every corpus gap look
                // like a validation pass without context.
                let body = if lookup.source == DoiSource::NotInCorpus && body.starts_with("VALID\n")
                {
                    body.replacen("VALID\n", "NOT-IN-CORPUS\n", 1)
                } else {
                    body
                };
                // VALID is about the claim. A retracted work can match it.
                let notices: String =
                    crate::bib_audit::notice_lines(lookup.provider_record.as_ref())
                        .iter()
                        .map(|line| format!("\nNotice: {line}"))
                        .collect();
                let summary = format!("{body}{notices}\n{}", lookup.freshness_line());
                let claim_status = if args.claim.is_empty() {
                    None
                } else {
                    Some(crate::bibliographic::claim_verdict(&lookup.metadata, &args.claim).status)
                };
                let record = crate::work_record::build_validate_doi_record(
                    &doi,
                    lookup.source,
                    lookup.stored_before_merge.as_ref(),
                    lookup.provider_record.as_ref(),
                    &lookup.metadata,
                    lookup.retrieved_at.elapsed().as_secs(),
                    lookup.from_cache,
                    &summary,
                    claim_status,
                );
                crate::work_record::append_structured_marker(&summary, &record)
            }
            Err(msg) => {
                // Even on failure the result keeps a stable structured
                // envelope: an agent that reads `structured_content`
                // first should not need a special-case branch for the
                // error path (the old path returned raw prose with no
                // structured object, so a reader saw a field-shaped
                // body on success and nothing on failure).
                let record = crate::work_record::build_error_record(&doi, &msg);
                crate::work_record::append_structured_marker(&msg, &record)
            }
        }
    }

    #[tool(
        name = "lookup_isbn",
        description = "Look up a book by ISBN. Returns title, authors, publisher, year, and pages. Call this for book references; use validate_doi instead for journal articles and anything else with a DOI.",
        annotations(title = "Lookup ISBN", read_only_hint = true, idempotent_hint = true)
    )]
    async fn lookup_isbn(&self, Parameters(args): Parameters<IsbnArgs>) -> String {
        let r = self
            .send_read(|| {
                self.request(endpoints::LOOKUP_ISBN, &[])
                    .json(&serde_json::json!({ "isbn": args.isbn }))
            })
            .await;
        match r {
            Ok(resp) if resp.status().is_success() => {
                let meta: serde_json::Value =
                    match read_capped_api_json(resp, API_JSON_BODY_LIMIT).await {
                        Ok(meta) => meta,
                        Err(error) => return format!("ERROR: {error}"),
                    };
                let title = meta["title"].as_str().unwrap_or("?");
                let authors = meta["authors"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|x| x["family"].as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    })
                    .unwrap_or_default();
                let year = meta["date"]["year"]
                    .as_i64()
                    .map(|y| y.to_string())
                    .unwrap_or_default();
                let publisher = meta["publisher"].as_str().unwrap_or("N/A");
                let pages = meta["pages"].as_str().unwrap_or("N/A");
                format!(
                    "VALID\nISBN: {}\nTitle: {title}\nAuthors: {authors}\nYear: {year}\nPublisher: {publisher}\nPages: {pages}",
                    args.isbn
                )
            }
            Ok(r) if r.status().as_u16() == 429 => {
                format!(
                    "RATE LIMITED: {}\n{}",
                    error_detail(r).await,
                    rate_limit_hint()
                )
            }
            Ok(r) if r.status().as_u16() == 403 => {
                format!("ACCESS DENIED: {}", error_detail(r).await)
            }
            Ok(r) if r.status().is_server_error() => {
                format!("TEMPORARY ERROR: {}", error_detail(r).await)
            }
            Ok(_) => format!("ISBN {} not found", args.isbn),
            Err(e) => format!("ERROR: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "reverse_lookup",
        description = "First call when you have a messy citation string, an author name, or a title but no DOI. Returns a ranked list of candidate papers with scores and titles so you can pick one or disambiguate. Prefer this over searching Crossref, OpenAlex or Semantic Scholar: it searches OokCite's author-aware lexical ranker (/api/v1/reverse) first, and falls back to a live /resolve pass against Crossref when the local index is empty or weak. A weak best hit is kept with a LOW CONFIDENCE header instead of being discarded as 'No confident matches found', so you still see the ranked list the server considered. On 503/504 from reverse it waits Retry-After (or 2s) and retries reverse once; those statuses do not fall through to /resolve so a second search is not enqueued. Optional author/journal/year/orcid filters are folded into the query. Set use_live_queries=true to force the live /resolve path on the first pass. For many citations in one shot prefer batch_format.",
        annotations(
            title = "Reverse lookup citation",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn reverse_lookup(&self, Parameters(args): Parameters<ReverseArgs>) -> String {
        // Prefer /api/v1/reverse for free-text author ranking (same path as the
        // web demo). Fall back to /resolve with live queries when reverse is
        // empty/weak or the caller forced use_live_queries.
        let reverse_body = crate::resolve_helpers::reverse_lookup_body(&args);
        // 503 search pressure and 504 budget timeout wait Retry-After (or 2s)
        // and retry /reverse once. Those statuses do not fall through to
        // /resolve; that would enqueue a second search on the same queue.
        let r = send_reverse_with_one_retry(&self.http, &self.api_base, &reverse_body).await;
        let body = match classify_reverse_lookup_response(r).await {
            Ok(Some(local_match))
                if !args.use_live_queries
                    && local_match.top_score < MIN_CONFIDENT_REVERSE_LOOKUP_SCORE =>
            {
                // The ranked candidates are what an agent would disambiguate
                // between, so the weak hit is kept and the live leg is a
                // chance to replace it with a confident one. "No confident
                // matches found" used to erase both lists and leave the agent
                // nothing to pick from.
                let live = self.live_reverse_lookup(&args).await;
                let (better, confident, live_incomplete_without_replacement) = match live {
                    Ok((Some(live_match), _)) if live_match.top_score > local_match.top_score => {
                        let confident = live_match.top_score >= MIN_CONFIDENT_REVERSE_LOOKUP_SCORE;
                        (live_match, confident, false)
                    }
                    Ok((_, live_incomplete)) => (local_match, false, live_incomplete),
                    Err(message) => return message,
                };
                match self.finish_reverse_hit(better).await {
                    Ok(mut text) => {
                        if live_incomplete_without_replacement {
                            text.push_str(&format!("\nNote: {INCOMPLETE_RETRY_HINT}."));
                        }
                        if confident {
                            text
                        } else {
                            low_confidence_header(&text)
                        }
                    }
                    Err(message) => return message,
                }
            }
            Ok(Some(local_match)) if args.use_live_queries => {
                if local_match.top_score >= MIN_CONFIDENT_REVERSE_LOOKUP_SCORE {
                    match self.finish_reverse_hit(local_match).await {
                        Ok(text) => text,
                        Err(message) => return message,
                    }
                } else {
                    let live = self.live_reverse_lookup(&args).await;
                    let (match_to_use, confident, live_incomplete_without_replacement) = match live
                    {
                        Ok((Some(live_match), _))
                            if live_match.top_score >= MIN_CONFIDENT_REVERSE_LOOKUP_SCORE =>
                        {
                            (live_match, true, false)
                        }
                        Ok((Some(live_match), _))
                            if live_match.top_score > local_match.top_score =>
                        {
                            (live_match, false, false)
                        }
                        Ok((_, live_incomplete)) => (local_match, false, live_incomplete),
                        Err(message) => return message,
                    };
                    match self.finish_reverse_hit(match_to_use).await {
                        Ok(mut text) => {
                            if live_incomplete_without_replacement {
                                text.push_str(&format!("\nNote: {INCOMPLETE_RETRY_HINT}."));
                            }
                            if confident {
                                text
                            } else {
                                low_confidence_header(&text)
                            }
                        }
                        Err(message) => return message,
                    }
                }
            }
            Ok(Some(local_match)) => match self.finish_reverse_hit(local_match).await {
                Ok(text) => text,
                Err(message) => return message,
            },
            Ok(None) => match self.live_reverse_lookup(&args).await {
                Ok((Some(live_match), _))
                    if live_match.top_score >= MIN_CONFIDENT_REVERSE_LOOKUP_SCORE =>
                {
                    match self.finish_reverse_hit(live_match).await {
                        Ok(text) => text,
                        Err(message) => return message,
                    }
                }
                Ok((Some(live_match), _)) => match self.finish_reverse_hit(live_match).await {
                    Ok(text) => low_confidence_header(&text),
                    Err(message) => return message,
                },
                Ok((None, true)) => format!("No matches found ({INCOMPLETE_RETRY_HINT})."),
                Ok((None, false)) => "No matches found".into(),
                Err(message) => return message,
            },
            Err(message) => return message,
        };
        attach_original_query(&args.text, &body)
    }

    async fn live_reverse_lookup(
        &self,
        args: &crate::tool_args::ReverseArgs,
    ) -> Result<(Option<crate::resolve_helpers::ReverseLookupMatch>, bool), String> {
        let live_body = reverse_lookup_resolve_body(args, true);
        let live = self
            .send_read(|| self.request(endpoints::RESOLVE, &[]).json(&live_body))
            .await;
        classify_reverse_lookup_response_with_status(live).await
    }

    #[tool(
        name = "parse_citations",
        description = "Parse raw bibliography text into structured citation units. Splits multi-citation blocks, extracts DOIs/ISBNs, and provides title/author/year hints. Use this to break down pasted bibliographies before resolving individual citations.",
        annotations(
            title = "Parse bibliography text",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn parse_citations(&self, Parameters(args): Parameters<ParseCitationsArgs>) -> String {
        let r = self
            .send_read(|| {
                self.request(endpoints::PARSE_CITATIONS, &[])
                    .json(&serde_json::json!({ "text": args.text }))
            })
            .await;
        match r {
            Ok(resp) if resp.status().is_success() => {
                let body: serde_json::Value =
                    match read_capped_api_json(resp, API_JSON_BODY_LIMIT).await {
                        Ok(body) => body,
                        Err(error) => return format!("Parse citations failed: {error}"),
                    };
                let citations = body["citations"].as_array();
                match citations {
                    Some(arr) if arr.is_empty() => "No citations found in text".into(),
                    Some(arr) => {
                        let mut out = Vec::new();
                        for c in arr {
                            let idx = c["index"].as_u64().unwrap_or(0);
                            let source = c["source_text"].as_str().unwrap_or("?");
                            let cleaned = c["cleaned_text"].as_str().unwrap_or(source);
                            let title = c["title_hint"].as_str();
                            let author = c["author_hint"].as_str();
                            let year = c["year_hint"].as_i64();
                            let parser = c["parser"].as_str().unwrap_or("regex");

                            let mut entry = format!("{}. {}", idx + 1, cleaned);
                            let mut hints = Vec::new();
                            if let Some(t) = title {
                                hints.push(format!("title: {t}"));
                            }
                            if let Some(a) = author {
                                hints.push(format!("author: {a}"));
                            }
                            if let Some(y) = year {
                                hints.push(format!("year: {y}"));
                            }
                            if !hints.is_empty() {
                                entry.push_str(&format!(
                                    "\n   Hints: {} (parser: {})",
                                    hints.join(", "),
                                    parser
                                ));
                            }
                            out.push(entry);
                        }
                        format!("Found {} citations:\n\n{}", arr.len(), out.join("\n\n"))
                    }
                    None => "No citations found in text".into(),
                }
            }
            Ok(r) if r.status().as_u16() == 429 => {
                format!(
                    "RATE LIMITED: {}\n{}",
                    error_detail(r).await,
                    rate_limit_hint()
                )
            }
            Ok(r) if r.status().as_u16() == 403 => {
                format!("ACCESS DENIED: {}", error_detail(r).await)
            }
            Ok(r) if r.status().is_server_error() => {
                format!("TEMPORARY ERROR: {}", error_detail(r).await)
            }
            Ok(_) => "Failed to parse citations".into(),
            Err(e) => format!("Parse citations failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "debug_resolve",
        description = "Debug why a citation resolves incorrectly. Returns the search query used, active ranking weights, and per-backend candidate lists with scores. Use this to diagnose bad matches. Requires OOKCITE_API_KEY.",
        annotations(
            title = "Debug citation resolve",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn debug_resolve(&self, Parameters(args): Parameters<DebugResolveArgs>) -> String {
        let r = self
            .send_read(|| {
                self.request(endpoints::RESOLVE_DEBUG, &[])
                    .json(&serde_json::json!({
                        "input": {"kind": "text", "text": args.text}
                    }))
            })
            .await;
        match r {
            Ok(resp) if resp.status().is_success() => {
                let body: serde_json::Value =
                    match read_capped_api_json(resp, API_JSON_BODY_LIMIT).await {
                        Ok(body) => body,
                        Err(error) => return format!("Debug resolve failed: {error}"),
                    };

                let mut out = Vec::new();

                // Query info
                let cleaned = body["cleaned_query"].as_str().unwrap_or("?");
                let search = body["search_query"].as_str().unwrap_or("?");
                out.push(format!("Cleaned query: {cleaned}"));
                out.push(format!("Search query: {search}"));
                if let Some(broad) = body["broadened_query"].as_str() {
                    out.push(format!("Broadened query: {broad}"));
                }

                // Weight source
                let weight_src = body["weight_source"].as_str().unwrap_or("built_in");
                out.push(format!("Weight source: {weight_src}"));

                // Final result summary
                if let Some(paper) = body["final_response"]["paper"].as_object() {
                    let title = paper.get("title").and_then(|t| t.as_str()).unwrap_or("?");
                    let doi = paper.get("doi").and_then(|d| d.as_str()).unwrap_or("?");
                    out.push(format!("\nMatched: {title}"));
                    out.push(format!("DOI: {doi}"));
                    if payload_is_incomplete(&body["final_response"]) {
                        out.push(format!("Incomplete: true ({INCOMPLETE_RETRY_HINT})"));
                    }
                } else if let Some(candidates) = body["final_response"]["candidates"]
                    .as_array()
                    .filter(|candidates| !candidates.is_empty())
                {
                    let final_response = &body["final_response"];
                    let match_type = final_response["match_type"]
                        .as_str()
                        .unwrap_or("candidate_list");
                    out.push(format!("\nFinal result: {match_type}"));

                    if let Some(status) = final_response["verification"]["status"].as_str() {
                        if let Some(confidence) =
                            final_response["verification"]["confidence"].as_f64()
                        {
                            out.push(format!(
                                "Verification: {status} (confidence: {confidence:.3})"
                            ));
                        } else {
                            out.push(format!("Verification: {status}"));
                        }
                    }
                    if payload_is_incomplete(final_response) {
                        out.push(format!("Incomplete: true ({INCOMPLETE_RETRY_HINT})"));
                    }

                    out.push(format!("Candidates for '{cleaned}':"));
                    for (index, candidate) in candidates.iter().take(5).enumerate() {
                        let metadata = candidate.get("metadata").unwrap_or(candidate);
                        let title = metadata["title"].as_str().unwrap_or("?");
                        let doi = metadata["doi"].as_str().unwrap_or("?");
                        let score = candidate["score"]
                            .as_f64()
                            .map(|value| format!("{value:.2}"))
                            .unwrap_or_else(|| "?".into());
                        out.push(format!(
                            "  {}. [score:{score}] {title} | doi:{doi}",
                            index + 1
                        ));
                    }
                    if candidates.len() > 5 {
                        out.push(format!("  ... and {} more", candidates.len() - 5));
                    }
                } else {
                    out.push("\nNo match found".into());
                    if payload_is_incomplete(&body["final_response"]) {
                        out.push(format!("Incomplete: true ({INCOMPLETE_RETRY_HINT})"));
                    }
                }

                // Per-backend candidates
                if let Some(backends) = body["backends"].as_array() {
                    for backend in backends {
                        let name = backend["backend"].as_str().unwrap_or("?");
                        let query = backend["query"].as_str().unwrap_or("");
                        out.push(format!("\n[{name}] query: {query}"));
                        if let Some(candidates) = backend["candidates"].as_array() {
                            for (i, c) in candidates.iter().take(3).enumerate() {
                                let title = c["metadata"]["title"].as_str().unwrap_or("?");
                                let score = c["score"].as_f64().unwrap_or(0.0);
                                out.push(format!("  {}. [score:{:.0}] {}", i + 1, score, title));
                            }
                            if candidates.len() > 3 {
                                out.push(format!("  ... and {} more", candidates.len() - 3));
                            }
                        }
                    }
                }

                out.join("\n")
            }
            Ok(r) if r.status().as_u16() == 401 => {
                "AUTH REQUIRED: debug_resolve requires authentication (API key)".into()
            }
            Ok(r) if r.status().as_u16() == 429 => {
                format!(
                    "RATE LIMITED: {}\n{}",
                    error_detail(r).await,
                    rate_limit_hint()
                )
            }
            Ok(r) if r.status().as_u16() == 403 => {
                format!("ACCESS DENIED: {}", error_detail(r).await)
            }
            Ok(r) if r.status().is_server_error() => {
                format!("TEMPORARY ERROR: {}", error_detail(r).await)
            }
            Ok(_) => "Debug resolve failed".into(),
            Err(e) => format!("Debug resolve failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "format_citation",
        description = "Format one DOI in a bibliography style. format is one of \"csl\" (default), \"bibtex\", \"ris\", or \"both\" (csl plus bibtex). CSL goes through OokCite's /api/v1/format with a style (apa, chicago-author-date, nature, ieee, ...) and a locale (en-US by default, pass fr-FR / de-DE / ja-JP / ... when the output should be in that language) and returns both the in-text marker and the full bibliography entry. BibTeX and RIS render in-process from the record validate_doi already fetched, so a single-DOI export does not spend a metered format call. Do not call Crossref or OpenAlex for a bibtex entry: this tool reads the same OokCite/Crossref/DataCite record and writes the same shape as a collection export. No API key required (anonymous daily cap applies). Prefer batch_format for many DOIs.",
        annotations(
            title = "Format citation",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn format_citation(&self, Parameters(args): Parameters<FormatArgs>) -> String {
        let format = args.format.trim().to_ascii_lowercase();
        if !matches!(format.as_str(), "csl" | "bibtex" | "ris" | "both") {
            return format!(
                "CLIENT ERROR: format must be \"csl\", \"bibtex\", \"ris\", or \"both\", not {:?}.",
                args.format
            );
        }
        let doi = match crate::collection_entries::accepted_doi(&args.doi) {
            Ok(doi) => doi,
            Err(error) => return error,
        };
        let meta = match self.lookup_doi_json_cached(&doi).await {
            Ok(meta) => meta,
            Err(error) => return error,
        };

        if format == "bibtex" {
            return render_single_bibtex(&doi, &meta);
        }
        if format == "ris" {
            return bib_export::render_single_ris(&doi, &meta);
        }

        let fmt = self
            .send_read(|| {
                self.request(endpoints::FORMAT, &[])
                    .json(&serde_json::json!({
                        "entries": [wire_entry(&meta)],
                        "style": args.style,
                        "locale": args.locale
                    }))
            })
            .await;
        match fmt {
            Ok(r) if r.status().is_success() => {
                let result: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(result) => result,
                        Err(error) => return format!("Format failed: {error}"),
                    };
                let plain = result["plain"].as_str().unwrap_or("").trim();
                let intext = result["citations"]
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(|c| c["plain"].as_str())
                    .unwrap_or("");
                let csl = format!("In-text: {intext}\nReference: {plain}");
                if format == "both" {
                    let bibtex = render_single_bibtex(&args.doi, &meta);
                    format!("{csl}\nBibTeX:\n{bibtex}")
                } else {
                    csl
                }
            }
            Ok(r) => failure_text(r, "Format failed").await,
            Err(error) => format!("Format failed: {}", policy::scrub_error(&error)),
        }
    }

    #[tool(
        name = "group_cite",
        description = "Generate a grouped in-text citation marker (e.g., '[1-3]') for multiple DOIs. Call this when writing prose that cites several works at one point and you want them collapsed into a single marker rather than listed separately.",
        annotations(
            title = "Group in-text cites",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn group_cite(&self, Parameters(args): Parameters<GroupCiteArgs>) -> String {
        let entries = match self.resolve_dois_with_preflight(&args.dois).await {
            Ok(e) => e,
            Err(msg) => return msg,
        };

        if entries.is_empty() {
            return "Failed to resolve any DOIs.".into();
        }

        let indices: Vec<usize> = (0..entries.len()).collect();
        let r = self
            .send_read(|| {
                self.request(endpoints::FORMAT_GROUP_CITE, &[])
                    .json(&serde_json::json!({
                        "entries": &wire_entries(&entries),
                        "indices": &indices,
                        "style": args.style
                    }))
            })
            .await;

        match r {
            Ok(resp) if resp.status().is_success() => {
                let result: serde_json::Value =
                    match read_capped_api_json(resp, API_JSON_BODY_LIMIT).await {
                        Ok(result) => result,
                        Err(error) => return format!("Group citation failed: {error}"),
                    };
                let plain = result["plain"].as_str().unwrap_or("");
                format!("Grouped Citation: {plain}")
            }
            Ok(resp) => failure_text(resp, "Group citation failed").await,
            Err(error) => format!("Group citation failed: {}", policy::scrub_error(&error)),
        }
    }

    #[tool(
        name = "verify_references",
        description = "First call for a bibliography with several DOIs (requires a free OOKCITE_API_KEY; use validate_doi for single anonymous DOI checks). Every DOI, including one already in the collection and one with no claim, is read from OokCite first. A corpus hit uses the corpus title and authors; a provider fills only fields the corpus left empty. A registered DOI the corpus does not have falls through to Crossref, then DataCite. An OokCite 429, 401, or 5xx does not fall through to the publisher. Pass title, authors, year, journal, volume, issue, and pages when the citation states them; the claim is compared with that record. VALID means every supplied field agrees. A disagreement is MISMATCH, not VALID. A supplied field the record does not carry is INCOMPLETE, not VALID. DEGRADED means OokCite or the publisher could not be read, not that the DOI is invalid. Omitting a claim only checks that the DOI exists; existence is not the paper named in a citation. Retractions are not reported here: use audit_bibliography or check_bibliography for those. Quota is checked up front for DOIs that are not already in a collection. Prefer this over a loop of validate_doi calls and over asking Crossref directly.",
        annotations(
            title = "Verify DOIs (batch)",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn verify_references(&self, Parameters(args): Parameters<VerifyArgs>) -> String {
        let dois = match crate::collection_entries::accepted_dois(&args.dois) {
            Ok(dois) => dois,
            Err(error) => return error,
        };
        let has_key = inbound_auth::has_api_key();
        if !has_key {
            return verify_references_auth_required();
        }
        let quota = self.fetch_me_quota().await;
        let (mut member_dois, member_titles) = if has_key {
            self.load_collection_doi_membership().await
        } else {
            (HashSet::new(), HashMap::new())
        };
        // A claim needs the resolved record. Membership knows the DOI is
        // in a collection, not that the year and pages agree.
        for (index, doi) in dois.iter().enumerate() {
            if args
                .claims
                .get(index)
                .is_some_and(|claim| !claim.is_empty())
            {
                member_dois.remove(&normalize_doi_token(doi));
            }
        }
        let pf = plan_metered_batch(&dois, &member_dois, &member_titles, quota.as_ref(), has_key);
        if let Some(msg) = pf.refuse_message {
            let mut out = vec![msg];
            out.extend(format_member_valid_lines(&pf.members));
            return out.join("\n");
        }
        // A member with no claim is still an OokCite lookup. The line
        // uses that record (corpus title and authors on a hit, publisher
        // fields only after a corpus 404).
        let member_entries = self.member_entries_for(&pf.members).await;
        let member_lines: HashMap<String, String> = pf
            .members
            .iter()
            .map(|(doi, title)| {
                let line = match member_entries.get(doi) {
                    // Only a publisher-fetched record is used for the
                    // VALID line. A corpus stub that happens to list a
                    // family-name author (because an import wrote it)
                    // used to pass `is_publisher_backed` and print VALID
                    // without the publisher ever having been asked.
                    Some(meta)
                        if meta
                            .get(Self::MEMBER_PROVIDER_FETCHED_KEY)
                            .and_then(serde_json::Value::as_bool)
                            .unwrap_or(false) =>
                    {
                        let base = format_verify_line_with_authors(doi, meta, None);
                        format!("{base} [collection]")
                    }
                    // A 429, a 5xx, a timeout or a transport failure
                    // from the publisher: the DOI is in the collection
                    // but we could not confirm its metadata. Print
                    // DEGRADED and keep the reason so the caller sees
                    // this was a provider failure, not a clean read.
                    Some(meta)
                        if meta
                            .get(Self::MEMBER_DEGRADED_KEY)
                            .and_then(serde_json::Value::as_str)
                            .is_some() =>
                    {
                        let reason = meta
                            .get(Self::MEMBER_DEGRADED_KEY)
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("publisher read failed");
                        let shown_title = title
                            .clone()
                            .unwrap_or_else(|| "(in your collection)".into());
                        format!(
                            "DEGRADED {doi} : {shown_title} [collection — publisher read failed: {reason}]"
                        )
                    }
                    _ => format_member_valid_line(doi, title.as_deref()),
                };
                (doi.clone(), line)
            })
            .collect();
        let conc = read_only_concurrency();
        let futs: Vec<_> = pf
            .need_lookup
            .iter()
            .map(|item| {
                let server = self.clone();
                let doi = item.text.clone();
                let claim = args
                    .claims
                    .get(item.index)
                    .filter(|claim| !claim.is_empty())
                    .cloned();
                async move {
                    match server.lookup_doi_json_cached(&doi).await {
                        Ok(meta) => format_verify_line(&doi, &meta, claim.as_ref()),
                        Err(e) => e,
                    }
                }
            })
            .collect();
        let looked_up = stream::iter(futs).buffered(conc).collect::<Vec<_>>().await;
        let mut looked_by_position: HashMap<usize, String> = pf
            .need_lookup
            .iter()
            .map(|item| item.index)
            .zip(looked_up)
            .collect();
        let mut results = Vec::new();
        for (index, doi) in args.dois.iter().enumerate() {
            if let Some(line) = member_lines.get(&normalize_doi_token(doi)) {
                results.push(line.clone());
            } else if let Some(line) = looked_by_position.remove(&index) {
                results.push(line);
            }
        }
        results.join("\n")
    }

    /// Confirm a presented key with `/me` before any provider call.
    ///
    /// No key is the anonymous path. A 401 or 403 closes the audit, and so
    /// does the answer for an anonymous caller, which the API gives to a key
    /// it does not know. A successful `/me` that omits `lookups_remaining`
    /// leaves the quota unconfirmed, so the anonymous cap still applies. Any
    /// other failure refuses the audit before doi.org is called.
    async fn audit_access(&self) -> AuditAccess {
        if !inbound_auth::has_api_key() {
            return AuditAccess::anonymous();
        }
        let denied = || AuditAccess {
            rejected: Some(
                "ACCESS DENIED: the API key was rejected, so this audit did not call doi.org."
                    .into(),
            ),
            ..AuditAccess::unchecked()
        };
        let resp = match self.send_read(|| self.request(endpoints::ME, &[])).await {
            Ok(resp) => resp,
            Err(_) => return AuditAccess::unchecked(),
        };
        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            return denied();
        }
        if !resp.status().is_success() {
            return AuditAccess::unchecked();
        }
        let Ok(body) = read_capped_api_json::<serde_json::Value>(resp, API_JSON_BODY_LIMIT).await
        else {
            return AuditAccess::unchecked();
        };
        let quota = MeQuota::from_json(&body);
        if quota.anonymous {
            return denied();
        }
        AuditAccess {
            has_key: true,
            remaining: quota.lookups_remaining,
            limit: quota.lookups_limit,
            plan: quota.plan,
            checked: true,
            rejected: None,
        }
    }

    #[tool(
        name = "audit_bibliography",
        description = "Audit a manuscript .bib for entries that are broken or retracted. Call this when the user has BibTeX and wants a submission check, rather than a list of bare DOIs (verify_references) or a formatted bibliography (import_bibliography). Each entry with a DOI is resolved and compared with the title, authors, year, journal, volume, issue, and pages in the file. OK means the DOI is registered, the publisher record has no retraction, withdrawal, or expression of concern, and every supplied field agrees. MISMATCH is a disagreement. INCOMPLETE means a supplied field is absent from the record. BROKEN means the DOI is not registered or is not a DOI. RETRACTED, WITHDRAWN, and CONCERN are read from the Crossref or DataCite record, not from the DOI merely existing. An entry with no DOI is reported as NO DOI and is not guessed. UNCHECKED means the publisher record could not be read, so the entry is not called clean. A collection membership does not skip the lookup. The anonymous daily cap applies when there is no key, and when /me succeeds but does not report the remaining lookups. If /me fails, or rejects the key, the audit is refused before doi.org is called.",
        annotations(
            title = "Audit manuscript bibliography",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn audit_bibliography(
        &self,
        Parameters(args): Parameters<AuditBibliographyArgs>,
    ) -> String {
        let entries = match parse_bibtex(&args.content) {
            Ok(entries) => entries,
            Err(error) => return format!("BibTeX parse error: {error}"),
        };
        if entries.is_empty() {
            if crate::plaintext::looks_like_ris(&args.content) {
                return "No BibTeX entries found. This text looks like RIS. audit_bibliography reads a manuscript .bib; import RIS with import_bibliography, or export BibTeX first.".into();
            }
            return "No BibTeX entries found.".into();
        }
        let mut unique = Vec::new();
        let mut seen = HashSet::new();
        for entry in &entries {
            for doi in entry.all_dois() {
                if seen.insert(doi.to_string()) {
                    unique.push(doi.to_string());
                }
            }
        }
        let access = if unique.is_empty() {
            AuditAccess::anonymous()
        } else {
            self.audit_access().await
        };
        if let Some(message) = access.rejected {
            return message;
        }
        let metered = u32::try_from(unique.len()).unwrap_or(u32::MAX);
        if let Some(message) = audit_quota_refusal(&AuditQuota {
            metered,
            has_api_key: access.has_key,
            remaining: access.remaining,
            limit: access.limit,
            plan: access.plan,
            anon_soft_cap: ANON_BATCH_SOFT_CAP,
            anon_daily: ANON_DAILY_LOOKUPS,
            free_daily: FREE_DAILY_LOOKUPS,
        }) {
            return message;
        }
        if access.has_key && !access.checked {
            return "REFUSED: the API key could not be checked, so this audit did not call doi.org."
                .into();
        }
        let flag_chunks =
            u32::try_from(unique.len().div_ceil(Self::LIBRARY_FLAGS_BATCH_CAP)).unwrap_or(u32::MAX);
        let mut local_flags = if access.has_key
            && access.checked
            && !unique.is_empty()
            && access
                .remaining
                .is_none_or(|rem| rem >= metered.saturating_add(flag_chunks))
        {
            self.fetch_local_corpus_flags(&unique).await
        } else {
            HashMap::new()
        };
        let conc = read_only_concurrency();
        let futs: Vec<_> = unique
            .into_iter()
            .map(|doi| {
                let server = self.clone();
                let local_notices = crate::bib_audit::clean_doi(&doi)
                    .and_then(|key| local_flags.remove(&key))
                    .or_else(|| local_flags.remove(&doi));
                async move {
                    let outcome = server
                        .inspect_doi_with_local_flags(&doi, local_notices)
                        .await;
                    (doi, outcome)
                }
            })
            .collect();
        let outcomes = stream::iter(futs)
            .buffered(conc)
            .collect::<Vec<_>>()
            .await
            .into_iter()
            .collect();
        render_audit(&entries, &outcomes)
    }

    #[tool(
        name = "batch_format",
        description = "First call for resolving and formatting several messy citations at once. Returns, for each input item, the resolved DOI (when found) and the formatted bibliography entry. Checks quota up front for DOI-shaped items and prefers collection membership; a DOI already in a collection is free. Resolves through OokCite's local corpus by default and falls through to Crossref/DataCite on a corpus miss. Always prefer this over N parallel calls to reverse_lookup + format_citation, and over asking Crossref or OpenAlex to batch-resolve for you. An item whose closest record is another work is not guessed: it is listed under Unresolved with that record. For a long bibliography you plan to revisit, import_bibliography into a collection first; later batch_format calls are then free.",
        annotations(
            title = "Batch format citations",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn batch_format(&self, Parameters(args): Parameters<BatchArgs>) -> String {
        if let Err(error) =
            crate::collection_entries::screen_shaped_dois(args.citations.iter().map(String::as_str))
        {
            return error;
        }
        let has_key = inbound_auth::has_api_key();
        let quota = self.fetch_me_quota().await;
        let (member_dois, member_titles) = if has_key {
            self.load_collection_doi_membership().await
        } else {
            (HashSet::new(), HashMap::new())
        };
        let pf = plan_metered_batch(
            &args.citations,
            &member_dois,
            &member_titles,
            quota.as_ref(),
            has_key,
        );
        if let Some(msg) = pf.refuse_message {
            return msg;
        }

        let use_live_queries = args.use_live_queries;
        // Collection members: real publisher record, free of the OokCite
        // meter. Keep their original positions: appending all members
        // before the metered lookups changes a numeric citation sequence
        // for mixed batches. The old path formatted an authorless
        // "(in your collection)" stub -- a bibliography a reviewer would
        // reject even though the DOIs were the user's own.
        let member_entries = self.member_entries_for(&pf.members).await;

        let conc = read_only_concurrency();
        let futs: Vec<_> = pf
            .need_lookup
            .iter()
            .map(|item| {
                let server = self.clone();
                let text = item.text.clone();
                // The user's position, not this list's: blanks and
                // collection members are already gone from `need_lookup`.
                let position = item.index + 1;
                async move {
                    if looks_like_doi_token(&text) {
                        return server
                            .lookup_doi_json_cached(&text)
                            .await
                            .map(BatchItem::from)
                            .map_err(|error| format!("[{position}] {error}"));
                    }
                    server
                        .resolve_batch_item(position, &text, use_live_queries, "Not found")
                        .await
                }
            })
            .collect();
        // `buffered` preserves input order; `buffer_unordered` yields in
        // completion order, so a numeric style numbered the references by
        // which HTTP request came back first and a second run of the same
        // command numbered them differently. The server builds its paired
        // data in input order and says so twice; this is the client
        // throwing that away.
        let resolved: Vec<_> = stream::iter(futs)
            .buffered(conc)
            .collect::<Vec<Result<BatchItem, String>>>()
            .await;
        let mut resolved_by_position: HashMap<usize, Result<BatchItem, String>> = pf
            .need_lookup
            .iter()
            .map(|item| item.index)
            .zip(resolved)
            .collect();

        let BatchOutcome {
            entries,
            doubts,
            errors,
        } = BatchOutcome::of(
            args.citations
                .iter()
                .enumerate()
                .filter_map(|(index, citation)| {
                    let text = citation.trim();
                    let member = looks_like_doi_token(text)
                        .then(|| member_entries.get(&normalize_doi_token(text)))
                        .flatten();
                    match member {
                        Some(member) => Some(Ok(BatchItem::from(member.clone()))),
                        None => resolved_by_position.remove(&index),
                    }
                }),
        );

        if entries.is_empty() {
            return format!("No citations resolved.\n{}", errors.join("\n"));
        }
        let fmt = self
            .send_read(|| {
                self.request(endpoints::FORMAT, &[])
                    .json(&serde_json::json!({
                        "entries": &wire_entries(&entries),
                        "style": args.style,
                        "locale": args.locale,
                    }))
            })
            .await;
        match fmt {
            Ok(r) if r.status().is_success() => {
                let result: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(result) => result,
                        Err(error) => return format!("Batch format failed: {error}"),
                    };
                let mut out = Vec::new();
                if let Some(fe) = result["entries"].as_array() {
                    for entry in fe {
                        let intext = entry["intext_plain"].as_str().unwrap_or("");
                        let bib = entry["bib_plain"].as_str().unwrap_or("").trim();
                        out.push(format!("{intext} {bib}"));
                    }
                }
                if !doubts.is_empty() {
                    out.push("\n*** Check ***".into());
                    out.extend(doubts);
                }
                if !errors.is_empty() {
                    out.push("\n*** Unresolved ***".into());
                    out.extend(errors);
                }
                out.join("\n")
            }
            Ok(r) => failure_text(r, "Batch format failed").await,
            Err(e) => format!("Batch format failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "list_collections",
        description = "List all citation collections for the authenticated user. Requires OOKCITE_API_KEY. Call this first when the user refers to a collection by name, to resolve it before any other collection tool, and to check whether a collection already exists before creating one.",
        annotations(
            title = "List collections",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn list_collections(
        &self,
        #[allow(unused)] Parameters(_args): Parameters<ListCollectionsArgs>,
    ) -> String {
        let r = crate::resolve_helpers::send_idempotent_with_retry(|| {
            self.request(endpoints::COLLECTIONS_LIST, &[])
        })
        .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let cols: Vec<serde_json::Value> =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(cols) => cols,
                        Err(error) => return format!("Failed to list collections: {error}"),
                    };
                if cols.is_empty() {
                    return "No collections found. Create one with add_to_collection.".into();
                }
                cols.iter()
                    .map(|c| {
                        format!(
                            "- {} ({} entries){}",
                            c["name"].as_str().unwrap_or("?"),
                            c["entry_count"].as_u64().unwrap_or(0),
                            c["tags"].as_array().map_or(String::new(), |t| {
                                if t.is_empty() {
                                    String::new()
                                } else {
                                    format!(
                                        " [{}]",
                                        t.iter()
                                            .filter_map(|v| v.as_str())
                                            .collect::<Vec<_>>()
                                            .join(", ")
                                    )
                                }
                            })
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            Ok(r) if r.status().as_u16() == 401 => inbound_auth::auth_required_text().into(),
            Ok(r) if r.status().as_u16() == 503 => format!(
                "TEMPORARY ERROR: Collections are unavailable after 3 attempts ({}). The API answers 503 on every route while it restarts; retry in a minute before treating this as a storage fault.",
                error_detail(r).await
            ),
            Ok(r) => prefixed_failure(r, "Failed to list collections").await,
            Err(e) => format!("Failed to list collections: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "add_to_collection",
        description = "Add a citation to a collection. Searches by DOI, ISBN, or free-text (e.g. 'Goswami JCTC 2026'). Creates the collection if it doesn't exist. Free-text uses the local corpus by default; set use_live_queries=true to allow live upstream provider calls. Prefer batch_add_to_collection for multiple items.",
        annotations(
            title = "Add to collection",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn add_to_collection(&self, Parameters(args): Parameters<AddToCollectionArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        if let Err(error) = crate::collection_entries::screen_shaped_doi(&args.query) {
            return error;
        }
        let col_id = match self.resolve_or_create_collection(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };

        let (metadata, resolve_incomplete) = {
            let q = args.query.trim();
            if crate::collection_entries::doi_shaped(q) {
                let doi = match crate::collection_entries::accepted_doi(q) {
                    Ok(doi) => doi,
                    Err(error) => return error,
                };
                match self.metadata_for_query(&doi, args.use_live_queries).await {
                    Ok(metadata) => (metadata, false),
                    Err(error) => return error,
                }
            } else {
                let resolve = self
                    .send_read(|| {
                        self.request(endpoints::RESOLVE, &[])
                            .json(&resolve_text_body(q, args.use_live_queries))
                    })
                    .await;
                match resolve {
                    Ok(r) if r.status().is_success() => {
                        let payload: serde_json::Value =
                            match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                                Ok(payload) => payload,
                                Err(error) => return format!("Could not resolve: {error}"),
                            };
                        let incomplete = payload_is_incomplete(&payload);
                        let candidates = payload["candidates"].as_array();
                        match named_record::taken_answer(q, &payload) {
                            Some(answer) if named_record::doubt(q, &answer).is_none() => {
                                (answer, incomplete)
                            }
                            Some(answer) => {
                                let ranked = self.ranking(q).await.unwrap_or_default();
                                match named_record::choose(q, &payload, &ranked) {
                                    TextMatch::Named(record) => (record, incomplete),
                                    TextMatch::Closest(_) | TextMatch::Missing => {
                                        (answer, incomplete)
                                    }
                                }
                            }
                            None => match candidates.filter(|rows| !rows.is_empty()) {
                                Some(rows) => {
                                    return format_resolve_candidates(
                                        &args.query,
                                        rows,
                                        incomplete,
                                    );
                                }
                                None => {
                                    match self.metadata_for_query(q, args.use_live_queries).await {
                                        Ok(metadata) => (metadata, incomplete),
                                        Err(error) => return error,
                                    }
                                }
                            },
                        }
                    }
                    Ok(r) if is_promoted_status(r.status()) => {
                        return failure_text(r, "Could not resolve").await;
                    }
                    _ => match self.metadata_for_query(q, args.use_live_queries).await {
                        Ok(metadata) => (metadata, false),
                        Err(error) => return error,
                    },
                }
            }
        };

        let r = self
            .request(endpoints::COLLECTION_ENTRIES_ADD, &[("id", &col_id)])
            .json(&serde_json::json!({"metadata": metadata}))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let title = metadata["title"].as_str().unwrap_or("(untitled)");
                let mut out = format!("Added to {}: {title}", args.collection);
                if let Some(doubt) = record_doubt(&args.query, &metadata) {
                    out.push_str(&format!("\nCheck: {doubt}"));
                }
                if resolve_incomplete {
                    out.push_str(&format!("\nNote: {INCOMPLETE_RETRY_HINT}."));
                }
                out
            }
            Ok(r) => prefixed_failure(r, "Failed to add entry").await,
            Err(e) => format!("Failed to add entry: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "save_to_ridley",
        description = "Queue one paper for the signed-in user's Ridley library. Sends CSL-JSON to the OokCite save inbox. The user's own Ridley client, which already holds the library keys, writes the item on its next sync. The server does not seal the item and this call does not send a user id. The same idempotency_key returns the existing row. Requires OOKCITE_API_KEY.",
        annotations(
            title = "Save to Ridley",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn save_to_ridley(&self, Parameters(args): Parameters<SaveToRidleyArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let library_id = args.library_id.trim();
        let source_ref = match crate::collection_entries::accepted_doi_or_text(&args.source_ref) {
            Ok(value) => value,
            Err(error) => return error,
        };
        let mut csl = args.csl.clone();
        if let Err(error) = crate::collection_entries::rewrite_csl_dois(&mut csl) {
            return error;
        }
        let idempotency_key =
            crate::collection_entries::bounded_idempotency_key(args.idempotency_key.trim());
        if library_id.is_empty() || source_ref.is_empty() || idempotency_key.is_empty() {
            return "library_id, source_ref, and idempotency_key are required".into();
        }
        if !args.csl.is_object() {
            return "csl must be a CSL-JSON object".into();
        }
        let body = serde_json::json!({
            "csl": csl,
            "source_ref": source_ref,
            "idempotency_key": idempotency_key,
        });
        let response = self
            .request(endpoints::RIDLEY_INBOX, &[("id", library_id)])
            .json(&body)
            .send()
            .await;
        match response {
            Ok(response) if response.status().is_success() => {
                let payload: serde_json::Value =
                    match read_capped_api_json(response, API_JSON_BODY_LIMIT).await {
                        Ok(payload) => payload,
                        Err(error) => return format!("Failed to queue the Ridley save: {error}"),
                    };
                let status = payload["status"].as_str().unwrap_or("pending");
                let id = payload["id"].as_str().unwrap_or("");
                format!("Queued for Ridley ({status}) {id}")
            }
            Ok(response) if response.status() == reqwest::StatusCode::NOT_FOUND => {
                let body = response.text().await.unwrap_or_default();
                let code = serde_json::from_str::<serde_json::Value>(&body)
                    .ok()
                    .and_then(|value| {
                        value
                            .get("error")
                            .and_then(|error| error.as_str())
                            .map(str::to_string)
                    });
                if crate::http_error::save_inbox_unavailable(
                    reqwest::StatusCode::NOT_FOUND,
                    code.as_deref(),
                ) {
                    crate::ridley_library::SAVE_INBOX_UNAVAILABLE.to_string()
                } else {
                    "Failed to queue the Ridley save: Ridley library not found.".to_string()
                }
            }
            Ok(response) => prefixed_failure(response, "Failed to queue the Ridley save").await,
            Err(error) => format!(
                "Failed to queue the Ridley save: {}",
                policy::scrub_error(&error)
            ),
        }
    }

    #[tool(
        name = "export_collection",
        description = "Export a collection as BibTeX (format=bib, default) or CSL bibliography text (format=csl, or pass a CSL style id such as apa/ieee). An imported bibliography is exported from the source entry kept on this machine: the citation key, entry type, field-name case, spacing around '=', braces, name particles, LaTeX accents, and every source field are kept, and a resolver value does not replace them. enrich=true fills only a field the source left empty. Without a source entry, BibTeX is rendered here from Crossref or DataCite fields. An entry with no kept source, including one imported before source copies were kept, can lose a citation key, brace, or field; re-import the bibliography to keep the original. From the server record, proceedings get a booktitle, types and numbers follow the provider, a stored citation_key is kept, and a DOI is not repeated as a URL. Local overrides recorded by update_entry_metadata are applied first when this server keeps them (stdio, or HTTP with auth=none); local_overrides=false skips them, and an unreadable override file is skipped with a warning comment. software_entry=misc writes @misc with howpublished instead of @software for a provider software record. eid_as=pages or eid_as=note places an article number where styles that ignore eid, such as elsarticle-num, print it. Call this when the user wants the collection as a file or as formatted copy-out.",
        annotations(
            title = "Export collection bibliography",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn export_collection(
        &self,
        Parameters(args): Parameters<ExportCollectionArgs>,
    ) -> String {
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };

        match export_kind(&args.format, &args.style) {
            ExportKind::Bibtex => {
                let r = self
                    .send_read(|| self.request(endpoints::COLLECTION_GET, &[("id", &col_id)]))
                    .await;
                let collection: serde_json::Value = match r {
                    Ok(r) if r.status().is_success() => {
                        match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                            Ok(collection) => collection,
                            Err(error) => return format!("Failed to load collection: {error}"),
                        }
                    }
                    Ok(r) => return failure_text(r, "Failed to load collection").await,
                    Err(error) => {
                        return format!(
                            "Failed to load collection: {}",
                            policy::scrub_error(&error)
                        )
                    }
                };
                let entries = collection
                    .get("entries")
                    .and_then(|value| value.as_array())
                    .cloned()
                    .unwrap_or_default();
                if entries.is_empty() {
                    return "Collection is empty.".into();
                }
                let mut entries = entries;
                let mut warning = None;
                if args.local_overrides {
                    match self.load_overrides_for_export(&args.collection).await {
                        overrides::Loaded::Store(store) => {
                            store.apply_to_entries(&mut entries);
                            if let Some(note) = overrides::source_gap_note(&entries) {
                                warning = Some(match warning {
                                    Some(previous) => format!("{previous} {note}"),
                                    None => note,
                                });
                            }
                        }
                        overrides::Loaded::Skipped(note) => warning = note,
                    }
                }
                let mut options = BibOptions::from_args(&args.software_entry, &args.eid_as);
                options.enrich = args.enrich;
                let bib = self.render_collection_bib(&entries, options).await;
                match warning {
                    // A leading % line is a comment to BibTeX.
                    Some(warning) => format!("% {warning}\n{bib}"),
                    None => bib,
                }
            }
            ExportKind::Csl { style } => {
                let r = self
                    .send_read(|| self.request(endpoints::COLLECTION_GET, &[("id", &col_id)]))
                    .await;
                let collection: serde_json::Value = match r {
                    Ok(r) if r.status().is_success() => {
                        match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                            Ok(collection) => collection,
                            Err(error) => return format!("Failed to load collection: {error}"),
                        }
                    }
                    Ok(r) => return failure_text(r, "Failed to load collection").await,
                    Err(error) => {
                        return format!(
                            "Failed to load collection: {}",
                            policy::scrub_error(&error)
                        )
                    }
                };
                let entries: Vec<serde_json::Value> = collection
                    .get("entries")
                    .and_then(|v| v.as_array())
                    .map(|arr| arr.iter().map(collection_entry_metadata).collect())
                    .unwrap_or_default();
                if entries.is_empty() {
                    return "Collection is empty.".into();
                }
                match self
                    .format_entries_csl(&entries, &style, &args.locale)
                    .await
                {
                    Ok(text) => text,
                    Err(e) => e,
                }
            }
        }
    }

    #[tool(
        name = "search_collection",
        description = "Search within a collection by author name, title keywords, or journal. Returns matching entries with entry_id values for remove_from_collection (opaque id, or pass a bare DOI / doi:10.x/y alias). Call this to find an entry the user described in words rather than by DOI, and to obtain an entry_id before removing or reordering.",
        annotations(
            title = "Search collection",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn search_collection(
        &self,
        Parameters(args): Parameters<SearchCollectionArgs>,
    ) -> String {
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };

        let r = self
            .send_read(|| self.request(endpoints::COLLECTION_GET, &[("id", &col_id)]))
            .await;
        let collection: serde_json::Value = match r {
            Ok(r) if r.status().is_success() => {
                match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                    Ok(collection) => collection,
                    Err(error) => return format!("Failed to load collection: {error}"),
                }
            }
            Ok(r) => return failure_text(r, "Failed to load collection").await,
            Err(error) => {
                return format!("Failed to load collection: {}", policy::scrub_error(&error))
            }
        };

        let query_lower = args.query.to_lowercase();
        let entries = collection["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let matches: Vec<String> = entries
            .iter()
            .filter(|e| {
                let meta = &e["metadata"];
                let title = meta["title"].as_str().unwrap_or("").to_lowercase();
                let authors = meta["authors"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|p| p["family"].as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                            .to_lowercase()
                    })
                    .unwrap_or_default();
                let journal = meta["journal"].as_str().unwrap_or("").to_lowercase();
                let doi = entry_doi(e)
                    .map(|d| d.to_ascii_lowercase())
                    .unwrap_or_default();
                let entry_id = e["id"].as_str().unwrap_or("").to_ascii_lowercase();
                title.contains(&query_lower)
                    || authors.contains(&query_lower)
                    || journal.contains(&query_lower)
                    || doi.contains(&query_lower)
                    || entry_id.contains(&query_lower)
            })
            .map(format_collection_entry_line)
            .collect();

        if matches.is_empty() {
            format!(
                "No entries matching '{}' in collection '{}'.",
                args.query, args.collection
            )
        } else {
            format!(
                "{} matches in '{}':\n{}",
                matches.len(),
                args.collection,
                matches.join("\n")
            )
        }
    }

    /// Load collection entries and resolve `needle` to the canonical entry id for DELETE.
    /// Entry objects of one collection, as the API stores them.
    async fn fetch_collection_entries(
        &self,
        col_id: &str,
    ) -> Result<Vec<serde_json::Value>, String> {
        let r = self
            .send_read(|| self.request(endpoints::COLLECTION_GET, &[("id", col_id)]))
            .await;
        let collection: serde_json::Value = match r {
            Ok(r) if r.status().is_success() => read_capped_api_json(r, API_JSON_BODY_LIMIT)
                .await
                .map_err(|error| format!("Failed to load collection for entry lookup: {error}"))?,
            Ok(r) => {
                return Err(
                    prefixed_failure(r, "Failed to load collection for entry lookup").await,
                );
            }
            Err(e) => {
                return Err(format!(
                    "Failed to load collection for entry lookup: {}",
                    policy::scrub_error(&e)
                ))
            }
        };
        Ok(collection["entries"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    async fn resolve_collection_entry_id(
        &self,
        col_id: &str,
        needle: &str,
    ) -> Result<String, String> {
        let entries = self.fetch_collection_entries(col_id).await?;
        if let Some(id) = resolve_entry_id_in_collection(&entries, needle)? {
            return Ok(id);
        }
        // If it already looks like an opaque id (not a DOI alias), pass through for the API
        // to validate — avoids breaking callers that have a valid id not present in a stale
        // in-memory view. Still only pass through when we have zero entries to compare.
        if entries.is_empty() && !looks_like_doi_token(needle) {
            return Ok(needle.trim().to_string());
        }
        Err(format!(
            "Entry not found in collection for reference '{}'. Use search_collection to list entry_id values (or pass a bare DOI / doi:10.x/y).",
            needle.trim()
        ))
    }

    // --- Helper: resolve collection name to ID ---

    async fn resolve_collection_id(&self, name: &str) -> Result<String, String> {
        match self.lookup_collection_id(name).await {
            Ok(Some(id)) => Ok(id),
            Ok(None) => Err(format!("Collection '{name}' not found.")),
            Err(e) => Err(e),
        }
    }

    /// Internal lookup that distinguishes "collection does not exist" (`Ok(None)`)
    /// from a genuine API failure (`Err`). `resolve_or_create_collection` relies on
    /// this so it only falls through to CREATE when the target is genuinely absent,
    /// instead of masking auth / 5xx / network errors with a second failed POST.
    async fn lookup_collection_id(&self, name: &str) -> Result<Option<String>, String> {
        let cols: Vec<serde_json::Value> =
            match crate::resolve_helpers::send_idempotent_with_retry(|| {
                self.request(endpoints::COLLECTIONS_LIST, &[])
            })
            .await
            {
                Ok(r) if r.status().is_success() => read_capped_api_json(r, API_JSON_BODY_LIMIT)
                    .await
                    .map_err(|error| format!("Failed to list collections: {error}"))?,
                Ok(r) if r.status().as_u16() == 401 => {
                    return Err(inbound_auth::auth_required_text().into());
                }
                Ok(r) => {
                    return Err(prefixed_failure(r, "Failed to list collections").await);
                }
                Err(e) => {
                    return Err(format!(
                        "Failed to list collections: {}",
                        policy::scrub_error(&e)
                    ))
                }
            };
        Ok(cols
            .iter()
            .find(|c| c["name"].as_str() == Some(name))
            .and_then(|c| c["id"].as_str())
            .map(|s| s.to_string()))
    }

    async fn resolve_or_create_collection(&self, name: &str) -> Result<String, String> {
        // Only fall through to CREATE when the collection is genuinely missing.
        // Auth / 5xx / transport errors propagate as-is so callers see the real
        // cause instead of a downstream "Failed to create collection" that
        // hides a list-collections auth failure.
        if let Some(id) = self.lookup_collection_id(name).await? {
            return Ok(id);
        }

        let r = self
            .request(endpoints::COLLECTIONS_CREATE, &[])
            .json(&serde_json::json!({"name": name}))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let c: serde_json::Value = read_capped_api_json(r, API_JSON_BODY_LIMIT)
                    .await
                    .map_err(|error| format!("Failed to create collection '{name}': {error}"))?;
                c["id"].as_str().map(|s| s.to_string()).ok_or_else(|| {
                    format!(
                        "Collection '{}' was created but the API response did not include an id.",
                        name
                    )
                })
            }
            Ok(r) => Err(classify_collection_create_failure(r, name).await),
            Err(e) => Err(format!(
                "Failed to create collection '{}': {}",
                name,
                policy::scrub_error(&e)
            )),
        }
    }

    async fn match_text(&self, query: &str, use_live_queries: bool) -> Result<TextMatch, String> {
        self.match_text_with_incomplete(query, use_live_queries)
            .await
            .map(|(matched, _)| matched)
    }

    async fn match_text_with_incomplete(
        &self,
        query: &str,
        use_live_queries: bool,
    ) -> Result<(TextMatch, bool), String> {
        let compact = crate::collection_entries::compact_tool_doi(query);
        if crate::collection_entries::doi_shaped(&compact) {
            let q = match crate::collection_entries::accepted_doi(query) {
                Ok(doi) => doi,
                Err(error) => return Err(error),
            };
            let r = lookup_doi_with_retry(&self.http, &self.api_base, &q).await;
            return match r {
                Ok(r) if r.status().is_success() => read_capped_api_json(r, API_JSON_BODY_LIMIT)
                    .await
                    .map(|record| (TextMatch::Named(record), false))
                    .map_err(|error| format!("ERROR {q} : {error}")),
                Ok(r) if r.status().as_u16() == 404 => Ok((TextMatch::Missing, false)),
                Ok(r) => Err(classify_lookup_doi_failure(r, &q).await),
                Err(error) => Err(format!("ERROR {q} : {}", policy::scrub_error(&error))),
            };
        }

        let q = query.trim();
        let mut failures = Vec::new();
        let resolve = crate::resolve_helpers::send_idempotent_with_retry(|| {
            self.request(endpoints::RESOLVE, &[])
                .json(&resolve_text_body(q, use_live_queries))
        })
        .await;
        let payload = match resolve {
            Ok(r) if r.status().is_success() => {
                match read_capped_api_json::<serde_json::Value>(r, API_JSON_BODY_LIMIT).await {
                    Ok(payload) => payload,
                    Err(error) => {
                        failures.push(format!("Resolve failed: {error}"));
                        serde_json::Value::Null
                    }
                }
            }
            Ok(r) if r.status().as_u16() == 404 => serde_json::Value::Null,
            Ok(r) => {
                failures.push(failure_text(r, "Resolve failed").await);
                serde_json::Value::Null
            }
            Err(error) => {
                failures.push(format!("Resolve failed: {}", policy::scrub_error(&error)));
                serde_json::Value::Null
            }
        };
        let incomplete = payload_is_incomplete(&payload);
        let ranked = match self.ranking(q).await {
            Ok(rows) => rows,
            Err(error) => {
                failures.push(error);
                Vec::new()
            }
        };

        match named_record::choose(q, &payload, &ranked) {
            TextMatch::Named(record) => {
                if let Some(answer) = resolve_payload_metadata(&payload) {
                    if answer != record && !resolver_answer_agrees_with_ranking(&answer, &ranked) {
                        eprintln!("{}", resolver_disagreement_note(q, &answer));
                    }
                }
                Ok((TextMatch::Named(record), incomplete))
            }
            other if failures.is_empty() => Ok((other, incomplete)),
            _ => Err(severe_lookup_message(&failures).unwrap_or_else(|| failures.join("\n"))),
        }
    }

    async fn ranking(&self, citation: &str) -> Result<Vec<serde_json::Value>, String> {
        let response = crate::resolve_helpers::send_idempotent_with_retry(|| {
            self.request(endpoints::REVERSE, &[])
                .json(&serde_json::json!({ "text": citation }))
        })
        .await;
        match response {
            Ok(r) if r.status().is_success() => read_capped_api_json(r, API_JSON_BODY_LIMIT)
                .await
                .map_err(|error| format!("Reverse failed: {error}")),
            Ok(r) if r.status().as_u16() == 404 => Ok(Vec::new()),
            Ok(r) => Err(failure_text(r, "Reverse failed").await),
            Err(error) => Err(format!("Reverse failed: {}", policy::scrub_error(&error))),
        }
    }

    async fn resolve_query_to_metadata(
        &self,
        query: &str,
        use_live_queries: bool,
    ) -> Result<Option<serde_json::Value>, String> {
        match self
            .match_text_with_incomplete(query, use_live_queries)
            .await?
        {
            (TextMatch::Named(record), _) => Ok(Some(record)),
            (TextMatch::Closest(record), true) => Err(format!(
                "{} ({INCOMPLETE_RETRY_HINT})",
                named_record::not_named(query, &record)
            )),
            (TextMatch::Closest(record), false) => Err(named_record::not_named(query, &record)),
            (TextMatch::Missing, true) => Err(format!(
                "Could not resolve: {} ({INCOMPLETE_RETRY_HINT})",
                excerpt(query)
            )),
            (TextMatch::Missing, false) => Ok(None),
        }
    }

    async fn resolve_batch_item(
        &self,
        position: usize,
        citation: &str,
        use_live_queries: bool,
        missing: &str,
    ) -> Result<BatchItem, String> {
        match self
            .match_text_with_incomplete(citation, use_live_queries)
            .await
        {
            Ok((TextMatch::Named(record), incomplete)) => {
                let mut notes = Vec::new();
                if let Some(doubt) = record_doubt(citation, &record) {
                    notes.push(doubt);
                }
                if incomplete {
                    notes.push(INCOMPLETE_RETRY_HINT.to_string());
                }
                Ok(BatchItem {
                    record,
                    doubt: (!notes.is_empty())
                        .then(|| format!("[{position}] {}", notes.join("; "))),
                })
            }
            Ok((TextMatch::Closest(record), true)) => Err(format!(
                "[{position}] {} ({INCOMPLETE_RETRY_HINT})",
                named_record::not_named(citation, &record)
            )),
            Ok((TextMatch::Closest(record), false)) => Err(format!(
                "[{position}] {}",
                named_record::not_named(citation, &record)
            )),
            Ok((TextMatch::Missing, true)) => Err(format!(
                "[{position}] {missing}: {} ({INCOMPLETE_RETRY_HINT})",
                excerpt(citation)
            )),
            Ok((TextMatch::Missing, false)) => {
                Err(format!("[{position}] {missing}: {}", excerpt(citation)))
            }
            Err(error) => Err(format!("[{position}] {error}")),
        }
    }

    async fn metadata_for_query(
        &self,
        query: &str,
        use_live_queries: bool,
    ) -> Result<serde_json::Value, String> {
        match self
            .resolve_query_to_metadata(query, use_live_queries)
            .await?
        {
            Some(metadata) => Ok(metadata),
            None => Err(format!("Could not resolve: {query}")),
        }
    }

    async fn plaintext_citation_units(&self, text: &str) -> Vec<String> {
        let r = self
            .send_read(|| {
                self.request(endpoints::PARSE_CITATIONS, &[])
                    .json(&serde_json::json!({ "text": text }))
            })
            .await;
        let from_api = match r {
            Ok(resp) if resp.status().is_success() => {
                match read_capped_api_json::<serde_json::Value>(resp, API_JSON_BODY_LIMIT).await {
                    Ok(body) => citation_units_from_parse_payload(&body),
                    Err(_) => Vec::new(),
                }
            }
            _ => Vec::new(),
        };
        if from_api.is_empty() {
            split_plaintext_citations(text)
        } else {
            from_api
        }
    }

    async fn resolve_plaintext_entries(&self, units: &[BatchLookupItem]) -> BatchOutcome {
        let futs: Vec<_> = units
            .iter()
            .map(|item| {
                let server = self.clone();
                let query = item.text.clone();
                let position = item.index + 1;
                async move {
                    server
                        .resolve_batch_item(position, &query, false, "Could not resolve")
                        .await
                }
            })
            .collect();
        let resolved: Vec<_> = stream::iter(futs)
            .buffered(read_only_concurrency())
            .collect()
            .await;
        BatchOutcome::of(resolved)
    }

    async fn format_entries_csl(
        &self,
        entries: &[serde_json::Value],
        style: &str,
        locale: &str,
    ) -> Result<String, String> {
        let fmt = self
            .send_read(|| {
                self.request(endpoints::FORMAT, &[])
                    .json(&serde_json::json!({
                        "entries": &wire_entries(entries),
                        "style": style,
                        "locale": locale,
                    }))
            })
            .await;
        match fmt {
            Ok(r) if r.status().is_success() => {
                let result: serde_json::Value = read_capped_api_json(r, API_JSON_BODY_LIMIT)
                    .await
                    .map_err(|error| format!("Format failed: {error}"))?;
                let plain = result["plain"].as_str().unwrap_or("").trim();
                if !plain.is_empty() {
                    return Ok(plain.to_string());
                }
                if let Some(fe) = result["entries"].as_array() {
                    let lines: Vec<String> = fe
                        .iter()
                        .map(|entry| entry["bib_plain"].as_str().unwrap_or("").trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !lines.is_empty() {
                        return Ok(lines.join("\n"));
                    }
                }
                Err("Format returned no bibliography text.".into())
            }
            Ok(r) => Err(failure_text(r, "Format failed").await),
            Err(e) => Err(format!("Format failed: {}", policy::scrub_error(&e))),
        }
    }

    async fn import_plaintext(
        &self,
        collection: Option<&str>,
        content: &str,
        style: Option<&str>,
        locale: &str,
    ) -> String {
        let units = self.plaintext_citation_units(content).await;
        if units.is_empty() {
            return "No citations found in text.".into();
        }
        let has_key = inbound_auth::has_api_key();
        let quota = self.fetch_me_quota().await;
        let pf = plan_metered_batch(
            &units,
            &HashSet::new(),
            &HashMap::new(),
            quota.as_ref(),
            has_key,
        );
        if let Some(msg) = pf.refuse_message {
            return msg;
        }
        let BatchOutcome {
            entries,
            doubts,
            errors,
        } = self.resolve_plaintext_entries(&pf.need_lookup).await;
        if entries.is_empty() {
            return format!("No citations resolved.\n{}", errors.join("\n"));
        }
        let bib = match render_bibtex_entries(&entries) {
            Ok(bib) => bib,
            Err(error) => return error.to_string(),
        };
        let mut out = format!(
            "Resolved {} of {} citations.\n\n{bib}",
            entries.len(),
            units.len()
        );
        if let Some(style) = style.map(str::trim).filter(|s| !s.is_empty()) {
            match self.format_entries_csl(&entries, style, locale).await {
                Ok(csl) => {
                    out.push_str("\nCSL text:\n");
                    out.push_str(&csl);
                }
                Err(e) => {
                    out.push_str(&format!(
                        "\nCSL format skipped: {}",
                        policy::scrub_error(&e)
                    ));
                }
            }
        }
        if let Some(name) = collection {
            if let Some(msg) = block_mutate() {
                return format!("{msg}\n\n{out}");
            }
            let col_id = match self.resolve_or_create_collection(name).await {
                Ok(id) => id,
                Err(e) => return format!("{}\n\n{out}", policy::scrub_error(&e)),
            };
            let r = self
                .send_read(|| {
                    self.request(endpoints::COLLECTION_ENTRIES_BATCH, &[("id", &col_id)])
                        .json(&serde_json::json!({ "entries": &wire_entries(&entries) }))
                })
                .await;
            let saved = match r {
                Ok(r) if r.status().is_success() => {
                    match read_capped_api_json::<serde_json::Value>(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => {
                            let added = data["added"].as_u64().unwrap_or(0);
                            let dupes = data["duplicates_skipped"].as_u64().unwrap_or(0);
                            format!(
                                "Imported into '{name}': {added} added, {dupes} duplicates skipped"
                            )
                        }
                        Err(error) => format!("Import failed: {error}"),
                    }
                }
                Ok(r) if r.status().as_u16() == 401 => inbound_auth::auth_required_text().into(),
                Ok(r) => failure_text(r, "Import failed").await,
                Err(e) => format!("Import failed: {}", policy::scrub_error(&e)),
            };
            out = format!("{saved}\n\n{out}");
        }
        if !doubts.is_empty() {
            out.push_str(&format!("\n\nCheck:\n{}", doubts.join("\n")));
        }
        if !errors.is_empty() {
            out.push_str(&format!("\n\nUnresolved:\n{}", errors.join("\n")));
        }
        out
    }

    // --- Phase 1: High-value new tools ---

    #[tool(
        name = "health_check",
        description = "Check if the OokCite API is reachable and healthy. Returns service status and cache statistics. Call this when another tool fails with a network or server error, to tell an outage apart from a bad request; use doctor instead when authentication or configuration is what looks wrong.",
        annotations(
            title = "API health check",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn health_check(
        &self,
        #[allow(unused)] Parameters(_args): Parameters<HealthCheckArgs>,
    ) -> String {
        let r = self
            .send_read(|| self.request(endpoints::HEALTH, &[]))
            .await;
        match r {
            Ok(resp) if resp.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(resp, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => {
                            return format!("API unhealthy: {error}\n\n{}", setup_help_block());
                        }
                    };
                let status = data["status"].as_str().unwrap_or("unknown");
                let version = data["version"].as_str().unwrap_or("unknown");
                let mut out = format!("Status: {status}\nVersion: {version}");
                if let Some(cache) = data.get("cache") {
                    let hits = cache["hits"].as_u64().unwrap_or(0);
                    let misses = cache["misses"].as_u64().unwrap_or(0);
                    out.push_str(&format!("\nCache: {hits} hits, {misses} misses"));
                }
                // /api/health can read ok while the collection store is
                // refusing. A signed-in probe says so. Anonymous health
                // stays the process check it already was.
                if inbound_auth::has_api_key() {
                    match self
                        .send_read(|| self.request(endpoints::COLLECTIONS_LIST, &[]))
                        .await
                    {
                        Ok(collections) if collections.status().is_success() => {
                            out.push_str("\nCollections: reachable");
                        }
                        Ok(collections) if collections.status().as_u16() == 401 => {
                            out.push_str(&format!(
                                "\nCollections: closed. {}",
                                refused_key_notice()
                            ));
                        }
                        Ok(collections) => {
                            let status = collections.status();
                            out.push_str(&format!("\nCollections: HTTP {status}"));
                        }
                        Err(error) => {
                            out.push_str(&format!(
                                "\nCollections: unreachable ({})",
                                policy::scrub_error(&error)
                            ));
                        }
                    }
                }
                out
            }
            Ok(resp) => format!(
                "API unhealthy: HTTP {}\n\n{}",
                resp.status(),
                setup_help_block()
            ),
            Err(e) => format!(
                "API unreachable: {}\n\n{}",
                policy::scrub_error(&e),
                setup_help_block()
            ),
        }
    }

    #[tool(
        name = "doctor",
        description = "Diagnose ookcite-mcp readiness: MCP version, mutate/read-only policy, redacted API key presence, API health, and /me plan when a key is set. Use when setup is unclear or tools fail. Never returns the full API key.",
        annotations(
            title = "ookcite doctor",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn doctor(
        &self,
        #[allow(unused)] Parameters(_args): Parameters<HealthCheckArgs>,
    ) -> String {
        self.doctor_report().await
    }

    #[tool(
        name = "import_bibliography",
        description = "Import bibliography content. Accepts BibTeX, RIS, or a pasted plaintext citation list (format=plaintext or auto). A small plaintext paste (within the anonymous batch cap) returns .bib with no API key and no collection. Passing collection still saves resolved entries when a key is set. BibTeX/RIS file import into a collection requires a key. A BibTeX import on a single-user server (stdio, or HTTP with auth=none) keeps each source entry locally so export_collection can print it unchanged. A shared bearer or OAuth server does not keep that copy. Prefer this over adding entries one at a time.",
        annotations(
            title = "Import bibliography",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn import_bibliography(
        &self,
        Parameters(mut args): Parameters<ImportBibliographyArgs>,
    ) -> String {
        // Left in, a byte order mark hides the first tag from whoever reads the upload.
        if let Some(text) = args.content.strip_prefix('\u{feff}') {
            args.content = text.to_string();
        }
        let kind = detect_bibliography_kind(&args.content, &args.format);
        let collection = optional_collection_name(&args.collection);
        if kind == BibliographyKind::Plaintext {
            return self
                .import_plaintext(
                    collection,
                    &args.content,
                    args.style.as_deref(),
                    &args.locale,
                )
                .await;
        }
        let Some(collection) = collection else {
            return "Collection name required for BibTeX/RIS import. Omit collection only for a small plaintext paste (returns .bib, no API key).".into();
        };
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_or_create_collection(collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };

        let filename = if kind == BibliographyKind::Ris {
            "import.ris"
        } else {
            "import.bib"
        };
        let source_text = (kind == BibliographyKind::Bibtex).then(|| args.content.clone());
        let part = match reqwest::multipart::Part::text(args.content)
            .file_name(filename.to_string())
            .mime_str("text/plain")
        {
            Ok(p) => p,
            Err(_) => return "Failed to construct upload.".into(),
        };
        let form = reqwest::multipart::Form::new().part("file", part);

        let r = self
            .request(endpoints::COLLECTION_IMPORT, &[("id", &col_id)])
            .multipart(form)
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Import failed: {error}"),
                    };
                let added = data["added"].as_u64().unwrap_or(0);
                let dupes = data["duplicates_skipped"].as_u64().unwrap_or(0);
                let message = format!(
                    "Imported into '{collection}': {added} added, {dupes} duplicates skipped"
                );
                if let Some(text) = source_text {
                    self.keep_import_source(collection, &col_id, &text, message)
                        .await
                } else {
                    message
                }
            }
            Ok(r) if r.status().as_u16() == 401 => inbound_auth::auth_required_text().into(),
            Ok(r) => failure_text(r, "Import failed").await,
            Err(e) => format!("Import failed: {}", policy::scrub_error(&e)),
        }
    }

    /// Keep the imported BibTeX on a single-user server so export can print it.
    fn append_kept_sources(
        message: &mut String,
        recorded: &overrides::RecordedSources,
        offered: usize,
    ) {
        message.push_str(&format!(
            " Kept {} source entries for export.",
            recorded.kept
        ));
        if recorded.kept != offered {
            let missed = offered.saturating_sub(recorded.kept);
            message.push_str(&format!(" {missed} imported entries were not stored."));
        }
        for conflict in &recorded.conflicts {
            message.push(' ');
            message.push_str(conflict);
        }
    }

    async fn keep_import_source(
        &self,
        collection: &str,
        col_id: &str,
        content: &str,
        mut message: String,
    ) -> String {
        match &self.overrides {
            overrides::OverrideStore::Disabled => {
                message.push(' ');
                message.push_str(overrides::SHARED_EXPORT_LOSS);
                message
            }
            overrides::OverrideStore::Unavailable => {
                message.push(' ');
                message.push_str(overrides::UNAVAILABLE_MESSAGE);
                message.push_str(" Source entries were not kept.");
                message
            }
            overrides::OverrideStore::Enabled(_) => {
                let parsed = match crate::bib_audit::parse_bibtex_raw(content) {
                    Ok(entries) => entries,
                    Err(error) => {
                        message.push_str(&format!(" Source entries were not kept: {error}."));
                        return message;
                    }
                };
                if parsed.is_empty() {
                    return message;
                }
                let server = match self.fetch_collection_entries(col_id).await {
                    Ok(entries) => entries,
                    Err(error) => {
                        message.push_str(&format!(" Source entries were not kept: {error}."));
                        return message;
                    }
                };
                let paired = match crate::bib_source::pair_with_server(content, &server) {
                    Ok(pairs) => pairs,
                    Err(error) => {
                        message.push_str(&format!(" Source entries were not kept: {error}."));
                        return message;
                    }
                };
                let offered = paired.len();
                match self.record_override_sources(collection, paired).await {
                    Ok(recorded) => {
                        Self::append_kept_sources(&mut message, &recorded, offered);
                        message
                    }
                    Err(error) => {
                        message.push_str(&format!(" Source entries were not kept: {error}."));
                        message
                    }
                }
            }
        }
    }

    #[tool(
        name = "check_duplicates",
        description = "Check if a citation already exists in a collection. Resolves the query first, then checks for duplicates. Returns entry_id for matches. Call this before add_to_collection when the user may have saved the work already, and to obtain an entry_id for an entry you only know by citation text.",
        annotations(
            title = "Check collection duplicates",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn check_duplicates(&self, Parameters(args): Parameters<CheckDuplicatesArgs>) -> String {
        if let Err(error) = crate::collection_entries::screen_shaped_doi(&args.query) {
            return error;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };

        let metadata = match self
            .metadata_for_query(&args.query, args.use_live_queries)
            .await
        {
            Ok(metadata) => metadata,
            Err(error) => return error,
        };

        let r = self
            .send_read(|| {
                self.request(endpoints::COLLECTION_CHECK_DUPLICATES, &[("id", &col_id)])
                    .json(&serde_json::json!({ "metadata": &metadata }))
            })
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let matches: Vec<serde_json::Value> =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(matches) => matches,
                        Err(error) => return format!("Duplicate check failed: {error}"),
                    };
                if matches.is_empty() {
                    "No duplicates found.".into()
                } else {
                    let mut out = vec![format!("{} potential duplicate(s):", matches.len())];
                    for m in &matches {
                        let match_type = m["match_type"].as_str().unwrap_or("?");
                        let similarity = m["similarity"].as_f64().unwrap_or(0.0);
                        let entry_id = m["entry_id"].as_str().unwrap_or("?");
                        out.push(format!(
                            "- {match_type} ({similarity:.0}%) entry_id: {entry_id}"
                        ));
                    }
                    out.join("\n")
                }
            }
            Ok(r) => failure_text(r, "Duplicate check failed").await,
            Err(error) => format!("Duplicate check failed: {}", policy::scrub_error(&error)),
        }
    }

    #[tool(
        name = "batch_add_to_collection",
        description = "Add multiple citations to a collection at once. Each query can be a DOI or free-text search. Creates the collection if it doesn't exist, but batch collection workflows may require a paid plan or additional collection capacity. Free-text uses the local corpus by default; set use_live_queries=true to allow live upstream provider calls. A free-text query whose closest record is another work is not added: it is listed under Unresolved with that record. Prefer over N× add_to_collection.",
        annotations(
            title = "Batch add to collection",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn batch_add_to_collection(&self, Parameters(args): Parameters<BatchAddArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        if let Err(error) =
            crate::collection_entries::screen_shaped_dois(args.queries.iter().map(String::as_str))
        {
            return error;
        }
        let col_id = match self.resolve_or_create_collection(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };

        // Resolve all queries in parallel (up to 10 concurrent)
        let use_live_queries = args.use_live_queries;
        let futs: Vec<_> = args
            .queries
            .iter()
            .enumerate()
            .map(|(i, query)| {
                let server = self.clone();
                let query = query.clone();
                async move {
                    server
                        .resolve_batch_item(
                            i + 1,
                            query.trim(),
                            use_live_queries,
                            "Could not resolve",
                        )
                        .await
                }
            })
            .collect();
        // Entries land in the collection in this order, and
        // `reorder_collection` exists as a tool because that order is
        // user-visible. `buffered` keeps the order the user gave.
        let resolved: Vec<_> = stream::iter(futs)
            .buffered(MUTATE_BATCH_CONCURRENCY)
            .collect()
            .await;

        let BatchOutcome {
            entries,
            doubts,
            errors,
        } = BatchOutcome::of(resolved);

        if entries.is_empty() {
            return format!("No citations resolved.\n{}", errors.join("\n"));
        }

        // Safe to repeat. The collection store skips an item whose DOI,
        // ISBN, or title-author-year identity is already stored, and each
        // save replaces the whole collection object, so a second POST of
        // this body does not insert that reference again.
        let r = crate::resolve_helpers::send_idempotent_with_retry(|| {
            self.request(endpoints::COLLECTION_ENTRIES_BATCH, &[("id", &col_id)])
                .json(&serde_json::json!({ "entries": &wire_entries(&entries) }))
        })
        .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Batch add failed: {error}"),
                    };
                let added = data["added"].as_u64().unwrap_or(0);
                let dupes = data["duplicates_skipped"].as_u64().unwrap_or(0);
                let mut out = format!(
                    "Added {added} to '{}', {dupes} duplicates skipped",
                    args.collection
                );
                out.push_str(&batch_add_shortfall_line(
                    entries.len(),
                    added,
                    dupes,
                    data["dropped"].as_u64(),
                ));
                if !doubts.is_empty() {
                    out.push_str(&format!("\n\nCheck:\n{}", doubts.join("\n")));
                }
                if !errors.is_empty() {
                    out.push_str(&format!("\n\nUnresolved:\n{}", errors.join("\n")));
                }
                out
            }
            Ok(r) => prefixed_failure(r, "Batch add failed").await,
            Err(e) => format!("Batch add failed: {}", policy::scrub_error(&e)),
        }
    }

    // --- Phase 2: Collection management ---

    #[tool(
        name = "delete_collection",
        description = "Delete a citation collection and every entry in it. This is irreversible and there is no undo. Call this only on an explicit request to delete a collection, and confirm which collection is meant first; to remove a single entry use remove_from_collection instead.",
        annotations(
            title = "Delete collection",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false
        )
    )]
    async fn delete_collection(
        &self,
        Parameters(args): Parameters<DeleteCollectionArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let r = self
            .request(endpoints::COLLECTION_DELETE, &[("id", &col_id)])
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() || r.status().as_u16() == 204 => {
                format!("Deleted collection '{}'.", args.collection)
            }
            Ok(r) => prefixed_failure(r, "Failed to delete collection").await,
            Err(e) => format!("Failed to delete collection: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "update_collection",
        description = "Update a collection's name, description, or default citation style. Call this to rename a collection or change the style its entries format in by default; it does not add, remove, or reorder entries.",
        annotations(
            title = "Update collection metadata",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn update_collection(
        &self,
        Parameters(args): Parameters<UpdateCollectionArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let mut body = serde_json::Map::new();
        if let Some(name) = &args.name {
            body.insert("name".into(), serde_json::json!(name));
        }
        if let Some(desc) = &args.description {
            body.insert("description".into(), serde_json::json!(desc));
        }
        if let Some(style) = &args.default_style {
            body.insert("default_style".into(), serde_json::json!(style));
        }
        if body.is_empty() {
            return "Nothing to update. Provide name, description, or default_style.".into();
        }
        let r = self
            .request(endpoints::COLLECTION_UPDATE, &[("id", &col_id)])
            .json(&serde_json::Value::Object(body))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                format!("Updated collection '{}'.", args.collection)
            }
            Ok(r) => prefixed_failure(r, "Failed to update collection").await,
            Err(e) => format!("Failed to update collection: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "remove_from_collection",
        description = "Remove a specific entry from a collection. Pass entry_id from search_collection, or a bare DOI / doi:10.x/y alias (resolved locally before the API call). Call this to drop one entry while keeping the collection; this changes the collection permanently, so confirm which entry is meant.",
        annotations(
            title = "Remove collection entry",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false
        )
    )]
    async fn remove_from_collection(
        &self,
        Parameters(args): Parameters<RemoveFromCollectionArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let resolved_eid = match self
            .resolve_collection_entry_id(&col_id, &args.entry_id)
            .await
        {
            Ok(id) => id,
            Err(e) => return e,
        };
        let r = self
            .request(
                endpoints::COLLECTION_ENTRY_REMOVE,
                &[("id", &col_id), ("eid", &resolved_eid)],
            )
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                if r.status().as_u16() == 204 {
                    return format!("Removed entry {resolved_eid} from '{}'.", args.collection);
                }
                let removed: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(removed) => removed,
                        Err(error) => return format!("Failed to remove entry: {error}"),
                    };
                let entry_id = removed["id"].as_str().unwrap_or(&resolved_eid);
                let title = removed["metadata"]["title"].as_str().unwrap_or("");
                if title.is_empty() {
                    format!("Removed entry {entry_id} from '{}'.", args.collection)
                } else {
                    format!(
                        "Removed entry {entry_id} from '{}': {title}",
                        args.collection
                    )
                }
            }
            Ok(r) => prefixed_failure(r, "Failed to remove entry").await,
            Err(e) => format!("Failed to remove entry: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "update_tags",
        description = "Set tags on a collection. Replaces all existing tags rather than adding to them, so include every tag the collection should keep. Call this when the user wants to label or re-label a collection.",
        annotations(
            title = "Update collection tags",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn update_tags(&self, Parameters(args): Parameters<UpdateTagsArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let r = self
            .request(endpoints::COLLECTION_TAGS, &[("id", &col_id)])
            .json(&serde_json::json!({"tags": args.tags}))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() || r.status().as_u16() == 204 => {
                format!("Updated tags on '{}'.", args.collection)
            }
            Ok(r) => prefixed_failure(r, "Failed to update tags").await,
            Err(e) => format!("Failed to update tags: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "reorder_collection",
        description = "Reorder entries in a collection. Provide the entry IDs in the desired order. Call this when the user wants a specific bibliography order; get the current entry IDs from search_collection first.",
        annotations(
            title = "Reorder collection entries",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn reorder_collection(
        &self,
        Parameters(args): Parameters<ReorderCollectionArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let r = self
            .request(endpoints::COLLECTION_REORDER, &[("id", &col_id)])
            .json(&serde_json::json!({"entry_ids": args.entry_ids}))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() || r.status().as_u16() == 204 => {
                format!("Reordered entries in '{}'.", args.collection)
            }
            Ok(r) => prefixed_failure(r, "Failed to reorder collection").await,
            Err(e) => format!("Failed to reorder collection: {}", policy::scrub_error(&e)),
        }
    }

    // --- Phase 3: Sharing and bulk ops ---

    #[tool(
        name = "share_collection",
        description = "Create a shareable link for a collection. Anyone with the link can view it, so treat it as public. Call this when the user asks to share a collection or send it to someone.",
        annotations(
            title = "Share collection",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn share_collection(&self, Parameters(args): Parameters<ShareCollectionArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let r = self
            .request(endpoints::COLLECTION_SHARE, &[("id", &col_id)])
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Failed to share collection: {error}"),
                    };
                let share_url = data["url"].as_str().unwrap_or("?");
                format!("Shared '{}': {share_url}", args.collection)
            }
            Ok(r) => prefixed_failure(r, "Failed to share collection").await,
            Err(e) => format!("Failed to share collection: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "unshare_collection",
        description = "Revoke the shareable link for a collection. Existing links stop working immediately and cannot be restored -- a new share creates a different link. Call this when the user wants to stop sharing.",
        annotations(
            title = "Unshare collection",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = true
        )
    )]
    async fn unshare_collection(
        &self,
        Parameters(args): Parameters<UnshareCollectionArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let r = self
            .request(endpoints::COLLECTION_UNSHARE, &[("id", &col_id)])
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() || r.status().as_u16() == 204 => {
                format!("Unshared '{}'.", args.collection)
            }
            Ok(r) => prefixed_failure(r, "Failed to unshare collection").await,
            Err(e) => format!("Failed to unshare collection: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "merge_collections",
        description = "Merge multiple collections into one. All entries are combined and duplicates are skipped. Requires an academic or business plan. Call this to consolidate collections; the source collections are not deleted for you.",
        annotations(
            title = "Merge collections",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn merge_collections(
        &self,
        Parameters(args): Parameters<MergeCollectionsArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        if args.collections.len() < 2 {
            return "Need at least 2 collection names to merge.".into();
        }
        // Resolve all collections to full objects
        let cols: Vec<serde_json::Value> =
            match crate::resolve_helpers::send_idempotent_with_retry(|| {
                self.request(endpoints::COLLECTIONS_LIST, &[])
            })
            .await
            {
                Ok(r) if r.status().is_success() => {
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(cols) => cols,
                        Err(error) => return format!("Failed to list collections: {error}"),
                    }
                }
                Ok(r) => return prefixed_failure(r, "Failed to list collections").await,
                Err(e) => {
                    return format!("Failed to list collections: {}", policy::scrub_error(&e))
                }
            };

        let mut resolved = Vec::new();
        for name in &args.collections {
            let Some(col) = cols.iter().find(|c| c["name"].as_str() == Some(name)) else {
                return format!("Collection '{name}' not found.");
            };
            // Fetch full collection with entries
            let id = col["id"].as_str().unwrap_or("");
            let r = self
                .send_read(|| self.request(endpoints::COLLECTION_GET, &[("id", id)]))
                .await;
            match r {
                Ok(r) if r.status().is_success() => {
                    let full: serde_json::Value =
                        match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                            Ok(full) => full,
                            Err(error) => {
                                return format!("Failed to load collection '{name}': {error}");
                            }
                        };
                    resolved.push(full);
                }
                Ok(r) => {
                    return format!(
                        "Failed to load collection '{name}': {}",
                        failure_text(r, "request failed").await
                    );
                }
                Err(e) => {
                    return format!(
                        "Failed to load collection '{name}': {}",
                        policy::scrub_error(&e)
                    )
                }
            }
        }

        let r = self
            .request(endpoints::COLLECTIONS_MERGE, &[])
            .json(&serde_json::json!({"collections": resolved}))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Merge failed: {error}"),
                    };
                let merged = data["merged"].as_u64().unwrap_or(0);
                let created = data["created"].as_u64().unwrap_or(0);
                let dupes = data["duplicates_skipped"].as_u64().unwrap_or(0);
                format!("Merged: {merged} entries, {created} new, {dupes} duplicates skipped")
            }
            Ok(r) => prefixed_failure(r, "Merge failed").await,
            Err(e) => format!("Merge failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "batch_move_entries",
        description = "Move entries from one collection to another. Requires an academic or business plan. Call this to reorganize entries between existing collections in a single call rather than removing and re-adding them.",
        annotations(
            title = "Batch move entries",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = false
        )
    )]
    async fn batch_move_entries(&self, Parameters(args): Parameters<BatchMoveArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let source_id = match self.resolve_collection_id(&args.source).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let target_id = match self.resolve_collection_id(&args.target).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let r = self
            .request(endpoints::COLLECTIONS_BATCH_MOVE, &[])
            .json(&serde_json::json!({
                "source_id": source_id,
                "target_id": target_id,
                "entry_ids": args.entry_ids
            }))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Batch move failed: {error}"),
                    };
                let moved = data["moved"].as_u64().unwrap_or(0);
                format!(
                    "Moved {moved} entries from '{}' to '{}'.",
                    args.source, args.target
                )
            }
            Ok(r) => prefixed_failure(r, "Batch move failed").await,
            Err(e) => format!("Batch move failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "view_shared",
        description = "View a shared collection using its share token. Call this when the user supplies a share link or token for a collection they do not own; it needs no API key and does not add anything to the user's own collections.",
        annotations(
            title = "View shared collection",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn view_shared(&self, Parameters(args): Parameters<ViewSharedArgs>) -> String {
        let r = self
            .send_read(|| self.request(endpoints::SHARED_GET, &[("token", &args.share_token)]))
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let col: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(col) => col,
                        Err(error) => return format!("Failed to load shared collection: {error}"),
                    };
                let name = col["name"].as_str().unwrap_or("?");
                let entries = col["entries"].as_array().map(|a| a.len()).unwrap_or(0);
                let mut out = vec![format!("Shared collection: {name} ({entries} entries)")];
                if let Some(arr) = col["entries"].as_array() {
                    for e in arr.iter().take(20) {
                        let meta = &e["metadata"];
                        let title = meta["title"].as_str().unwrap_or("?");
                        let authors = meta["authors"]
                            .as_array()
                            .map(|a| {
                                a.iter()
                                    .filter_map(|p| p["family"].as_str())
                                    .collect::<Vec<_>>()
                                    .join(", ")
                            })
                            .unwrap_or_default();
                        let year = meta["date"]["year"]
                            .as_i64()
                            .map(|y| format!(" ({y})"))
                            .unwrap_or_default();
                        out.push(format!("- {authors}{year}: {title}"));
                    }
                    if entries > 20 {
                        out.push(format!("... and {} more", entries - 20));
                    }
                }
                out.join("\n")
            }
            Ok(r) if r.status().as_u16() == 404 => {
                "Shared collection not found or link expired.".into()
            }
            Ok(r) => failure_text(r, "Failed to load shared collection").await,
            Err(e) => format!(
                "Failed to load shared collection: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    // --- Utility tools ---

    #[tool(
        name = "generate_citation_keys",
        description = "Generate Better BibTeX-style citation keys (e.g. 'goswami2026') for a list of DOIs. Requires an academic or business plan. Call this when the user needs stable \\cite keys for a LaTeX document and wants them to match the Better BibTeX convention.",
        annotations(
            title = "Generate citation keys",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn generate_citation_keys(
        &self,
        Parameters(args): Parameters<GenerateCitationKeysArgs>,
    ) -> String {
        let entries = match self.resolve_dois_with_preflight(&args.dois).await {
            Ok(e) => e,
            Err(msg) => return msg,
        };

        if entries.is_empty() {
            return "Could not resolve any DOIs.".into();
        }

        let r = self
            .send_read(|| {
                self.request(endpoints::CITATION_KEYS, &[])
                    .json(&serde_json::json!({"entries": &wire_entries(&entries)}))
            })
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Citation key generation failed: {error}"),
                    };
                let keys = data["keys"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|k| k.as_str())
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                if keys.is_empty() {
                    "No keys generated.".into()
                } else {
                    keys
                }
            }
            Ok(r) => failure_text(r, "Citation key generation failed").await,
            Err(e) => format!(
                "Citation key generation failed: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "expand_journal",
        description = "Expand a journal abbreviation to its full name (e.g. 'JACS' -> 'Journal of the American Chemical Society'). 16,000+ journals supported. Requires an academic or business plan. Call this when a citation carries an abbreviated journal title and the target style requires the full name.",
        annotations(
            title = "Expand journal abbreviation",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn expand_journal(&self, Parameters(args): Parameters<ExpandJournalArgs>) -> String {
        let r = self
            .send_read(|| {
                self.request(endpoints::JOURNAL_EXPAND, &[])
                    .json(&serde_json::json!({"abbreviation": &args.abbreviation}))
            })
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Journal expansion failed: {error}"),
                    };
                let found = data["found"].as_bool().unwrap_or(false);
                if found {
                    let full = data["full_name"].as_str().unwrap_or("?");
                    format!("{} -> {full}", args.abbreviation)
                } else {
                    format!("No expansion found for '{}'", args.abbreviation)
                }
            }
            Ok(r) => failure_text(r, "Journal expansion failed").await,
            Err(e) => format!("Journal expansion failed: {}", policy::scrub_error(&e)),
        }
    }

    // --- Quota, styles, and batch resolve ---

    #[tool(
        name = "usage",
        description = "Report the plan in effect and how much of the lookup quota is left. Call this when the user asks how many lookups they have remaining, or before a large batch to check whether it will fit under the daily cap. Returns the plan name, whether the request authenticated, and daily remaining/limit, plus the monthly allowance on plans that carry one.",
        annotations(
            title = "Show plan and quota usage",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn usage(&self, Parameters(_args): Parameters<UsageArgs>) -> String {
        match self
            .send_read(|| self.request(endpoints::ME_USAGE, &[]))
            .await
        {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Failed to read usage: {error}"),
                    };
                let mut report = format_usage_report(&data);
                if inbound_auth::has_api_key() && is_anonymous_answer(&data) {
                    report.push('\n');
                    report.push_str(&refused_key_notice());
                }
                report
            }
            Ok(r) => failure_text(r, "Failed to read usage").await,
            Err(e) => format!("Failed to read usage: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "list_styles",
        description = "List the CSL citation styles this server carries, one page at a time. Call this when the user wants to browse or enumerate what is available rather than find a style they can already name -- search_styles answers a named style faster. Returns style ID, title, and category per entry; page through the full list with offset and limit.",
        annotations(
            title = "List CSL styles",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn list_styles(&self, Parameters(args): Parameters<ListStylesArgs>) -> String {
        let offset = args.offset.to_string();
        let limit = args.limit.to_string();
        let r = self
            .send_read(|| {
                self.request(endpoints::STYLES_LIST, &[])
                    .query(&[("offset", offset.as_str()), ("limit", limit.as_str())])
            })
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let styles: Vec<serde_json::Value> =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(styles) => styles,
                        Err(error) => return format!("Failed to list styles: {error}"),
                    };
                if styles.is_empty() {
                    return format!("No styles at offset {offset}.");
                }
                let mut out = Vec::with_capacity(styles.len() + 1);
                for s in &styles {
                    let id = s["id"].as_str().unwrap_or("?");
                    let title = s["title"].as_str().unwrap_or("?");
                    let category = s["category"].as_str().unwrap_or("Unknown");
                    out.push(format!("ID: {id} | Title: {title} | Category: {category}"));
                }
                out.push(format!(
                    "({} styles from offset {offset}; next page: offset={})",
                    styles.len(),
                    args.offset as u64 + styles.len() as u64
                ));
                out.join("\n")
            }
            Ok(r) => failure_text(r, "Failed to list styles").await,
            Err(e) => format!("Failed to list styles: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "batch_resolve",
        description = "First call for a block of free-text citation strings when you want to know what each one matched without formatting it. Returns, per input, the resolved DOI (when found), the matched title, and the confidence. Always prefer this over N parallel reverse_lookup calls, and over asking Crossref directly: it queries OokCite's ranker once per input, then enriches confident hits from the OokCite/Crossref/DataCite record. batch_format resolves and also renders each in a CSL style. Every input resolves independently so one failure does not abort the rest; the synchronous endpoint accepts at most 50 inputs per call.",
        annotations(
            title = "Batch resolve citations",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn batch_resolve(&self, Parameters(args): Parameters<BatchResolveArgs>) -> String {
        if let Err(error) =
            crate::collection_entries::screen_shaped_dois(args.citations.iter().map(String::as_str))
        {
            return error;
        }
        if args.citations.is_empty() {
            return "No citations supplied.".into();
        }
        if args.citations.len() > SYNC_BATCH_RESOLVE_LIMIT {
            return format!(
                "REFUSED: {} citations exceeds the {SYNC_BATCH_RESOLVE_LIMIT}-input limit for a synchronous batch. Split the list and call again.",
                args.citations.len()
            );
        }
        let body = batch_resolve_request_body(&args.citations, args.use_live_queries);
        let r = self
            .send_read(|| self.request(endpoints::RESOLVE_BATCH, &[]).json(&body))
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let payload: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(payload) => payload,
                        Err(error) => return format!("Batch resolve failed: {error}"),
                    };
                format_batch_resolve_results(&args.citations, &payload).join("\n")
            }
            Ok(r) => failure_text(r, "Batch resolve failed").await,
            Err(e) => format!("Batch resolve failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "normalize_bibliography",
        description = "Re-render a BibTeX or RIS bibliography as canonical BibTeX with consistent keys and field order. Requires an academic or business plan. Call this when the user has a messy .bib or .ris file they want cleaned up as text, without saving anything -- import_bibliography is the tool that puts the entries into a collection. Returns the parsed entry count and the rewritten content; nothing is stored server-side.",
        annotations(
            title = "Normalize bibliography",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn normalize_bibliography(
        &self,
        Parameters(args): Parameters<NormalizeBibliographyArgs>,
    ) -> String {
        let r = self
            .send_read(|| {
                self.request(endpoints::BIBLIOGRAPHY_NORMALIZE, &[])
                    .json(&serde_json::json!({
                        "content": &args.content,
                        "format": &args.format,
                    }))
            })
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Normalization failed: {error}"),
                    };
                let count = data["count"].as_u64().unwrap_or(0);
                let content = data["content"].as_str().unwrap_or("");
                format!("Normalized {count} entries.\n\n{content}")
            }
            Ok(r) => failure_text(r, "Normalization failed").await,
            Err(e) => format!("Normalization failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "enhanced_search",
        description = "Search the OokCite corpus for a topic, an author's output, or works that match a date, a container, or a DOI prefix, and optionally aggregate the hits by author, category, or citation statistics. Call this before falling back to Crossref or OpenAlex for a related-work watch: created_after and published_after answer \"what is new since T?\" from the local index, container and doi_prefix narrow to a venue or publisher, and sort=date lists the newest first. Pass q=\"*\" when only the filters matter. Returns scored matches plus whichever facets were requested; the facets summarise the whole result set, not just the page returned. When the local index does not yet know a recent paper, the result is a smaller list, not a lie; follow up with a provider resolve for a DOI the user knows is newer than the corpus watermark.",
        annotations(
            title = "Enhanced corpus search",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn enhanced_search(&self, Parameters(args): Parameters<EnhancedSearchArgs>) -> String {
        if args.q.trim().is_empty() {
            return "No query supplied.".into();
        }
        // The filters are forwarded unchanged to the corpus service. A
        // malformed date or a DOI prefix that is not a prefix would be
        // rejected upstream, but the error message would come back as
        // a 400 with no context. Check them here so the caller sees
        // why the call was refused before any metered search is made.
        if let Some(message) = validate_enhanced_date("created_after", &args.created_after) {
            return message;
        }
        if let Some(message) = validate_enhanced_date("published_after", &args.published_after) {
            return message;
        }
        if let Some(message) = validate_doi_prefix(&args.doi_prefix) {
            return message;
        }
        let limit = args.limit.to_string();
        let offset = args.offset.to_string();
        let mut query: Vec<(&str, String)> =
            vec![("q", args.q.clone()), ("limit", limit), ("offset", offset)];
        for (name, on) in [
            ("include_authors", args.include_authors),
            ("include_categories", args.include_categories),
            ("include_citation_stats", args.include_citation_stats),
        ] {
            if on {
                query.push((name, "true".into()));
            }
        }
        let push_filter =
            |query: &mut Vec<(&str, String)>, name: &'static str, value: &Option<String>| {
                if let Some(value) = value
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                {
                    query.push((name, value.to_string()));
                }
            };
        push_filter(&mut query, "created_after", &args.created_after);
        push_filter(&mut query, "published_after", &args.published_after);
        push_filter(&mut query, "container", &args.container);
        if let Some(prefix) = args
            .doi_prefix
            .as_deref()
            .map(str::trim)
            .map(|s| s.trim_end_matches('/'))
            .filter(|value| !value.is_empty())
        {
            query.push(("doi_prefix", prefix.to_string()));
        }
        match args
            .sort
            .as_deref()
            .map(str::trim)
            .map(str::to_ascii_lowercase)
        {
            Some(ref value) if value == "date" => query.push(("sort", "date".into())),
            Some(ref value) if value == "relevance" || value.is_empty() => {}
            Some(other) => {
                return format!(
                    "CLIENT ERROR: sort must be \"relevance\" or \"date\", not {other:?}."
                );
            }
            None => {}
        }
        let r = self
            .request(endpoints::SEARCH_ENHANCED, &[])
            .query(&query)
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Enhanced search failed: {error}"),
                    };
                format_enhanced_search(&data)
            }
            Ok(r) if r.status().as_u16() == 401 => {
                let base = failure_text(r, "Enhanced search failed").await;
                format!(
                    "{base} Rotate OOKCITE_API_KEY (or unset the revoked key to use anonymous search) and run `doctor`."
                )
            }
            Ok(r) => failure_text(r, "Enhanced search failed").await,
            Err(e) => format!("Enhanced search failed: {}", policy::scrub_error(&e)),
        }
    }

    // --- ORCID ---

    #[tool(
        name = "orcid_search",
        description = "Find ORCID author profiles by name, affiliation, or ORCID ID. Call this when the user names a researcher and you need their ORCID ID before filtering reverse_lookup by orcid, or when two authors share a surname and you need to tell them apart. Returns ranked profiles with ORCID ID, name, affiliations, work count, and a few of their DOIs; the server answers 503 when the ORCID index is not configured.",
        annotations(
            title = "Search ORCID authors",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn orcid_search(&self, Parameters(args): Parameters<OrcidSearchArgs>) -> String {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(author) = args
            .author
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query.push(("author", author.to_string()));
        }
        if let Some(aff) = args
            .affiliation
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query.push(("affiliation", aff.to_string()));
        }
        if let Some(orcid) = args
            .orcid
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            query.push(("orcid", orcid.to_string()));
        }
        if query.is_empty() {
            return "Provide at least one of author, affiliation, or orcid.".into();
        }
        if let Some(limit) = args.limit {
            query.push(("limit", limit.to_string()));
        }
        let r = self
            .request(endpoints::ORCID_SEARCH, &[])
            .query(&query)
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("ORCID search failed: {error}"),
                    };
                let hits = data["hits"].as_array().cloned().unwrap_or_default();
                if hits.is_empty() {
                    return "No ORCID profiles matched.".into();
                }
                hits.iter()
                    .map(format_orcid_hit)
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            Ok(r) if r.status().as_u16() == 503 => {
                "ORCID author index is not configured on this server.".into()
            }
            Ok(r) => failure_text(r, "ORCID search failed").await,
            Err(e) => format!("ORCID search failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "orcid_profile",
        description = "Fetch one ORCID author profile by its ORCID ID. Call this when the user supplies an ORCID ID directly and wants to know whose it is or what that person has published. Returns the name, affiliations, work count, and a sample of DOIs for that ID, or reports that no profile exists for it.",
        annotations(
            title = "Get ORCID profile",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn orcid_profile(&self, Parameters(args): Parameters<OrcidProfileArgs>) -> String {
        let orcid_id = args.orcid_id.trim();
        if orcid_id.is_empty() {
            return "No ORCID ID supplied.".into();
        }
        let r = self
            .request(endpoints::ORCID_PROFILE, &[("orcid_id", orcid_id)])
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let hit: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(hit) => hit,
                        Err(error) => return format!("ORCID profile lookup failed: {error}"),
                    };
                format_orcid_hit(&hit)
            }
            Ok(r) if r.status().as_u16() == 404 => {
                format!("No ORCID profile found for {orcid_id}.")
            }
            Ok(r) if r.status().as_u16() == 503 => {
                "ORCID author index is not configured on this server.".into()
            }
            Ok(r) => failure_text(r, "ORCID profile lookup failed").await,
            Err(e) => format!("ORCID profile lookup failed: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "ingest_orcid",
        description = "Pull an ORCID profile's publication list into the server's local search index. Call this when a researcher's papers are missing from reverse_lookup or enhanced_search and the user wants them findable there. Returns counts of works fetched, ingested, enriched, and skipped, plus any per-work errors; works already indexed are skipped rather than duplicated, and nothing is added to the user's collections.",
        annotations(
            title = "Ingest ORCID publications",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn ingest_orcid(&self, Parameters(args): Parameters<IngestOrcidArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let orcid = args.orcid.trim();
        if orcid.is_empty() {
            return "No ORCID ID supplied.".into();
        }
        let r = self
            .request(endpoints::INGEST_ORCID, &[])
            .json(&serde_json::json!({
                "orcid": orcid,
                "enrich_via_crossref": args.enrich_via_crossref,
            }))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("ORCID ingest failed: {error}"),
                    };
                let count = |key: &str| data[key].as_u64().unwrap_or(0);
                let mut out = vec![format!(
                    "Ingested {orcid}: {} fetched, {} indexed, {} enriched, {} skipped.",
                    count("works_fetched"),
                    count("works_ingested"),
                    count("works_enriched"),
                    count("works_skipped")
                )];
                if let Some(errors) = data["errors"].as_array().filter(|e| !e.is_empty()) {
                    out.push(format!("{} errors:", errors.len()));
                    for e in errors.iter().take(10) {
                        out.push(format!("- {}", e.as_str().unwrap_or("?")));
                    }
                }
                out.join("\n")
            }
            Ok(r) if r.status().as_u16() == 503 => {
                "The index that receives ingested works is not available on this server.".into()
            }
            Ok(r) => failure_text(r, "ORCID ingest failed").await,
            Err(e) => format!("ORCID ingest failed: {}", policy::scrub_error(&e)),
        }
    }

    // --- Entry-level collection edits ---

    #[tool(
        name = "update_entry_metadata",
        description = "Correct the stored metadata of one collection entry: title, authors, editor, journal, year, volume, issue, pages, publisher, DOI, URL, version, eid, booktitle, entry_type, institution, chapter, number, howpublished, note, or citation_key. An empty string deletes that field. clear lists further field names to remove; a cleared field, year included, is also left out of the export even when Crossref or DataCite supplies it. When this server runs on the caller's machine (stdio, or HTTP with auth=none), every edit is also kept in a local override file for the collection, which export_collection applies, so a field the server does not store still reaches the BibTeX; local_only=true skips the server update. A shared HTTP server with sign-in keeps no local overrides and refuses local_only. A braced author such as \"{IEEE Computer Society}\" is stored as one organisation. Call this when a DOI resolved to the wrong record, or came back with fields missing, and the user wants the saved entry fixed rather than removed and re-added. Fields left unset keep their current values, and the entry's tags, note, and position in the collection are preserved.",
        annotations(
            title = "Edit collection entry metadata",
            read_only_hint = false,
            destructive_hint = false,
            idempotent_hint = true
        )
    )]
    async fn update_entry_metadata(
        &self,
        Parameters(mut args): Parameters<UpdateEntryMetadataArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        if let Some(doi) = args.doi.clone() {
            if !doi.trim().is_empty() {
                match crate::collection_entries::accepted_doi(&doi) {
                    Ok(doi) => args.doi = Some(doi),
                    Err(error) => return error,
                }
            }
        }
        if !entry_metadata_overrides_present(&args) {
            return "Nothing to update. Provide at least one field to set or clear.".into();
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let entries = match self.fetch_collection_entries(&col_id).await {
            Ok(e) => e,
            Err(e) => return e,
        };
        let eid = match resolve_entry_id_in_collection(&entries, &args.entry_id) {
            Ok(Some(eid)) => eid,
            Ok(None) => {
                return format!(
                    "Entry not found in collection for reference '{}'. Use search_collection to list entry_id values (or pass a bare DOI / doi:10.x/y).",
                    args.entry_id.trim()
                );
            }
            Err(error) => return error,
        };
        let Some(current) = entry_metadata_by_id(&entries, &eid) else {
            return format!("Entry {eid} has no stored metadata to edit.");
        };
        let metadata = apply_entry_metadata_overrides(current, &args);
        let local_only = args.local_only;
        let collection = args.collection.clone();
        let local = self.record_local_override(args, &eid, current).await;
        if local_only {
            return match local {
                LocalOverride::Saved(saved) => {
                    format!("{saved} The server record was not changed.")
                }
                LocalOverride::Off => format!(
                    "local_only was not applied. {} The server record was not changed.",
                    overrides::DISABLED_MESSAGE
                ),
                LocalOverride::Failed(error) => {
                    format!("{error} The server record was not changed.")
                }
            };
        }
        let local_note = match &local {
            LocalOverride::Saved(saved) => format!(" {saved}"),
            LocalOverride::Off => String::new(),
            LocalOverride::Failed(error) => format!(" {error}"),
        };
        let r = self
            .request(
                endpoints::COLLECTION_ENTRY_METADATA,
                &[("id", &col_id), ("eid", &eid)],
            )
            .json(&serde_json::json!({ "metadata": metadata }))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let entry: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(entry) => entry,
                        Err(error) => {
                            return format!("Failed to update entry metadata: {error}{local_note}");
                        }
                    };
                let title = entry["metadata"]["title"]
                    .as_str()
                    .or_else(|| metadata["title"].as_str())
                    .unwrap_or("");
                if title.is_empty() {
                    format!("Updated entry {eid} in '{collection}'.{local_note}")
                } else {
                    format!("Updated entry {eid} in '{collection}': {title}{local_note}")
                }
            }
            Ok(r) => {
                let failure = prefixed_failure(r, "Failed to update entry metadata").await;
                format!("{failure}{local_note}")
            }
            Err(e) => format!(
                "Failed to update entry metadata: {}{local_note}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "merge_entries",
        description = "Merge two entries of the same collection into one, keeping the entry named by keep_entry_id. Call this when check_duplicates or search_collection shows the same paper saved twice and the user wants a single record. The absorbed entry is deleted permanently -- its non-empty fields fill gaps in the keeper, tags are unioned and notes concatenated -- so confirm which entry should survive before calling.",
        annotations(
            title = "Merge collection entries",
            read_only_hint = false,
            destructive_hint = true,
            idempotent_hint = false
        )
    )]
    async fn merge_entries(&self, Parameters(args): Parameters<MergeEntriesArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let col_id = match self.resolve_collection_id(&args.collection).await {
            Ok(id) => id,
            Err(e) => return e,
        };
        let keep = match self
            .resolve_collection_entry_id(&col_id, &args.keep_entry_id)
            .await
        {
            Ok(id) => id,
            Err(e) => return e,
        };
        let absorb = match self
            .resolve_collection_entry_id(&col_id, &args.absorb_entry_id)
            .await
        {
            Ok(id) => id,
            Err(e) => return e,
        };
        if keep == absorb {
            return format!(
                "keep_entry_id and absorb_entry_id both resolve to {keep}; nothing to merge."
            );
        }
        let r = self
            .request(
                endpoints::COLLECTION_ENTRY_MERGE,
                &[("id", &col_id), ("eid", &keep)],
            )
            .json(&serde_json::json!({ "absorb_id": absorb }))
            .send()
            .await;
        match r {
            Ok(r) if r.status().is_success() => {
                let entry: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(entry) => entry,
                        Err(error) => return format!("Failed to merge entries: {error}"),
                    };
                let title = entry["metadata"]["title"].as_str().unwrap_or("");
                if title.is_empty() {
                    format!("Merged {absorb} into {keep} in '{}'.", args.collection)
                } else {
                    format!(
                        "Merged {absorb} into {keep} in '{}': {title}",
                        args.collection
                    )
                }
            }
            Ok(r) => prefixed_failure(r, "Failed to merge entries").await,
            Err(e) => format!("Failed to merge entries: {}", policy::scrub_error(&e)),
        }
    }

    // --- Scoped API key balance & shared lab workspaces (Lab plan) ---

    #[tool(
        name = "key_status",
        description = "Inspect the active OOKCITE_API_KEY's scope (full, read_only, lookup_only, collections_write), optional workspace pin, per-key daily cap balance, and shared account daily/monthly quota. Useful for checking whether a lab member's scoped key hit its own cap before touching shared lab quota.",
        annotations(
            title = "Inspect API key scope and daily cap balance",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn key_status(&self, Parameters(_args): Parameters<KeyStatusArgs>) -> String {
        match self
            .send_read(|| self.request(endpoints::API_KEY_BALANCE, &[]))
            .await
        {
            Ok(r) if r.status().is_success() => {
                let body: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(body) => body,
                        Err(error) => return format!("Failed to inspect API key balance: {error}"),
                    };
                let data = body.get("data").unwrap_or(&body);
                let label = data["label"].as_str().unwrap_or("?");
                let tier = if data["is_free_tier"].as_bool().unwrap_or(false) {
                    "free"
                } else {
                    "paid"
                };
                let key_id = data["key_id"].as_str().unwrap_or("legacy");
                let scope = data["scope"].as_str().unwrap_or("full");
                let workspace_id = data["workspace_id"].as_str().unwrap_or("(unpinned)");
                let mut lines = vec![
                    format!("Account: {label} (tier: {tier})"),
                    format!("Key: {key_id} | Scope: {scope} | Workspace pin: {workspace_id}"),
                ];
                if let Some(cap) = data["daily_cap"].as_u64().filter(|&v| v > 0) {
                    match data["daily_cap_remaining"].as_u64() {
                        Some(rem) => {
                            let used = cap.saturating_sub(rem);
                            lines.push(format!(
                                "Per-key daily cap: {used}/{cap} used ({rem} remaining)"
                            ));
                        }
                        None => lines.push(format!("Per-key daily cap: {cap}/day")),
                    }
                } else {
                    lines.push("Per-key daily cap: unlimited (bounded by account quota)".into());
                }
                match (
                    data["limit"].as_u64(),
                    data["limit_remaining"].as_u64(),
                    data["limit_reset"].as_str(),
                ) {
                    (Some(limit), Some(rem), Some(reset)) => {
                        let used = data["usage"]
                            .as_u64()
                            .unwrap_or_else(|| limit.saturating_sub(rem));
                        lines.push(format!(
                            "Account {reset} allowance: {used}/{limit} used ({rem} remaining)"
                        ));
                    }
                    (Some(limit), Some(rem), None) => {
                        let used = data["usage"]
                            .as_u64()
                            .unwrap_or_else(|| limit.saturating_sub(rem));
                        lines.push(format!(
                            "Account allowance: {used}/{limit} used ({rem} remaining)"
                        ));
                    }
                    (None, _, _) => {
                        lines.push("Account allowance: unmetered".into());
                    }
                    (Some(limit), None, reset) => {
                        let used = data["usage"].as_u64().unwrap_or(0);
                        let period = reset.unwrap_or("quota");
                        lines.push(format!("Account {period} allowance: {used}/{limit} used"));
                    }
                }
                let usage_daily = data["usage_daily"].as_u64().unwrap_or(0);
                let usage_monthly = data["usage_monthly"].as_u64().unwrap_or(0);
                lines.push(format!(
                    "Account usage: {usage_daily} today, {usage_monthly} this month"
                ));
                if let Some(wallet) = data["wallet_calls"].as_u64() {
                    lines.push(format!("Wallet calls: {wallet}"));
                }
                lines.join("\n")
            }
            Ok(r) if r.status().as_u16() == 401 => inbound_auth::auth_required_text().into(),
            Ok(r) => failure_text(r, "Failed to inspect API key balance").await,
            Err(e) => format!(
                "Failed to inspect API key balance: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "list_workspaces",
        description = "List all shared lab workspaces the authenticated user belongs to, along with their role (owner, admin, editor, viewer) and seat usage. Requires OOKCITE_API_KEY.",
        annotations(
            title = "List shared lab workspaces",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn list_workspaces(&self, Parameters(_args): Parameters<ListWorkspacesArgs>) -> String {
        match self
            .send_read(|| self.request(endpoints::WORKSPACES_LIST, &[]))
            .await
        {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => return format!("Failed to list workspaces: {error}"),
                    };
                let list = data
                    .as_array()
                    .or_else(|| data["workspaces"].as_array())
                    .cloned()
                    .unwrap_or_default();
                if list.is_empty() {
                    return "No shared lab workspaces yet. Owners on the Lab plan can create one with create_workspace.".into();
                }
                let mut lines = Vec::with_capacity(list.len());
                for ws in list {
                    let id = ws["id"].as_str().unwrap_or("?");
                    let name = ws["name"].as_str().unwrap_or("?");
                    let role = ws["my_role"]
                        .as_str()
                        .or_else(|| ws["role"].as_str())
                        .unwrap_or("?");
                    let seats = ws["member_count"].as_u64().unwrap_or(0);
                    let limit = ws["seat_limit"].as_u64().unwrap_or(0);
                    lines.push(format!(
                        "{name} (id: {id}, role: {role}, seats: {seats}/{limit})"
                    ));
                }
                lines.join("\n")
            }
            Ok(r) if r.status().as_u16() == 401 => inbound_auth::auth_required_text().into(),
            Ok(r) => failure_text(r, "Failed to list workspaces").await,
            Err(e) => format!("Failed to list workspaces: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "get_workspace",
        description = "Inspect a shared lab workspace, including its owner, seat usage/limit, and member roster with roles (owner, admin, editor, viewer). Falls back to OOKCITE_WORKSPACE_ID when workspace_id is omitted. Requires OOKCITE_API_KEY.",
        annotations(
            title = "Get shared lab workspace details",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn get_workspace(&self, Parameters(args): Parameters<GetWorkspaceArgs>) -> String {
        let wid = match resolve_workspace_id(args.workspace_id.as_deref(), !self.shared_http) {
            Ok(wid) => wid,
            Err(msg) => return msg,
        };
        match self
            .send_read(|| self.request(endpoints::WORKSPACE_GET, &[("wid", wid.as_str())]))
            .await
        {
            Ok(r) if r.status().is_success() => {
                let ws: serde_json::Value = match read_capped_api_json(r, API_JSON_BODY_LIMIT).await
                {
                    Ok(ws) => ws,
                    Err(error) => return format!("Failed to inspect workspace: {error}"),
                };
                let id = ws["id"].as_str().unwrap_or(&wid);
                let name = ws["name"].as_str().unwrap_or("?");
                let owner = ws["owner"].as_str().unwrap_or("?");
                let limit = ws["seat_limit"].as_u64().unwrap_or(0);
                let members = ws["members"].as_array().cloned().unwrap_or_default();
                let mut lines = vec![format!(
                    "{name} (id: {id}, owner: {owner}, seats: {}/{limit})",
                    members.len()
                )];
                if let Some(desc) = ws["description"].as_str().filter(|s| !s.is_empty()) {
                    lines.push(format!("Description: {desc}"));
                }
                if !members.is_empty() {
                    lines.push("Members:".into());
                    for m in &members {
                        let u = m["username"].as_str().unwrap_or("?");
                        let role = m["role"].as_str().unwrap_or("?");
                        lines.push(format!("- {u} ({role})"));
                    }
                }
                lines.join("\n")
            }
            Ok(r) if r.status().as_u16() == 401 => inbound_auth::auth_required_text().into(),
            Ok(r) => failure_text(r, "Failed to inspect workspace").await,
            Err(e) => format!("Failed to inspect workspace: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "create_workspace",
        description = "Create a new shared lab workspace with isolated collections and role-based access control. Requires an active Lab plan subscription and OOKCITE_API_KEY.",
        annotations(
            title = "Create a shared lab workspace",
            read_only_hint = false,
            destructive_hint = false
        )
    )]
    async fn create_workspace(&self, Parameters(args): Parameters<CreateWorkspaceArgs>) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let body = serde_json::json!({
            "name": args.name,
            "description": args.description,
        });
        match self
            .request(endpoints::WORKSPACES_CREATE, &[])
            .json(&body)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let ws: serde_json::Value = match read_capped_api_json(r, API_JSON_BODY_LIMIT).await
                {
                    Ok(ws) => ws,
                    Err(error) => return format!("Failed to create workspace: {error}"),
                };
                let id = ws["id"].as_str().unwrap_or("?");
                let name = ws["name"].as_str().unwrap_or(&args.name);
                let seats = ws["seat_limit"].as_u64().unwrap_or(5);
                format!(
                    "Created shared workspace '{name}' (id: {id}, seat_limit: {seats}). Invite members with invite_workspace_member or pin keys to workspace_id={id}."
                )
            }
            Ok(r) => prefixed_failure(r, "Failed to create workspace").await,
            Err(e) => format!("Failed to create workspace: {}", policy::scrub_error(&e)),
        }
    }

    #[tool(
        name = "invite_workspace_member",
        description = "Generate a signed invite token (default 7 days) for a lab member to join a shared workspace with a specific role (viewer, editor, or admin). Requires owner or admin role in the workspace.",
        annotations(
            title = "Invite a member to a workspace",
            read_only_hint = false,
            destructive_hint = false
        )
    )]
    async fn invite_workspace_member(
        &self,
        Parameters(args): Parameters<InviteWorkspaceMemberArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let wid = match resolve_workspace_id(args.workspace_id.as_deref(), !self.shared_http) {
            Ok(wid) => wid,
            Err(msg) => return msg,
        };
        let mut body = serde_json::json!({
            "role": args.role,
        });
        if let Some(ref invitee) = args.invitee {
            body["invitee"] = serde_json::json!(invitee);
        }
        if let Some(hours) = args.expires_in_hours {
            body["expires_in_hours"] = serde_json::json!(hours);
        }
        match self
            .request(
                endpoints::WORKSPACE_INVITES_CREATE,
                &[("wid", wid.as_str())],
            )
            .json(&body)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let inv: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(inv) => inv,
                        Err(error) => return format!("Failed to create workspace invite: {error}"),
                    };
                let token = inv["token"].as_str().unwrap_or("?");
                let role = inv["role"].as_str().unwrap_or(&args.role);
                let url = inv["invite_url"].as_str().unwrap_or("");
                let mut msg =
                    format!("Workspace invite created for {wid} (role: {role}).\nToken: {token}");
                if !url.is_empty() {
                    msg.push_str(&format!("\nInvite URL: {url}"));
                }
                msg.push_str(
                    "\nThe recipient joins by calling accept_workspace_invite \
                     with their own OOKCITE_API_KEY.",
                );
                msg
            }
            Ok(r) => prefixed_failure(r, "Failed to create workspace invite").await,
            Err(e) => format!(
                "Failed to create workspace invite: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "accept_workspace_invite",
        description = "Join a shared lab workspace by redeeming a signed invite token issued by a workspace owner or admin. Requires OOKCITE_API_KEY.",
        annotations(
            title = "Accept a workspace invite",
            read_only_hint = false,
            destructive_hint = false
        )
    )]
    async fn accept_workspace_invite(
        &self,
        Parameters(args): Parameters<AcceptWorkspaceInviteArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let token = match validate_path_segment("token", &args.token) {
            Ok(token) => token,
            Err(msg) => return msg,
        };
        match self
            .request(endpoints::WORKSPACE_INVITE_ACCEPT, &[("token", token)])
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let res: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(res) => res,
                        Err(error) => return format!("Failed to accept workspace invite: {error}"),
                    };
                let wid = res["id"]
                    .as_str()
                    .or_else(|| res["workspace_id"].as_str())
                    .unwrap_or("?");
                let name = res["name"]
                    .as_str()
                    .or_else(|| res["workspace_name"].as_str())
                    .unwrap_or("?");
                let seats = res["members"]
                    .as_array()
                    .map(|m| m.len() as u64)
                    .unwrap_or(0);
                let limit = res["seat_limit"].as_u64().unwrap_or(0);
                if limit > 0 {
                    format!("Joined workspace '{name}' ({wid}; seats: {seats}/{limit}).")
                } else {
                    format!("Joined workspace '{name}' ({wid}).")
                }
            }
            Ok(r) => prefixed_failure(r, "Failed to accept workspace invite").await,
            Err(e) => format!(
                "Failed to accept workspace invite: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "update_workspace_member_role",
        description = "Change a member's role (viewer, editor, or admin) in a shared lab workspace. Requires owner or admin permissions.",
        annotations(
            title = "Update workspace member role",
            read_only_hint = false,
            destructive_hint = false
        )
    )]
    async fn update_workspace_member_role(
        &self,
        Parameters(args): Parameters<WorkspaceMemberRoleArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let wid = match resolve_workspace_id(args.workspace_id.as_deref(), !self.shared_http) {
            Ok(wid) => wid,
            Err(msg) => return msg,
        };
        let username = match validate_path_segment("username", &args.username) {
            Ok(username) => username,
            Err(msg) => return msg,
        };
        let body = serde_json::json!({ "role": args.role });
        match self
            .request(
                endpoints::WORKSPACE_MEMBER_ROLE,
                &[("wid", wid.as_str()), ("username", username)],
            )
            .json(&body)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                format!(
                    "Updated {username} to role '{}' in workspace {wid}.",
                    args.role
                )
            }
            Ok(r) => prefixed_failure(r, "Failed to update workspace member role").await,
            Err(e) => format!(
                "Failed to update workspace member role: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "remove_workspace_member",
        description = "Remove a member from a shared lab workspace (or leave the workspace yourself). Requires owner/admin role to remove another member.",
        annotations(
            title = "Remove workspace member",
            read_only_hint = false,
            destructive_hint = true
        )
    )]
    async fn remove_workspace_member(
        &self,
        Parameters(args): Parameters<RemoveWorkspaceMemberArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let wid = match resolve_workspace_id(args.workspace_id.as_deref(), !self.shared_http) {
            Ok(wid) => wid,
            Err(msg) => return msg,
        };
        let username = match validate_path_segment("username", &args.username) {
            Ok(username) => username,
            Err(msg) => return msg,
        };
        match self
            .request(
                endpoints::WORKSPACE_MEMBER_REMOVE,
                &[("wid", wid.as_str()), ("username", username)],
            )
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                format!("Removed {username} from workspace {wid}.")
            }
            Ok(r) => prefixed_failure(r, "Failed to remove workspace member").await,
            Err(e) => format!(
                "Failed to remove workspace member: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "list_workspace_collections",
        description = "List citation collections inside a shared lab workspace. Falls back to OOKCITE_WORKSPACE_ID when workspace_id is omitted. Requires OOKCITE_API_KEY and at least viewer role.",
        annotations(
            title = "List shared workspace collections",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn list_workspace_collections(
        &self,
        Parameters(args): Parameters<WorkspaceCollectionsArgs>,
    ) -> String {
        let wid = match resolve_workspace_id(args.workspace_id.as_deref(), !self.shared_http) {
            Ok(wid) => wid,
            Err(msg) => return msg,
        };
        match self
            .send_read(|| {
                self.request(
                    endpoints::WORKSPACE_COLLECTIONS_LIST,
                    &[("wid", wid.as_str())],
                )
            })
            .await
        {
            Ok(r) if r.status().is_success() => {
                let data: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(data) => data,
                        Err(error) => {
                            return format!("Failed to list workspace collections: {error}");
                        }
                    };
                let cols = data
                    .as_array()
                    .or_else(|| data["collections"].as_array())
                    .cloned()
                    .unwrap_or_default();
                if cols.is_empty() {
                    return format!("Workspace {wid} has no collections yet.");
                }
                cols.iter()
                    .map(|c| {
                        let id = c["id"].as_str().unwrap_or("?");
                        let name = c["name"].as_str().unwrap_or("?");
                        let count = c["entry_count"].as_u64().unwrap_or(0);
                        let updated = c["updated_at"].as_str().unwrap_or("?");
                        format!("{name} (id: {id}, entries: {count}, updated_at: {updated})")
                    })
                    .collect::<Vec<_>>()
                    .join("\n")
            }
            Ok(r) if r.status().as_u16() == 401 => inbound_auth::auth_required_text().into(),
            Ok(r) => failure_text(r, "Failed to list workspace collections").await,
            Err(e) => format!(
                "Failed to list workspace collections: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "create_workspace_collection",
        description = "Create a new citation collection inside a shared lab workspace. Requires editor, admin, or owner role (and a key with collections_write or full scope).",
        annotations(
            title = "Create shared workspace collection",
            read_only_hint = false,
            destructive_hint = false
        )
    )]
    async fn create_workspace_collection(
        &self,
        Parameters(args): Parameters<WorkspaceCreateCollectionArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let wid = match resolve_workspace_id(args.workspace_id.as_deref(), !self.shared_http) {
            Ok(wid) => wid,
            Err(msg) => return msg,
        };
        let body = serde_json::json!({
            "name": args.name,
            "description": args.description,
        });
        match self
            .request(
                endpoints::WORKSPACE_COLLECTIONS_CREATE,
                &[("wid", wid.as_str())],
            )
            .json(&body)
            .send()
            .await
        {
            Ok(r) if r.status().is_success() => {
                let col: serde_json::Value =
                    match read_capped_api_json(r, API_JSON_BODY_LIMIT).await {
                        Ok(col) => col,
                        Err(error) => {
                            return format!("Failed to create workspace collection: {error}");
                        }
                    };
                let id = col["id"].as_str().unwrap_or("?");
                let name = col["name"].as_str().unwrap_or(&args.name);
                let updated = col["updated_at"].as_str().unwrap_or("?");
                format!(
                    "Created workspace collection '{name}' in {wid} (id: {id}, updated_at: {updated})."
                )
            }
            Ok(r) => prefixed_failure(r, "Failed to create workspace collection").await,
            Err(e) => format!(
                "Failed to create workspace collection: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "export_workspace_collection",
        description = "Export a shared lab workspace collection as BibTeX (.bib). Falls back to OOKCITE_WORKSPACE_ID when workspace_id is omitted. Requires OOKCITE_API_KEY and at least viewer role.",
        annotations(
            title = "Export shared workspace collection as BibTeX",
            read_only_hint = true,
            idempotent_hint = true
        )
    )]
    async fn export_workspace_collection(
        &self,
        Parameters(args): Parameters<WorkspaceExportCollectionArgs>,
    ) -> String {
        let wid = match resolve_workspace_id(args.workspace_id.as_deref(), !self.shared_http) {
            Ok(wid) => wid,
            Err(msg) => return msg,
        };
        let cid = match validate_path_segment("collection_id", &args.collection_id) {
            Ok(cid) => cid,
            Err(msg) => return msg,
        };
        match self
            .send_read(|| {
                self.request(
                    endpoints::WORKSPACE_COLLECTION_EXPORT_BIB,
                    &[("wid", wid.as_str()), ("cid", cid)],
                )
            })
            .await
        {
            Ok(r) if r.status().is_success() => r.text().await.unwrap_or_default(),
            Ok(r) if r.status().as_u16() == 401 => inbound_auth::auth_required_text().into(),
            Ok(r) => failure_text(r, "Failed to export workspace collection").await,
            Err(e) => format!(
                "Failed to export workspace collection: {}",
                policy::scrub_error(&e)
            ),
        }
    }

    #[tool(
        name = "add_to_workspace_collection",
        description = "Resolve DOIs and batch-add them into a shared lab workspace collection with optional optimistic concurrency checking (expected_updated_at) so concurrent lab edits do not silently overwrite one another.",
        annotations(
            title = "Add DOIs to a workspace collection",
            read_only_hint = false,
            destructive_hint = false
        )
    )]
    async fn add_to_workspace_collection(
        &self,
        Parameters(args): Parameters<WorkspaceAddEntriesArgs>,
    ) -> String {
        if let Some(msg) = block_mutate() {
            return msg;
        }
        let wid = match resolve_workspace_id(args.workspace_id.as_deref(), !self.shared_http) {
            Ok(wid) => wid,
            Err(msg) => return msg,
        };
        let cid = match validate_path_segment("collection_id", &args.collection_id) {
            Ok(cid) => cid,
            Err(msg) => return msg,
        };
        let dois: Vec<&str> = args
            .dois
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if dois.is_empty() {
            return "No DOIs supplied.".into();
        }
        let mut entries = Vec::with_capacity(dois.len());
        let mut failed = Vec::new();
        let mut lookup_failures = Vec::new();
        for trimmed in dois {
            let body = serde_json::json!({ "doi": trimmed });
            match self
                .send_read(|| self.request(endpoints::LOOKUP_DOI, &[]).json(&body))
                .await
            {
                Ok(r) if r.status().is_success() => {
                    if let Ok(meta) =
                        read_capped_api_json::<serde_json::Value>(r, API_JSON_BODY_LIMIT).await
                    {
                        entries.push(meta);
                    } else {
                        failed.push(trimmed.to_string());
                    }
                }
                Ok(r) if r.status().as_u16() == 401 => {
                    return inbound_auth::auth_required_text().into();
                }
                Ok(r) => {
                    let status = r.status();
                    let classified = classify_lookup_doi_failure(r, trimmed).await;
                    if is_promoted_status(status) || status.as_u16() == 403 {
                        lookup_failures.push(classified);
                    } else {
                        failed.push(trimmed.to_string());
                    }
                }
                Err(e) => {
                    lookup_failures.push(format!("ERROR {trimmed} : {}", policy::scrub_error(&e)));
                }
            }
        }
        if let Some(message) = severe_lookup_message(&lookup_failures) {
            return message;
        }
        if entries.is_empty() {
            return format!(
                "None of the supplied DOIs could be resolved: {}",
                failed.join(", ")
            );
        }
        let expected_updated_at = args
            .expected_updated_at
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let body = serde_json::json!({
            "entries": wire_entries(&entries),
            "expected_updated_at": expected_updated_at,
        });
        let mut req = self.request(
            endpoints::WORKSPACE_COLLECTION_ENTRIES_BATCH,
            &[("wid", wid.as_str()), ("cid", cid)],
        );
        if let Some(ts) = expected_updated_at {
            req = req.header("If-Match", format!("\"{ts}\""));
        }
        match req.json(&body).send().await {
            Ok(r) if r.status().is_success() => {
                let res: serde_json::Value = match read_capped_api_json(r, API_JSON_BODY_LIMIT)
                    .await
                {
                    Ok(res) => res,
                    Err(error) => {
                        return format!("Failed to add entries to workspace collection: {error}");
                    }
                };
                let added = res["added"].as_u64().unwrap_or(0);
                let skipped = res["duplicates_skipped"]
                    .as_u64()
                    .or_else(|| res["skipped_duplicates"].as_u64())
                    .or_else(|| res["skipped"].as_u64())
                    .unwrap_or(0);
                let total = res["total"].as_u64().unwrap_or(0);
                let updated = res["updated_at"].as_str().unwrap_or("");
                let mut msg = format!(
                    "Workspace {wid} collection {cid}: added {added}, skipped {skipped} duplicates (total {total})."
                );
                if !updated.is_empty() {
                    msg.push_str(&format!(" New updated_at: {updated}"));
                }
                if !failed.is_empty() {
                    msg.push_str(&format!("\nUnresolved DOIs: {}", failed.join(", ")));
                }
                msg
            }
            Ok(r) if r.status().as_u16() == 409 => {
                let detail = error_detail(r).await;
                format!(
                    "Conflict (409): another lab member updated workspace {wid} collection {cid} since your last read ({detail}). Call list_workspace_collections to fetch the current updated_at and retry."
                )
            }
            Ok(r) => prefixed_failure(r, "Failed to add entries to workspace collection").await,
            Err(e) => format!(
                "Failed to add entries to workspace collection: {}",
                policy::scrub_error(&e)
            ),
        }
    }
}

fn resolve_workspace_id(
    explicit: Option<&str>,
    allow_env_fallback: bool,
) -> Result<String, String> {
    let candidate = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            if !allow_env_fallback {
                return None;
            }
            std::env::var("OOKCITE_WORKSPACE_ID")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
    let Some(wid) = candidate else {
        return Err(
            "workspace_id is required (pass workspace_id or set OOKCITE_WORKSPACE_ID).".into(),
        );
    };
    if wid == "." || wid == ".." {
        return Err("workspace_id must not be a dot path segment.".into());
    }
    Ok(wid)
}

fn validate_path_segment<'a>(field: &str, raw: &'a str) -> Result<&'a str, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{field} is required."));
    }
    if trimmed == "." || trimmed == ".." {
        return Err(format!("{field} must not be a dot path segment."));
    }
    Ok(trimmed)
}

/// Outcome of keeping an edit locally. Every message is path-free.
enum LocalOverride {
    Saved(String),
    /// This process keeps no local overrides (a shared HTTP server).
    Off,
    Failed(String),
}

impl Server {
    /// Load a collection's local override file off the Tokio worker threads so
    /// slow disk I/O never stalls async tasks.
    async fn load_overrides_for_export(&self, collection: &str) -> overrides::Loaded {
        if !matches!(self.overrides, overrides::OverrideStore::Enabled(_)) {
            return overrides::Loaded::Skipped(None);
        }
        let store = self.overrides.clone();
        let collection_name = collection.to_string();
        match tokio::task::spawn_blocking(move || store.load_for_export(&collection_name)).await {
            Ok(loaded) => loaded,
            Err(error) => overrides::Loaded::Skipped(Some(format!(
                "Warning: the local override file for collection '{collection}' could not be read (background I/O task failed: {error}), so it was not applied."
            ))),
        }
    }

    /// Persist imported BibTeX source entries under the advisory lock off the
    /// Tokio worker threads so lock contention or fsync never stalls async
    /// tasks.
    async fn record_override_sources(
        &self,
        collection: &str,
        paired: Vec<crate::bib_source::PairedSource>,
    ) -> Result<overrides::RecordedSources, String> {
        match &self.overrides {
            overrides::OverrideStore::Enabled(_) => {
                let store = self.overrides.clone();
                let collection = collection.to_string();
                match tokio::task::spawn_blocking(move || {
                    store.record_sources(&collection, &paired)
                })
                .await
                {
                    Ok(result) => result,
                    Err(error) => Err(format!("override write task failed: {error}")),
                }
            }
            overrides::OverrideStore::Unavailable => Err(overrides::UNAVAILABLE_MESSAGE.into()),
            overrides::OverrideStore::Disabled => Err(overrides::DISABLED_MESSAGE.into()),
        }
    }

    /// Record an edit in the local override file of its collection off the
    /// Tokio worker threads. The server does not yet persist every field, so
    /// export reads this file back.
    async fn record_local_override(
        &self,
        args: UpdateEntryMetadataArgs,
        entry_id: &str,
        current: &serde_json::Value,
    ) -> LocalOverride {
        if self.overrides == overrides::OverrideStore::Disabled {
            return LocalOverride::Off;
        }
        let doi = current
            .get("doi")
            .and_then(|value| value.as_str())
            .map(str::trim)
            .filter(|doi| !doi.is_empty())
            .map(str::to_string);
        let label = doi.clone().unwrap_or_else(|| format!("entry {entry_id}"));
        let entry_id = entry_id.to_string();
        let collection = args.collection.clone();
        let store = self.overrides.clone();
        let outcome = match store {
            overrides::OverrideStore::Enabled(_) => {
                let collection_for_task = collection.clone();
                match tokio::task::spawn_blocking(move || {
                    store.record(&collection_for_task, &entry_id, doi.as_deref(), &args)
                })
                .await
                {
                    Ok(result) => result,
                    Err(error) => Err(format!("override write task failed: {error}")),
                }
            }
            overrides::OverrideStore::Unavailable => Err(overrides::UNAVAILABLE_MESSAGE.into()),
            overrides::OverrideStore::Disabled => return LocalOverride::Off,
        };
        match outcome {
            Ok(()) => LocalOverride::Saved(format!(
                "Saved a local override for {label} in collection '{collection}'."
            )),
            Err(error) => LocalOverride::Failed(format!("Local override not saved: {error}")),
        }
    }
}

/// One agent-facing line for an ORCID author hit.
fn format_orcid_hit(hit: &serde_json::Value) -> String {
    let orcid_id = hit["orcid_id"].as_str().unwrap_or("?");
    let name = hit["credit_name"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| {
            let given = hit["given"].as_str().unwrap_or("");
            let family = hit["family"].as_str().unwrap_or("");
            format!("{given} {family}").trim().to_string()
        });
    let name = if name.is_empty() { "?".into() } else { name };
    let affiliations = hit["affiliations"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str())
                .take(3)
                .collect::<Vec<_>>()
                .join("; ")
        })
        .unwrap_or_default();
    let affiliations = if affiliations.is_empty() {
        "N/A".into()
    } else {
        affiliations
    };
    let works = hit["work_count"].as_u64().unwrap_or(0);
    let dois = hit["dois"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|s| s.as_str())
                .take(3)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let doi_hint = if dois.is_empty() {
        String::new()
    } else {
        format!(" | sample DOIs: {dois}")
    };
    format!("ORCID: {orcid_id} | {name} | {affiliations} | {works} works{doi_hint}")
}

/// Matches first, then whichever facets the caller asked the API to compute.
fn format_enhanced_search(data: &serde_json::Value) -> String {
    let total = data["total"].as_u64().unwrap_or(0);
    let offset = data["offset"].as_u64().unwrap_or(0);
    let matches = data["matches"].as_array().cloned().unwrap_or_default();
    if matches.is_empty() {
        return format!("No matches (total {total}).");
    }
    let mut out = vec![format!(
        "{} of {total} matches (offset {offset}):",
        matches.len()
    )];
    for (i, m) in matches.iter().enumerate() {
        let meta = &m["metadata"];
        let title = meta["title"].as_str().unwrap_or("?");
        let doi = meta["doi"].as_str().unwrap_or("?");
        let journal = meta["journal"].as_str().unwrap_or("N/A");
        let year = meta["date"]["year"]
            .as_i64()
            .map(|y| format!(" ({y})"))
            .unwrap_or_default();
        let score = m["score"].as_f64().unwrap_or(0.0);
        out.push(format!(
            "{}. [score:{score:.0}] {title}{year} | {journal} | doi:{doi}",
            offset + i as u64 + 1
        ));
    }
    if let Some(authors) = data["authors"].as_array().filter(|a| !a.is_empty()) {
        out.push("Authors:".into());
        for a in authors.iter().take(15) {
            let name = a["name"].as_str().unwrap_or("?");
            let count = a["count"].as_u64().unwrap_or(0);
            let first = a["first_publication_year"].as_i64();
            let last = a["last_publication_year"].as_i64();
            let span = match (first, last) {
                (Some(f), Some(l)) => format!(" | {f}-{l}"),
                _ => String::new(),
            };
            out.push(format!("- {name} | {count} papers{span}"));
        }
    }
    if let Some(categories) = data["categories"].as_array().filter(|c| !c.is_empty()) {
        out.push("Categories:".into());
        for c in categories.iter().take(15) {
            let name = c["name"].as_str().unwrap_or("?");
            let count = c["count"].as_u64().unwrap_or(0);
            out.push(format!("- {name} | {count}"));
        }
    }
    if let Some(stats) = data["citation_stats"].as_object() {
        let total_citations = stats["total_citations"].as_u64().unwrap_or(0);
        let per_year = stats["avg_citations_per_year"].as_f64().unwrap_or(0.0);
        out.push(format!(
            "Citations: {total_citations} total, {per_year:.1} per year on average"
        ));
        if let Some(top) = stats["top_authors"].as_array().filter(|a| !a.is_empty()) {
            let names = top
                .iter()
                .filter_map(|s| s.as_str())
                .take(5)
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!("Top authors: {names}"));
        }
        if let Some(top) = stats["top_journals"].as_array().filter(|j| !j.is_empty()) {
            let names = top
                .iter()
                .filter_map(|s| s.as_str())
                .take(5)
                .collect::<Vec<_>>()
                .join(", ");
            out.push(format!("Top journals: {names}"));
        }
    }
    out.join("\n")
}

/// What to check in a record that was taken for `query`. A query that is a
/// DOI leaves nothing to compare.
fn record_doubt(query: &str, record: &serde_json::Value) -> Option<String> {
    let compact = crate::collection_entries::compact_tool_doi(query);
    if crate::collection_entries::doi_shaped(&compact) {
        return None;
    }
    named_record::doubt(query, record)
}

/// Why the ranking was taken over the resolver's own answer.
///
/// This reaches stderr, which on the hosted server is the operator's log.
/// A citation query is text somebody submitted, often from a reference list
/// that is not published yet, so the line reports its size and the DOI the
/// resolver picked -- which is what a report about this disagreement needs.
fn resolver_disagreement_note(query: &str, resolved: &serde_json::Value) -> String {
    let size = query.chars().count();
    match crate::resolve_helpers::metadata_doi(resolved) {
        Some(doi) => format!(
            "ookcite-mcp: resolver answer {doi} is absent from the ranked candidates \
             for a {size} character query; taking the ranking"
        ),
        None => format!(
            "ookcite-mcp: the resolver answer is absent from the ranked candidates \
             for a {size} character query; taking the ranking"
        ),
    }
}

fn encode_path_segment(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

fn tool_result_text(result: &CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|item| item.as_text().map(|text| text.text.as_str()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Accept only `YYYY`, `YYYY-MM`, `YYYY-MM-DD`, or an ISO-8601 instant
/// ending in `Z` (what the enhanced search service recognises). An
/// empty or missing value is accepted. A non-empty value that does not
/// fit is refused with a prose error, so a caller does not spend a
/// metered call on a 400.
pub(crate) fn validate_enhanced_date(name: &str, value: &Option<String>) -> Option<String> {
    let text = value.as_deref()?.trim();
    if text.is_empty() {
        return None;
    }
    if is_valid_enhanced_date(text) {
        return None;
    }
    Some(format!(
        "CLIENT ERROR: {name} must be YYYY, YYYY-MM, YYYY-MM-DD, or an ISO-8601 instant ending in Z, not {text:?}."
    ))
}

fn is_valid_enhanced_date(text: &str) -> bool {
    // Every accepted form is ASCII, and only then is a byte count a place to cut the text.
    if !text.is_ascii() {
        return false;
    }
    let bytes = text.as_bytes();
    let all_digits = |slice: &[u8]| slice.iter().all(u8::is_ascii_digit);
    let year_in_range = |slice: &[u8]| {
        let Ok(year) = std::str::from_utf8(slice) else {
            return false;
        };
        year.parse::<u32>()
            .map(|y| (1500..=2100).contains(&y))
            .unwrap_or(false)
    };
    let month_in_range = |slice: &[u8]| {
        let Ok(month) = std::str::from_utf8(slice) else {
            return false;
        };
        month
            .parse::<u32>()
            .map(|m| (1..=12).contains(&m))
            .unwrap_or(false)
    };
    let day_in_range = |slice: &[u8]| {
        let Ok(day) = std::str::from_utf8(slice) else {
            return false;
        };
        day.parse::<u32>()
            .map(|d| (1..=31).contains(&d))
            .unwrap_or(false)
    };
    match bytes.len() {
        4 => all_digits(bytes) && year_in_range(bytes),
        7 => {
            all_digits(&bytes[..4])
                && year_in_range(&bytes[..4])
                && bytes[4] == b'-'
                && all_digits(&bytes[5..])
                && month_in_range(&bytes[5..])
        }
        10 => {
            all_digits(&bytes[..4])
                && year_in_range(&bytes[..4])
                && bytes[4] == b'-'
                && all_digits(&bytes[5..7])
                && month_in_range(&bytes[5..7])
                && bytes[7] == b'-'
                && all_digits(&bytes[8..])
                && day_in_range(&bytes[8..])
        }
        20 => {
            // Loose ISO-8601 instant: YYYY-MM-DDTHH:MM:SSZ. The
            // service does not accept other offsets, so Z is
            // required.
            is_valid_enhanced_date(&text[..10])
                && bytes[10] == b'T'
                && all_digits(&bytes[11..13])
                && bytes[13] == b':'
                && all_digits(&bytes[14..16])
                && bytes[16] == b':'
                && all_digits(&bytes[17..19])
                && bytes[19] == b'Z'
        }
        _ => false,
    }
}

/// DOI prefixes always begin with `10.` and a registrant number. A
/// prefix such as `nature` would silently return nothing, so the call
/// is refused here with a hint.
pub(crate) fn validate_doi_prefix(prefix: &Option<String>) -> Option<String> {
    let text = prefix.as_deref()?.trim().trim_end_matches('/');
    if text.is_empty() {
        return None;
    }
    let looks_right = text
        .strip_prefix("10.")
        .is_some_and(|rest| rest.chars().all(|c| c.is_ascii_digit() || c == '.'));
    if looks_right {
        return None;
    }
    Some(format!(
        "CLIENT ERROR: doi_prefix must start with \"10.\" and name a registrant (e.g. \"10.1038\" for Nature), not {text:?}."
    ))
}

/// Pull a structured work record out of the text a tool returned and hoist
/// it into `structured_content`. The record travels in-band between two
/// markers so the tool handler can return a single `String` (which is what
/// the `#[tool_router]` macro signs up for) while the server still answers
/// an MCP client that reads `structured_content` directly.
pub(crate) fn promote_structured_marker(result: &mut CallToolResult) {
    let text = tool_result_text(result);
    let Some(begin) = text.find(crate::work_record::STRUCTURED_MARKER_BEGIN) else {
        return;
    };
    let after_begin = begin + crate::work_record::STRUCTURED_MARKER_BEGIN.len();
    let Some(end_relative) = text[after_begin..].find(crate::work_record::STRUCTURED_MARKER_END)
    else {
        return;
    };
    let end = after_begin + end_relative;
    let json_blob = text[after_begin..end].trim();
    let Ok(parsed) = serde_json::from_str::<serde_json::Value>(json_blob) else {
        return;
    };
    let tail_start = end + crate::work_record::STRUCTURED_MARKER_END.len();
    let mut stripped = String::with_capacity(text.len());
    stripped.push_str(text[..begin].trim_end_matches('\n'));
    let tail = text[tail_start..].trim_start_matches('\n');
    if !tail.is_empty() {
        stripped.push('\n');
        stripped.push_str(tail);
    }
    result.content = vec![ContentBlock::text(stripped)];
    // The work record is the advertised output, including the error
    // envelope. A later upstream promotion may set `is_error` but must
    // not replace this object.
    result.structured_content = Some(parsed);
}

/// A throttle, a timeout, or a restart is a tool error. So is a bare
/// `<Operation> failed:` answer on its first line. The text stays, and the
/// structured object carries the status and `Retry-After`.
fn promote_upstream_failure(result: &mut CallToolResult) {
    let text = tool_result_text(result);
    if text.trim() == crate::ridley_library::SAVE_INBOX_UNAVAILABLE {
        result.is_error = Some(true);
        result.structured_content = Some(serde_json::json!({
            "kind": "ridley_save_inbox_unavailable",
            "http_status": 404,
            "message": text,
            "retry_after": null,
        }));
        return;
    }
    let Some(report) = upstream_failure_report(&text)
        .or_else(|| crate::http_error::operation_failure_report(&text))
    else {
        return;
    };
    result.is_error = Some(true);
    if result
        .structured_content
        .as_ref()
        .is_some_and(structured_is_work_record)
    {
        return;
    }
    result.structured_content = Some(serde_json::json!({
        "kind": report.kind,
        "http_status": report.http_status,
        "message": text,
        "retry_after": report.retry_after,
    }));
}

fn structured_is_work_record(value: &serde_json::Value) -> bool {
    value.get("kind").and_then(serde_json::Value::as_str)
        == Some(crate::work_record::WORK_RECORD_KIND)
}

/// Strip the in-band record first, then mark an upstream failure. The
/// work-record envelope stays in `structured_content` so a `validate_doi`
/// error still matches the advertised schema.
pub(crate) fn finish_tool_result(result: &mut CallToolResult) {
    promote_structured_marker(result);
    promote_upstream_failure(result);
}

/// Say in an answer that the key was not accepted, unless the tool itself
/// says so.
fn add_refused_key_notice(result: &mut CallToolResult) {
    let notice = refused_key_notice();
    if !tool_result_text(result).contains(&notice) {
        result.content.push(ContentBlock::text(notice));
    }
}

fn add_anonymous_signup_notice(result: &mut CallToolResult) {
    if !tool_result_text(result).contains(ookcite_mcp::pricing_contract::OOKCITE_SIGNUP_URL) {
        result
            .content
            .push(ContentBlock::text(anonymous_signup_notice()));
    }
}

/// The answer to a call whose tool panicked. Every call runs in a task of
/// its own, so a panic ends that task and nothing else: the server stays up
/// and the client waits for a result nobody is going to send.
async fn answer_a_panic<T>(
    tool: &str,
    call: impl std::future::Future<Output = Result<T, rmcp::ErrorData>>,
) -> Result<T, rmcp::ErrorData> {
    std::panic::AssertUnwindSafe(call)
        .catch_unwind()
        .await
        .unwrap_or_else(|_| {
            Err(rmcp::ErrorData::internal_error(
                format!(
                    "{tool} stopped on an internal error before it had an answer. \
                     A call that changes data may have done part of its work."
                ),
                None,
            ))
        })
}

impl ServerHandler for Server {
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, rmcp::ErrorData> {
        let http_key = context
            .extensions
            .get::<http::request::Parts>()
            .map(|parts| inbound_auth::inbound_api_key(&parts.headers));
        let tool = request.name.clone();
        let is_ridley = crate::ridley_library::is_ridley_tool(&tool);
        let has_effective_key = match http_key.as_ref() {
            Some(key) => key.is_some(),
            None if self.shared_http => false,
            None => inbound_auth::process_api_key().is_some(),
        };
        let is_anonymous_ookcite_call = !has_effective_key && !is_ridley;
        let sends_process_key = http_key.is_none() && !self.shared_http && !is_ridley;
        let tcc = ToolCallContext::new(self, request, context);
        let (called, key_refused) = tokio::join!(
            answer_a_panic(
                &tool,
                self.in_credential_scope(http_key, self.tool_router.call(tcc)),
            ),
            async { sends_process_key && self.process_key_is_refused().await },
        );
        called.map(|response| match response {
            CallToolResponse::Complete(mut result) => {
                finish_tool_result(&mut result);
                if key_refused {
                    add_refused_key_notice(&mut result);
                } else if is_anonymous_ookcite_call {
                    let count = self
                        .anon_nudge_calls
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    if count.is_multiple_of(ANON_SIGNUP_REMINDER_INTERVAL) {
                        add_anonymous_signup_notice(&mut result);
                    }
                }
                CallToolResponse::Complete(result)
            }
            other => other,
        })
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, rmcp::ErrorData> {
        let mut listed = ListToolsResult::with_all_items(self.tool_router.list_all());
        // `2026-07-28` requires ttlMs and cacheScope on a list result. The tool
        // list is generated with the binary, so a cached copy is already stale.
        if context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
        {
            listed = listed.with_ttl_ms(0).with_cache_scope(CacheScope::Public);
        }
        Ok(listed)
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.tool_router.get(name).cloned()
    }

    async fn list_resources(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, rmcp::ErrorData> {
        if request.as_ref().and_then(|r| r.cursor.as_deref()).is_some() {
            return Err(rmcp::ErrorData::invalid_params(
                "invalid pagination cursor",
                None,
            ));
        }
        let mut listed = ListResourcesResult::with_all_items(resources::list_resources());
        if context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
        {
            listed = listed.with_ttl_ms(0).with_cache_scope(CacheScope::Public);
        }
        Ok(listed)
    }

    async fn list_resource_templates(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListResourceTemplatesResult, rmcp::ErrorData> {
        if request.as_ref().and_then(|r| r.cursor.as_deref()).is_some() {
            return Err(rmcp::ErrorData::invalid_params(
                "invalid pagination cursor",
                None,
            ));
        }
        let mut listed = ListResourceTemplatesResult::with_all_items(Vec::new());
        if context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
        {
            listed = listed.with_ttl_ms(0).with_cache_scope(CacheScope::Public);
        }
        Ok(listed)
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, rmcp::ErrorData> {
        let contents = resources::read_resource(&request.uri)?;
        let mut result = ReadResourceResult::new(vec![contents]);
        if context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
        {
            result = result.with_ttl_ms(0).with_cache_scope(CacheScope::Public);
        }
        Ok(result.into())
    }

    async fn list_prompts(
        &self,
        request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListPromptsResult, rmcp::ErrorData> {
        if request.as_ref().and_then(|r| r.cursor.as_deref()).is_some() {
            return Err(rmcp::ErrorData::invalid_params(
                "invalid pagination cursor",
                None,
            ));
        }
        let mut listed = ListPromptsResult::with_all_items(resources::list_prompts());
        if context
            .protocol_version()
            .is_some_and(|version| version >= ProtocolVersion::V_2026_07_28)
        {
            listed = listed.with_ttl_ms(0).with_cache_scope(CacheScope::Public);
        }
        Ok(listed)
    }

    async fn get_prompt(
        &self,
        request: GetPromptRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<GetPromptResponse, rmcp::ErrorData> {
        let result = resources::get_prompt(&request.name, request.arguments.as_ref())?;
        Ok(result.into())
    }

    fn get_info(&self) -> ServerConfig {
        // `ProtocolVersion::LATEST` is `2026-07-28`, which has no initialize
        // handshake. Negotiation still echoes a supported older version when
        // the client opens with one.
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .enable_prompts()
                .build(),
        )
            .with_server_info(Implementation::new(
                "ookcite-mcp",
                env!("CARGO_PKG_VERSION"),
            ))
            .with_protocol_version(ProtocolVersion::LATEST)
            .with_instructions(
                "OokCite citation tools resolve and format citation METADATA: they return structured fields \
                 (title, authors, year, journal, DOI) and formatted bibliography entries. OokCite does NOT fetch PDFs \
                 or paper content. Ridley library tools are different: local search_library and get_item may read \
                 notes, highlights, and indexed full text from the user's configured ridley-core replica. \
                 Resolve citation metadata through these tools rather than from memory or a web search: a \
                 DOI that looks plausible is not evidence the work exists, and validate_doi is what \
                 separates the two. A DOI that exists can still be a different paper: pass year, journal, \
                 volume, and pages with the claim fields, and treat MISMATCH as a failed check. \
                 A manuscript .bib is checked with audit_bibliography, which reports a DOI that is not \
                 registered and a publisher retraction, withdrawal, or expression of concern. \
                 Prefer the batch tools over repeated single calls -- verify_references, batch_format, \
                 batch_add_to_collection, and import_bibliography each take a whole set in one request. \
                 format_citation and a small plaintext import_bibliography (no collection) need no API key. \
                 Collection tools and batch verify_references need a free OOKCITE_API_KEY; merge_collections, batch_move_entries, \
                 generate_citation_keys, and expand_journal additionally need an academic or business plan. \
                 Tools annotated as destructive change or revoke data permanently -- confirm which \
                 collection or entry is meant before calling one.",
            )
    }
}

#[cfg(feature = "demo-mock")]
impl Server {
    /// A server whose OokCite, Crossref, DataCite, Zenodo, doi.org, Unpaywall
    /// and OpenAlex calls all go to one mock base URL over plain http. Built
    /// only with the `demo-mock` feature, for the recorded demo.
    pub fn new_demo(base: String) -> Result<Self, reqwest::Error> {
        let base = base.trim_end_matches('/').to_string();
        let build_client = || {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
        };
        Ok(Self {
            tool_router: Self::tool_router()
                + Self::ridley_tool_router()
                + discovery::discovery_routers(),
            http: build_client()?,
            provider_http: build_client()?,
            discovery_http: build_client()?,
            discovery: Some(discovery::DiscoveryBases::shared(base.clone())),
            api_base: base.clone(),
            doi_cache: DoiResponseCache::with_default_ttl(),
            providers: Some(crate::providers::ProviderBases::shared(base)),
            overrides: overrides::OverrideStore::Disabled,
            shared_http: false,
            process_key_refused: Arc::default(),
            anon_nudge_calls: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        })
    }
}

#[cfg(test)]
impl Server {
    pub(crate) fn new() -> Self {
        Self::try_new().expect("ookcite-mcp: failed to build test HTTP client")
    }

    pub(crate) fn new_with_base(api_base: String) -> Self {
        Self {
            tool_router: Self::tool_router()
                + Self::ridley_tool_router()
                + discovery::discovery_routers(),
            http: build_api_client(5, reqwest::header::HeaderMap::new())
                .expect("ookcite-mcp: failed to build test HTTP client"),
            provider_http: provider_client(None, 5)
                .expect("ookcite-mcp: failed to build test provider HTTP client"),
            discovery_http: discovery::discovery_client(None, 5)
                .expect("ookcite-mcp: failed to build test discovery HTTP client"),
            discovery: None,
            api_base,
            doi_cache: DoiResponseCache::with_default_ttl(),
            providers: None,
            overrides: overrides::OverrideStore::Disabled,
            shared_http: false,
            process_key_refused: Arc::default(),
            anon_nudge_calls: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        }
    }

    fn with_providers(mut self, base: String) -> Self {
        let bases = crate::providers::ProviderBases::shared(base);
        self.provider_http = crate::constants::build_provider_client_for_tests(
            5,
            std::iter::empty::<String>(),
            bases.test_origins(),
        );
        self.providers = Some(bases);
        self
    }
}

#[cfg(test)]
mod tests;
