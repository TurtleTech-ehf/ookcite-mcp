//! Upfront quota / membership preflight and identity-safe DOI TTL cache.
//!
//! Metered multi-lookup batches must refuse when they cannot fit remaining
//! daily quota, and prefer collection membership (free path) before fan-out.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::collection_entries::{entry_doi, looks_like_doi_token, normalize_doi_token};
use crate::constants::{
    is_unlimited_limit, refused_key_notice, ANON_BATCH_SOFT_CAP, ANON_DAILY_LOOKUPS,
    DOI_CACHE_TTL_SECS, FREE_DAILY_LOOKUPS, READ_ONLY_BATCH_CONCURRENCY,
};

/// Snapshot from `GET /api/v1/me` (subset used for preflight).
#[derive(Debug, Clone, Default)]
pub struct MeQuota {
    pub plan: String,
    pub lookups_remaining: Option<u32>,
    pub lookups_limit: Option<u32>,
    /// The answer says that it is for nobody. For a request that carried a
    /// key, the API did not accept that key.
    pub anonymous: bool,
}

impl MeQuota {
    pub fn from_json(v: &serde_json::Value) -> Self {
        Self {
            plan: v["plan"].as_str().unwrap_or("?").to_string(),
            lookups_remaining: quota_count(&v["lookups_remaining"]),
            lookups_limit: quota_count(&v["lookups_limit"]),
            anonymous: is_anonymous_answer(v),
        }
    }

    /// The Operator plan: no daily cap, so no batch is refused on quota.
    pub fn is_unlimited(&self) -> bool {
        self.lookups_limit.is_some_and(is_unlimited_limit)
    }
}

/// Whether an answer of `/me` or `/me/usage` says that it is for nobody. An
/// answer that does not name `authenticated` says nothing about it.
pub fn is_anonymous_answer(v: &serde_json::Value) -> bool {
    v["authenticated"] == false
}

/// A count from `/me`, clamped into `u32`: above the range is `u32::MAX`
/// and a negative number is 0. A value that is not an integer is `None`.
fn quota_count(value: &serde_json::Value) -> Option<u32> {
    value
        .as_u64()
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX))
        .or_else(|| value.as_i64().map(clamp_to_u32))
}

fn clamp_to_u32(n: i64) -> u32 {
    u32::try_from(n.max(0)).unwrap_or(u32::MAX)
}

/// Agent-facing lines for `GET /api/v1/me/usage`.
///
/// `daily` is always present; `monthly` is null on plans without a monthly
/// allowance, so its block is emitted only when the server sends one.
pub fn format_usage_report(v: &serde_json::Value) -> String {
    let plan = v["plan"].as_str().unwrap_or("?");
    let authenticated = v["authenticated"].as_bool().unwrap_or(false);
    let mut lines = vec![
        format!("Plan: {plan}"),
        format!(
            "Authenticated: {}",
            if authenticated {
                "yes"
            } else {
                "no (anonymous IP limits apply)"
            }
        ),
    ];
    match (
        v["daily"]["remaining"].as_i64(),
        v["daily"]["limit"].as_i64(),
    ) {
        (_, Some(limit)) if is_unlimited_limit(limit) => {
            lines.push("Daily lookups: unlimited".into());
        }
        (Some(remaining), Some(limit)) => {
            lines.push(format!("Daily lookups: {remaining} remaining of {limit}"));
            if let Some(hint) =
                crate::constants::quota_soft_hint(clamp_to_u32(remaining), clamp_to_u32(limit))
            {
                lines.push(hint);
            }
        }
        _ => lines.push("Daily lookups: not reported".into()),
    }
    if let Some(monthly) = v["monthly"].as_object() {
        let used = monthly["used"].as_i64().unwrap_or(0);
        let limit = monthly["limit"].as_i64().unwrap_or(0);
        let remaining = monthly["remaining"].as_i64().unwrap_or(0);
        lines.push(format!(
            "Monthly lookups: {remaining} remaining of {limit} ({used} used)"
        ));
        if monthly["allows_overage"].as_bool().unwrap_or(false) {
            lines.push("Monthly overage: billed past the included allowance".into());
        } else {
            lines.push(
                "Monthly overage: not allowed; calls fail once the allowance runs out".into(),
            );
        }
    }
    if let Some(scope) = v["scope"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("API key scope: {scope}"));
    }
    if let Some(cap) = v["daily_cap"].as_u64() {
        match v["daily_cap_remaining"].as_u64() {
            Some(rem) => lines.push(format!("API key daily cap: {rem} remaining of {cap}")),
            None => lines.push(format!("API key daily cap: {cap}/day")),
        }
    }
    if let Some(ws) = v["workspace_id"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("Pinned workspace: {ws}"));
    }
    lines.join("\n")
}

/// One item of the user's batch that still needs a metered lookup, with
/// the position it held in what the user submitted.
///
/// The position has to travel with the item. `plan_metered_batch` skips
/// blanks and diverts collection members, so `need_lookup` is a filtered
/// subsequence: its third element can be the user's seventh citation, and
/// an error reported as "[3]" then names a citation the user did not
/// write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchLookupItem {
    /// Zero-based position in the slice the caller passed to
    /// `plan_metered_batch`. Report it to the user as `index + 1`.
    pub index: usize,
    pub text: String,
}

/// Result of planning a multi-item metered batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchPreflight {
    /// Normalized DOIs (or opaque query keys) that still need a metered
    /// lookup, each carrying its position in the user's list.
    pub need_lookup: Vec<BatchLookupItem>,
    /// Items answered from collection membership (normalized DOI -> optional title hint).
    pub members: Vec<(String, Option<String>)>,
    /// If set, refuse the whole batch and do not issue lookups.
    pub refuse_message: Option<String>,
}

/// Pure preflight: membership first, then quota on remaining metered work.
///
/// `items` are raw DOI or citation strings; only those that `looks_like_doi_token`
/// participate in membership matching. Non-DOI queries always need lookup.
///
/// `member_dois` holds normalized DOI tokens known to be in any user collection.
/// `member_titles` optional title by normalized DOI for agent-facing VALID lines.
pub fn plan_metered_batch(
    items: &[String],
    member_dois: &HashSet<String>,
    member_titles: &HashMap<String, String>,
    quota: Option<&MeQuota>,
    has_api_key: bool,
) -> BatchPreflight {
    let mut members = Vec::new();
    let mut need_lookup: Vec<BatchLookupItem> = Vec::new();

    for (index, item) in items.iter().enumerate() {
        let trimmed = item.trim();
        if trimmed.is_empty() {
            continue;
        }
        if looks_like_doi_token(trimmed) {
            let key = normalize_doi_token(trimmed);
            if member_dois.contains(&key) {
                let title = member_titles.get(&key).cloned();
                members.push((key, title));
                continue;
            }
        }
        need_lookup.push(BatchLookupItem {
            index,
            text: trimmed.to_string(),
        });
    }

    let metered = need_lookup.len() as u32;

    if !has_api_key {
        if metered > ANON_BATCH_SOFT_CAP {
            return BatchPreflight {
                need_lookup: Vec::new(),
                members,
                refuse_message: Some(format!(
                    "REFUSED: anonymous / no OOKCITE_API_KEY session, refusing batch of {metered} \
                     metered lookups (soft cap {ANON_BATCH_SOFT_CAP}). Free accounts raise the \
                     limit to {FREE_DAILY_LOOKUPS}/day: sign up at https://my.turtletech.us/signup?service=ookcite&source=ookcite_mcp, then set \
                     OOKCITE_API_KEY. Or shrink the batch, or import into a collection and \
                     re-verify members for free. IP daily limits still apply (~{ANON_DAILY_LOOKUPS}/day anonymous)."
                )),
            };
        }
        return BatchPreflight {
            need_lookup,
            members,
            refuse_message: None,
        };
    }

    if metered > 0 && quota.is_some_and(|q| q.anonymous) {
        return BatchPreflight {
            need_lookup: Vec::new(),
            members,
            refuse_message: Some(format!(
                "REFUSED: no lookup was made for this batch of {metered}. {}",
                refused_key_notice()
            )),
        };
    }

    if let Some(q) = quota.filter(|q| !q.is_unlimited()) {
        if let Some(remaining) = q.lookups_remaining {
            if metered > remaining {
                let limit_hint = q
                    .lookups_limit
                    .map(|l| format!(" (plan {} limit {l}/day)", q.plan))
                    .unwrap_or_else(|| format!(" (plan {})", q.plan));
                let member_n = members.len();
                return BatchPreflight {
                    need_lookup: Vec::new(),
                    members,
                    refuse_message: Some(format!(
                        "REFUSED: batch needs {metered} metered lookup(s) but only {remaining} \
                         remaining{limit_hint}. {member_n} DOI(s) already in your collections \
                         would be free. Shrink the batch, upgrade plan, wait for daily reset, \
                         or import bibliography into a collection first so revisits are free."
                    )),
                };
            }
        }
        // remaining unknown: proceed (honest degrade) — server still meters.
    }

    BatchPreflight {
        need_lookup,
        members,
        refuse_message: None,
    }
}

/// Format one collection-member line for verify_references output.
pub fn format_member_valid_line(doi: &str, title: Option<&str>) -> String {
    let t = title.unwrap_or("(in your collection)");
    format!("VALID {doi} : {t} [collection — not metered]")
}

/// Format collection-member lines for verify_references output.
pub fn format_member_valid_lines(members: &[(String, Option<String>)]) -> Vec<String> {
    members
        .iter()
        .map(|(doi, title)| format_member_valid_line(doi, title.as_deref()))
        .collect()
}

/// What to say when a collection batch add returns fewer entries than it
/// was sent.
///
/// Empty when everything is accounted for. The server used to truncate to
/// the plan's entry limit and return `added` alone, so an import of 200
/// that kept 40 printed "Added 40 to 'refs', 0 duplicates skipped" and
/// listed nothing as unresolved -- the 160 resolved perfectly well. Say
/// the shortfall out loud whether or not the server names it.
pub fn batch_add_shortfall_line(
    requested: usize,
    added: u64,
    duplicates_skipped: u64,
    dropped: Option<u64>,
) -> String {
    if let Some(dropped) = dropped.filter(|n| *n > 0) {
        return format!(
            "\nWARNING: the server dropped {dropped} of {requested} entries. \
             They are not in the collection."
        );
    }
    let accounted = added.saturating_add(duplicates_skipped);
    let requested = requested as u64;
    if accounted >= requested {
        return String::new();
    }
    let missing = requested - accounted;
    format!(
        "\nWARNING: sent {requested} entries, {added} added and {duplicates_skipped} \
         skipped as duplicates -- {missing} are unaccounted for and are not in the \
         collection. A full collection is the usual cause; check your plan's entry limit."
    )
}

/// Default upper bound on cached `(credential_scope, doi)` entries so
/// multi-tenant HTTP traffic cannot grow the process-local cache without limit.
pub const DOI_CACHE_MAX_ENTRIES: usize = 2048;

const DEFAULT_CACHE_SCOPE: &str = "stdio";

/// Identity-safe, credential-scoped, size-bounded exact-DOI metadata cache (TTL).
#[derive(Clone)]
pub struct DoiResponseCache {
    inner: Arc<Mutex<HashMap<(String, String), CacheSlot>>>,
    ttl: Duration,
    max_entries: usize,
}

impl Default for DoiResponseCache {
    fn default() -> Self {
        Self::with_default_ttl()
    }
}

#[derive(Clone)]
struct CacheSlot {
    retrieved_at: Instant,
    metadata: serde_json::Value,
    /// The raw OokCite corpus response before provider overlay, when
    /// available. A reader that needs per-field provenance uses it to
    /// decide whether a field came from the corpus or from a provider.
    stored_before_merge: Option<serde_json::Value>,
    /// The raw provider record (`{"crossref": ..}`, `{"datacite": ..}`,
    /// or `{"zenodo": ..}`) that was merged in. Lets the structured
    /// record reach provider-only fields such as ORCID, abstract,
    /// license and retraction on a cache hit without a second fetch.
    provider_record: Option<serde_json::Value>,
}

/// A valid cached metadata record and the instant its upstream lookup completed.
///
/// `retrieved_at` deliberately tracks local retrieval, not a publication,
/// deposit, or update date embedded in bibliographic metadata.
#[derive(Clone)]
pub struct CachedDoiMetadata {
    pub metadata: serde_json::Value,
    pub retrieved_at: Instant,
    pub stored_before_merge: Option<serde_json::Value>,
    pub provider_record: Option<serde_json::Value>,
}

impl CachedDoiMetadata {
    /// How long ago this process stored the record.
    /// The lookup line reads the same clock from the retrieval instant.
    #[allow(dead_code)]
    pub fn age(&self) -> Duration {
        self.retrieved_at.elapsed()
    }
}

impl DoiResponseCache {
    pub fn new(ttl_secs: u64) -> Self {
        Self::with_capacity(ttl_secs, DOI_CACHE_MAX_ENTRIES)
    }

    pub fn with_capacity(ttl_secs: u64, max_entries: usize) -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            ttl: Duration::from_secs(ttl_secs.max(60)),
            max_entries: max_entries.max(1),
        }
    }

    pub fn with_default_ttl() -> Self {
        Self::new(DOI_CACHE_TTL_SECS)
    }

    /// Return cached metadata and its local retrieval instant only when the
    /// embedded DOI normalizes to `key` inside the default (`stdio`) scope.
    #[allow(dead_code)]
    pub fn get_valid_with_timing(&self, requested_doi: &str) -> Option<CachedDoiMetadata> {
        self.get_valid_with_timing_for_scope(DEFAULT_CACHE_SCOPE, requested_doi)
    }

    /// Return cached metadata and its local retrieval instant for `scope` only
    /// when the embedded DOI normalizes to `requested_doi`.
    pub fn get_valid_with_timing_for_scope(
        &self,
        scope: &str,
        requested_doi: &str,
    ) -> Option<CachedDoiMetadata> {
        let doi_key = normalize_doi_token(requested_doi);
        let map_key = (scope.to_string(), doi_key.clone());
        let mut guard = self.inner.lock().ok()?;
        let slot = guard.get(&map_key)?.clone();
        if slot.retrieved_at.elapsed() > self.ttl {
            guard.remove(&map_key);
            return None;
        }
        if !metadata_doi_matches_json(&slot.metadata, &doi_key) {
            guard.remove(&map_key);
            return None;
        }
        Some(CachedDoiMetadata {
            metadata: slot.metadata,
            retrieved_at: slot.retrieved_at,
            stored_before_merge: slot.stored_before_merge,
            provider_record: slot.provider_record,
        })
    }

    /// Store only when identity matches the request key. Thin shim
    /// over [`put_full_if_identity_ok`] used where provenance for the
    /// pre-merge and provider sides is not kept.
    #[allow(dead_code)]
    pub fn put_if_identity_ok(
        &self,
        requested_doi: &str,
        meta: serde_json::Value,
    ) -> Option<Instant> {
        self.put_full_if_identity_ok(requested_doi, meta, None, None)
    }

    /// Store a full provenance tuple inside the default (`stdio`) scope.
    ///
    /// Refuses identity mismatches and uncorroborated partial journal
    /// articles (journal article missing `volume`, or missing both `issue`
    /// and `pages`/`eid`, when no live provider record corroborated it) so
    /// a transient corpus/provider gap is never pinned in the client cache.
    #[allow(dead_code)]
    pub fn put_full_if_identity_ok(
        &self,
        requested_doi: &str,
        meta: serde_json::Value,
        stored_before_merge: Option<serde_json::Value>,
        provider_record: Option<serde_json::Value>,
    ) -> Option<Instant> {
        self.put_full_if_identity_ok_for_scope(
            DEFAULT_CACHE_SCOPE,
            requested_doi,
            meta,
            stored_before_merge,
            provider_record,
        )
    }

    /// Store a full provenance tuple scoped to `scope` while enforcing the
    /// configured max-entry bound (pruning expired slots first, then the oldest
    /// entries).
    pub fn put_full_if_identity_ok_for_scope(
        &self,
        scope: &str,
        requested_doi: &str,
        meta: serde_json::Value,
        stored_before_merge: Option<serde_json::Value>,
        provider_record: Option<serde_json::Value>,
    ) -> Option<Instant> {
        let doi_key = normalize_doi_token(requested_doi);
        if !metadata_doi_matches_json(&meta, &doi_key)
            || (provider_record.is_none() && metadata_is_partial_article_json(&meta))
        {
            return None;
        }
        let retrieved_at = Instant::now();
        let map_key = (scope.to_string(), doi_key);
        if let Ok(mut guard) = self.inner.lock() {
            if !guard.contains_key(&map_key) && guard.len() >= self.max_entries {
                guard.retain(|_, slot| slot.retrieved_at.elapsed() <= self.ttl);
                while guard.len() >= self.max_entries {
                    let oldest_key = guard
                        .iter()
                        .min_by_key(|(_, slot)| slot.retrieved_at)
                        .map(|(key, _)| key.clone());
                    match oldest_key {
                        Some(key) => {
                            guard.remove(&key);
                        }
                        None => break,
                    }
                }
            }
            guard.insert(
                map_key,
                CacheSlot {
                    retrieved_at,
                    metadata: meta,
                    stored_before_merge,
                    provider_record,
                },
            );
            Some(retrieved_at)
        } else {
            None
        }
    }

    #[cfg(test)]
    pub fn len_for_test(&self) -> usize {
        self.inner.lock().map(|g| g.len()).unwrap_or(0)
    }
}

fn non_empty_meta_str<'a>(meta: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    meta.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// True when `meta` is a journal article with an incomplete bibliographic
/// locator: `volume` is absent, or both `issue` and `pages`/`eid` are absent.
///
/// Mirrors `ttech-cite`'s `metadata_is_partial_article` gate so the MCP client
/// cache does not pin volume-less or locator-less article rows over later
/// complete reads. A classic article such as *Nature* `187, 493-494` carries
/// `volume` and `pages` with no `issue`, so it is complete (`false`).
pub fn metadata_is_partial_article_json(meta: &serde_json::Value) -> bool {
    let is_article = non_empty_meta_str(meta, "entry_type").is_none_or(|entry_type| {
        entry_type.eq_ignore_ascii_case("article")
            || entry_type.eq_ignore_ascii_case("journal-article")
    });
    if !is_article || non_empty_meta_str(meta, "journal").is_none() {
        return false;
    }
    let has_volume = non_empty_meta_str(meta, "volume").is_some();
    let has_issue = non_empty_meta_str(meta, "issue").is_some();
    let has_pages =
        non_empty_meta_str(meta, "pages").is_some() || non_empty_meta_str(meta, "eid").is_some();
    !has_volume || (!has_issue && !has_pages)
}

/// Embedded `meta.doi` must normalize equal to `requested_key` (already normalized or not).
pub fn metadata_doi_matches_json(meta: &serde_json::Value, requested: &str) -> bool {
    let Some(d) = meta["doi"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    normalize_doi_token(d) == normalize_doi_token(requested)
}

/// Collect normalized DOIs + titles from a COLLECTION_GET-style JSON body.
pub fn collect_dois_from_collection_body(
    body: &serde_json::Value,
    dois: &mut HashSet<String>,
    titles: &mut HashMap<String, String>,
) {
    let entries = body["entries"]
        .as_array()
        .or_else(|| body["items"].as_array())
        .cloned()
        .unwrap_or_default();
    for entry in entries {
        if let Some(doi) = entry_doi(&entry) {
            let key = normalize_doi_token(&doi);
            dois.insert(key.clone());
            if let Some(t) = entry["metadata"]["title"]
                .as_str()
                .filter(|s| !s.is_empty())
            {
                titles.insert(key, t.to_string());
            }
        }
    }
}

pub fn read_only_concurrency() -> usize {
    std::env::var("OOKCITE_MCP_READ_CONCURRENCY")
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| (1..=64).contains(&n))
        .unwrap_or(READ_ONLY_BATCH_CONCURRENCY)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A blank item and a collection member are both skipped, so the
    /// position in `need_lookup` is not the position the user wrote. The
    /// item has to carry its own index or "[3]" names the wrong citation.
    #[test]
    fn need_lookup_carries_the_users_position() {
        let items: Vec<String> = vec![
            "10.1038/187493a0".into(),              // 0: a collection member, diverted
            "   ".into(),                           // 1: blank, skipped
            "10.1/first-lookup".into(),             // 2
            "Henkelman nudged elastic band".into(), // 3
        ];
        let mut members = HashSet::new();
        members.insert(normalize_doi_token("10.1038/187493a0"));
        let pf = plan_metered_batch(&items, &members, &HashMap::new(), None, false);
        assert_eq!(pf.need_lookup.len(), 2);
        assert_eq!(pf.need_lookup[0].index, 2);
        assert_eq!(pf.need_lookup[0].text, "10.1/first-lookup");
        assert_eq!(pf.need_lookup[1].index, 3);
        assert_eq!(
            pf.need_lookup[1].text, "Henkelman nudged elastic band",
            "the second lookup is the user's fourth citation, not their second"
        );
    }

    /// Items keep the order they were submitted in, so a caller that
    /// numbers the results by position numbers them the way the user
    /// listed them.
    #[test]
    fn need_lookup_keeps_the_submitted_order() {
        let items: Vec<String> = (0..5).map(|i| format!("10.1/test{i}")).collect();
        let pf = plan_metered_batch(&items, &HashSet::new(), &HashMap::new(), None, false);
        let order: Vec<usize> = pf.need_lookup.iter().map(|item| item.index).collect();
        assert_eq!(order, vec![0, 1, 2, 3, 4]);
    }

    /// Silence is the failure: 200 sent, 40 added, 0 duplicates is a
    /// successful-looking response missing 80% of a bibliography.
    #[test]
    fn a_short_batch_add_says_so() {
        let line = batch_add_shortfall_line(200, 40, 0, None);
        assert!(line.contains("160"), "{line}");
        assert!(line.contains("WARNING"), "{line}");

        let named = batch_add_shortfall_line(200, 40, 0, Some(160));
        assert!(named.contains("dropped 160"), "{named}");
    }

    /// Nothing to say when every entry is accounted for.
    #[test]
    fn a_complete_batch_add_says_nothing() {
        assert!(batch_add_shortfall_line(10, 7, 3, None).is_empty());
        assert!(batch_add_shortfall_line(10, 10, 0, Some(0)).is_empty());
        assert!(
            batch_add_shortfall_line(10, 12, 0, None).is_empty(),
            "a server that reports more than it was sent is not a shortfall"
        );
    }

    #[test]
    fn preflight_refuses_when_quota_too_low() {
        let items: Vec<String> = (0..5).map(|i| format!("10.1/test{i}")).collect();
        let q = MeQuota {
            plan: "free".into(),
            lookups_remaining: Some(2),
            lookups_limit: Some(60),
            ..Default::default()
        };
        let pf = plan_metered_batch(&items, &HashSet::new(), &HashMap::new(), Some(&q), true);
        assert!(pf.refuse_message.is_some());
        assert!(pf.need_lookup.is_empty());
        assert!(pf.refuse_message.unwrap().contains("REFUSED"));
    }

    #[test]
    fn preflight_proceeds_when_quota_ok() {
        let items = vec!["10.1038/187493a0".into(), "10.1/x".into()];
        let q = MeQuota {
            plan: "academic".into(),
            lookups_remaining: Some(100),
            lookups_limit: Some(20_000),
            ..Default::default()
        };
        let pf = plan_metered_batch(&items, &HashSet::new(), &HashMap::new(), Some(&q), true);
        assert!(pf.refuse_message.is_none());
        assert_eq!(pf.need_lookup.len(), 2);
    }

    #[test]
    fn membership_reduces_metered_count() {
        let items = vec!["10.1038/187493a0".into(), "10.1/need-lookup".into()];
        let mut members = HashSet::new();
        members.insert(normalize_doi_token("10.1038/187493a0"));
        let mut titles = HashMap::new();
        titles.insert(
            normalize_doi_token("10.1038/187493a0"),
            "Stimulated Optical Radiation in Ruby".into(),
        );
        let q = MeQuota {
            plan: "free".into(),
            lookups_remaining: Some(1),
            lookups_limit: Some(60),
            ..Default::default()
        };
        // 1 member + 1 need_lookup; remaining 1 → proceed
        let pf = plan_metered_batch(&items, &members, &titles, Some(&q), true);
        assert!(pf.refuse_message.is_none());
        assert_eq!(pf.need_lookup.len(), 1);
        assert_eq!(pf.members.len(), 1);
        // If remaining were 0, would refuse
        let q0 = MeQuota {
            plan: "free".into(),
            lookups_remaining: Some(0),
            lookups_limit: Some(60),
            ..Default::default()
        };
        let pf0 = plan_metered_batch(&items, &members, &titles, Some(&q0), true);
        assert!(pf0.refuse_message.is_some());
        assert!(pf0.need_lookup.is_empty());
        assert_eq!(pf0.members.len(), 1);
    }

    #[test]
    fn anon_soft_cap_refuses_large_batch() {
        let items: Vec<String> = (0..=crate::constants::ANON_BATCH_SOFT_CAP)
            .map(|i| format!("10.1/a{i}"))
            .collect();
        let pf = plan_metered_batch(&items, &HashSet::new(), &HashMap::new(), None, false);
        assert!(pf.refuse_message.is_some());
        assert!(pf.need_lookup.is_empty());
    }

    #[test]
    fn cache_identity_gate() {
        let cache = DoiResponseCache::new(600);
        let good = serde_json::json!({"doi": "10.1038/187493a0", "title": "Ruby"});
        let bad = serde_json::json!({"doi": "10.1/other", "title": "Wrong"});
        cache.put_if_identity_ok("10.1038/187493a0", good.clone());
        cache.put_if_identity_ok("10.1038/187493a0", bad);
        let got = cache.get_valid_with_timing("10.1038/187493a0").unwrap();
        assert_eq!(got.metadata["title"], "Ruby");
        assert!(got.age().as_secs() < 5);
        assert_eq!(cache.len_for_test(), 1);
    }

    #[test]
    fn cache_per_scope_isolation_and_capacity_eviction() {
        let cache = DoiResponseCache::with_capacity(600, 2);
        let first = serde_json::json!({"doi": "10.1038/187493a0", "title": "Ruby"});
        let second = serde_json::json!({"doi": "10.1038/187493a1", "title": "Sapphire"});
        let third = serde_json::json!({"doi": "10.1038/187493a2", "title": "Emerald"});

        cache.put_full_if_identity_ok_for_scope(
            "http:tenant-a",
            "10.1038/187493a0",
            first.clone(),
            None,
            None,
        );
        assert!(cache
            .get_valid_with_timing_for_scope("http:tenant-a", "10.1038/187493a0")
            .is_some());
        assert!(cache
            .get_valid_with_timing_for_scope("http:tenant-b", "10.1038/187493a0")
            .is_none());

        cache.put_full_if_identity_ok_for_scope(
            "http:tenant-b",
            "10.1038/187493a1",
            second,
            None,
            None,
        );
        assert_eq!(cache.len_for_test(), 2);

        cache.put_full_if_identity_ok_for_scope(
            "http:tenant-c",
            "10.1038/187493a2",
            third,
            None,
            None,
        );
        assert_eq!(cache.len_for_test(), 2);
        assert!(cache
            .get_valid_with_timing_for_scope("http:tenant-c", "10.1038/187493a2")
            .is_some());
    }

    #[test]
    fn metadata_doi_match_normalizes() {
        let meta = serde_json::json!({"doi": "DOI:10.1038/187493A0"});
        assert!(metadata_doi_matches_json(&meta, "10.1038/187493a0"));
        assert!(!metadata_doi_matches_json(&meta, "10.1/x"));
    }

    #[test]
    fn partial_article_cache_gate_rejects_missing_volume_or_missing_issue_and_pages() {
        let cache = DoiResponseCache::new(600);
        // Pages present, volume missing: must be rejected by the OR gate.
        let missing_volume = serde_json::json!({
            "doi": "10.1093/nar/gkaa1113",
            "entry_type": "article",
            "title": "The Gene Ontology resource",
            "journal": "Nucleic Acids Research",
            "pages": "D325-D334"
        });
        assert!(metadata_is_partial_article_json(&missing_volume));
        assert!(cache
            .put_if_identity_ok("10.1093/nar/gkaa1113", missing_volume)
            .is_none());
        assert_eq!(cache.len_for_test(), 0);

        // Volume present, both issue and pages/eid missing: must be rejected.
        let missing_locator = serde_json::json!({
            "doi": "10.1093/nar/gkaa1113",
            "entry_type": "article",
            "title": "The Gene Ontology resource",
            "journal": "Nucleic Acids Research",
            "volume": "49"
        });
        assert!(metadata_is_partial_article_json(&missing_locator));
        assert!(cache
            .put_if_identity_ok("10.1093/nar/gkaa1113", missing_locator)
            .is_none());

        // Classic Nature 187, 493-494 (volume + pages, no issue): complete and cached.
        let nature = serde_json::json!({
            "doi": "10.1038/187493a0",
            "entry_type": "article",
            "title": "Stimulated Optical Radiation in Ruby",
            "journal": "Nature",
            "volume": "187",
            "pages": "493-494"
        });
        assert!(!metadata_is_partial_article_json(&nature));
        assert!(cache
            .put_if_identity_ok("10.1038/187493a0", nature)
            .is_some());

        // Electronic-only article with volume + eid: complete and cached.
        let electronic = serde_json::json!({
            "doi": "10.1038/s41467-025-00001-x",
            "entry_type": "article",
            "title": "Electronic article",
            "journal": "Nature Communications",
            "volume": "16",
            "eid": "1234"
        });
        assert!(!metadata_is_partial_article_json(&electronic));
        assert!(cache
            .put_if_identity_ok("10.1038/s41467-025-00001-x", electronic)
            .is_some());

        // Non-article (book / software) is never gated by the journal-article predicate.
        let book = serde_json::json!({
            "doi": "10.1007/978-3-319-76526-6",
            "entry_type": "book",
            "title": "Handbook of Floating-Point Arithmetic",
            "journal": "Springer"
        });
        assert!(!metadata_is_partial_article_json(&book));
        assert!(cache
            .put_if_identity_ok("10.1007/978-3-319-76526-6", book)
            .is_some());

        // Live provider-corroborated ahead-of-print article still caches.
        let online_first = serde_json::json!({
            "doi": "10.5555/online.first.1",
            "entry_type": "journal-article",
            "title": "Ahead of print",
            "journal": "Fixtures Weekly"
        });
        assert!(cache
            .put_full_if_identity_ok(
                "10.5555/online.first.1",
                online_first,
                None,
                Some(serde_json::json!({"crossref": {"DOI": "10.5555/online.first.1"}})),
            )
            .is_some());
    }

    #[test]
    fn read_only_concurrency_band() {
        let n = READ_ONLY_BATCH_CONCURRENCY;
        assert!(
            (16..=20).contains(&n),
            "default concurrency {n} not in 16..=20"
        );
    }

    #[test]
    fn format_usage_report_includes_scoped_key_fields() {
        let out = format_usage_report(&serde_json::json!({
            "plan": "lab",
            "authenticated": true,
            "daily": { "limit": 100000, "remaining": 99500 },
            "monthly": serde_json::Value::Null,
            "scope": "collections_write",
            "daily_cap": 200,
            "daily_cap_remaining": 158,
            "workspace_id": "ws_femtolab"
        }));
        assert!(out.contains("API key scope: collections_write"), "{out}");
        assert!(
            out.contains("API key daily cap: 158 remaining of 200"),
            "{out}"
        );
        assert!(out.contains("Pinned workspace: ws_femtolab"), "{out}");
    }
}

#[cfg(test)]
mod unlimited_plan_tests {
    use super::*;

    fn usage(plan: &str, authenticated: bool, limit: u64, remaining: u64) -> String {
        format_usage_report(&serde_json::json!({
            "plan": plan,
            "authenticated": authenticated,
            "daily": {"limit": limit, "remaining": remaining}
        }))
    }

    #[test]
    fn an_unlimited_plan_reports_no_number_pair_and_no_cap_warning() {
        let report = usage("operator", true, u64::from(u32::MAX), u64::from(u32::MAX));
        assert!(report.contains("Plan: operator"), "{report}");
        assert!(report.contains("Daily lookups: unlimited"), "{report}");
        assert!(!report.contains("4294967295"), "{report}");
        assert!(!report.contains("remaining of"), "{report}");
        assert!(!report.contains("Near"), "{report}");
    }

    #[test]
    fn a_limit_above_the_sentinel_is_unlimited_too() {
        let report = usage("operator", true, 5_000_000_000, 5_000_000_000);
        assert!(report.contains("Daily lookups: unlimited"), "{report}");
        assert!(!report.contains("Near"), "{report}");
    }

    #[test]
    fn a_normal_plan_keeps_its_numbers() {
        let report = usage("business", true, 20_000, 42);
        assert!(
            report.contains("Daily lookups: 42 remaining of 20000"),
            "{report}"
        );
        assert!(report.contains("(42/20000)"), "{report}");
        let roomy = usage("business", true, 20_000, 15_000);
        assert!(
            roomy.contains("Daily lookups: 15000 remaining of 20000"),
            "{roomy}"
        );
        assert!(!roomy.contains("Near"), "{roomy}");
    }

    #[test]
    fn the_warning_starts_at_eighty_percent_used() {
        assert!(usage("free", true, 20, 4).contains("(4/20)"));
        assert!(!usage("free", true, 20, 5).contains("Near"));
        assert!(usage("free", true, 20, 0).contains("(0/20)"));
    }

    #[test]
    fn a_large_limit_below_the_sentinel_still_warns_at_the_edge() {
        let at_edge = usage("big", true, 4_000_000_000, 800_000_000);
        assert!(at_edge.contains("(800000000/4000000000)"), "{at_edge}");
        let past_edge = usage("big", true, 4_000_000_000, 800_000_001);
        assert!(!past_edge.contains("Near"), "{past_edge}");
    }

    #[test]
    fn a_zero_limit_prints_its_numbers_and_no_warning() {
        let report = usage("free", true, 0, 0);
        assert!(
            report.contains("Daily lookups: 0 remaining of 0"),
            "{report}"
        );
        assert!(!report.contains("Near"), "{report}");
    }

    #[test]
    fn an_anonymous_plan_keeps_its_wording() {
        let report = usage("anonymous", false, 60, 59);
        assert!(
            report.contains("Authenticated: no (anonymous IP limits apply)"),
            "{report}"
        );
        assert!(
            report.contains("Daily lookups: 59 remaining of 60"),
            "{report}"
        );
        assert!(!report.contains("Near"), "{report}");
    }

    #[test]
    fn a_missing_daily_block_is_not_reported() {
        let report = format_usage_report(&serde_json::json!({"plan": "free"}));
        assert!(report.contains("Daily lookups: not reported"), "{report}");
    }

    #[test]
    fn quota_counts_clamp_instead_of_wrapping() {
        let quota = MeQuota::from_json(&serde_json::json!({
            "plan": "x",
            "lookups_remaining": 5_000_000_000u64,
            "lookups_limit": -3
        }));
        assert_eq!(quota.lookups_remaining, Some(u32::MAX));
        assert_eq!(quota.lookups_limit, Some(0));
        let exact = MeQuota::from_json(&serde_json::json!({
            "plan": "operator",
            "lookups_remaining": 4_294_967_295u64,
            "lookups_limit": 4_294_967_295u64
        }));
        assert_eq!(exact.lookups_remaining, Some(u32::MAX));
        assert!(exact.is_unlimited());
        let plain = MeQuota::from_json(&serde_json::json!({
            "plan": "free",
            "lookups_remaining": 7,
            "lookups_limit": 60
        }));
        assert_eq!(plain.lookups_remaining, Some(7));
        assert!(!plain.is_unlimited());
        let blank =
            MeQuota::from_json(&serde_json::json!({"plan": "free", "lookups_remaining": "7"}));
        assert_eq!(blank.lookups_remaining, None);
        assert!(!blank.is_unlimited());
    }

    #[test]
    fn an_unlimited_plan_is_never_refused_on_quota() {
        let items: Vec<String> = (0..5).map(|i| format!("10.1/unlimited{i}")).collect();
        for remaining in [u32::MAX, 0] {
            let quota = MeQuota {
                plan: "operator".into(),
                lookups_remaining: Some(remaining),
                lookups_limit: Some(u32::MAX),
                ..Default::default()
            };
            let plan =
                plan_metered_batch(&items, &HashSet::new(), &HashMap::new(), Some(&quota), true);
            assert!(plan.refuse_message.is_none(), "remaining {remaining}");
            assert_eq!(plan.need_lookup.len(), 5);
        }
    }

    #[test]
    fn a_metered_plan_is_still_refused_when_the_batch_does_not_fit() {
        let items: Vec<String> = (0..5).map(|i| format!("10.1/metered{i}")).collect();
        let quota = MeQuota {
            plan: "free".into(),
            lookups_remaining: Some(4),
            lookups_limit: Some(60),
            ..Default::default()
        };
        let plan = plan_metered_batch(&items, &HashSet::new(), &HashMap::new(), Some(&quota), true);
        assert!(plan.refuse_message.unwrap().contains("only 4 remaining"));
        let fits = MeQuota {
            lookups_remaining: Some(5),
            ..quota
        };
        let plan = plan_metered_batch(&items, &HashSet::new(), &HashMap::new(), Some(&fits), true);
        assert!(plan.refuse_message.is_none());
    }
}
