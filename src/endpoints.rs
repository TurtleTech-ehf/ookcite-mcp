//! Single source of truth for every HTTP endpoint the MCP server calls.
//!
//! Account routes are checked against the encrypted OpenAPI contract.
//! The citation route has a separate public binary contract.
//!
//! Tools must construct URLs via [`Endpoint::url`] / [`Endpoint::method`],
//! never via string literals.

#[derive(Debug, Clone, Copy)]
pub struct Endpoint {
    pub method: &'static str,
    /// Path template using OpenAPI `{name}` placeholders.
    pub path: &'static str,
}

impl Endpoint {
    pub const fn new(method: &'static str, path: &'static str) -> Self {
        Self { method, path }
    }

    /// Substitute `{name}` placeholders with URL-encoded values.
    /// Panics if `path` references a placeholder not provided in `params`,
    /// or if `params` has unused entries -- both are programmer errors that
    /// must surface immediately, not at runtime.
    pub fn render(&self, params: &[(&str, &str)]) -> String {
        let mut out = self.path.to_string();
        for (name, value) in params {
            let placeholder = format!("{{{name}}}");
            assert!(
                out.contains(&placeholder),
                "Endpoint {} has no placeholder named {{{}}}; check `endpoints.rs`",
                self.path,
                name
            );
            out = out.replace(&placeholder, &urlencoding::encode(value));
        }
        assert!(
            !out.contains('{'),
            "Endpoint {} still has unfilled placeholders after substitution: {}",
            self.path,
            out
        );
        out
    }

    /// Render a full URL by joining `api_base` and the substituted path.
    /// Use this in spawned tasks where a `&Server` is not available.
    pub fn url(&self, api_base: &str, params: &[(&str, &str)]) -> String {
        format!("{api_base}{}", self.render(params))
    }
}

/// The public contract in `contract/citation.bin` covers this route.
pub const CITATIONS: Endpoint = Endpoint::new("POST", "/api/citations");
pub const HEALTH: Endpoint = Endpoint::new("GET", "/api/health");
pub const ME: Endpoint = Endpoint::new("GET", "/api/v1/me");
pub const ME_USAGE: Endpoint = Endpoint::new("GET", "/api/v1/me/usage");

// --- Collections ---
pub const COLLECTIONS_LIST: Endpoint = Endpoint::new("GET", "/api/v1/collections");
pub const COLLECTIONS_CREATE: Endpoint = Endpoint::new("POST", "/api/v1/collections");
pub const COLLECTION_GET: Endpoint = Endpoint::new("GET", "/api/v1/collections/{id}");
pub const COLLECTION_UPDATE: Endpoint = Endpoint::new("PATCH", "/api/v1/collections/{id}");
pub const COLLECTION_DELETE: Endpoint = Endpoint::new("DELETE", "/api/v1/collections/{id}");
pub const COLLECTION_ENTRIES_ADD: Endpoint =
    Endpoint::new("POST", "/api/v1/collections/{id}/entries");
pub const COLLECTION_ENTRIES_BATCH: Endpoint =
    Endpoint::new("POST", "/api/v1/collections/{id}/entries/batch");
pub const COLLECTION_ENTRY_REMOVE: Endpoint =
    Endpoint::new("DELETE", "/api/v1/collections/{id}/entries/{eid}");
pub const COLLECTION_ENTRY_METADATA: Endpoint =
    Endpoint::new("PUT", "/api/v1/collections/{id}/entries/{eid}/metadata");
pub const COLLECTION_ENTRY_MERGE: Endpoint =
    Endpoint::new("POST", "/api/v1/collections/{id}/entries/{eid}/merge");
pub const COLLECTION_EXPORT_BIB: Endpoint =
    Endpoint::new("GET", "/api/v1/collections/{id}/export.bib");
pub const COLLECTION_IMPORT: Endpoint = Endpoint::new("POST", "/api/v1/collections/{id}/import");
pub const COLLECTION_TAGS: Endpoint = Endpoint::new("PATCH", "/api/v1/collections/{id}/tags");
pub const COLLECTION_CHECK_DUPLICATES: Endpoint =
    Endpoint::new("POST", "/api/v1/collections/{id}/check-duplicates");
pub const COLLECTION_REORDER: Endpoint = Endpoint::new("PATCH", "/api/v1/collections/{id}/reorder");
pub const COLLECTION_SHARE: Endpoint = Endpoint::new("POST", "/api/v1/collections/{id}/share");
pub const COLLECTION_UNSHARE: Endpoint = Endpoint::new("DELETE", "/api/v1/collections/{id}/share");
pub const COLLECTIONS_MERGE: Endpoint = Endpoint::new("POST", "/api/v1/collections/merge");
pub const COLLECTIONS_BATCH_MOVE: Endpoint =
    Endpoint::new("POST", "/api/v1/collections/batch-move");
pub const SHARED_GET: Endpoint = Endpoint::new("GET", "/api/v1/shared/{token}");

// --- Utilities ---
pub const JOURNAL_EXPAND: Endpoint = Endpoint::new("POST", "/api/v1/journal/expand");

// --- ORCID ---
pub const ORCID_SEARCH: Endpoint = Endpoint::new("GET", "/api/v1/orcid/search");
pub const ORCID_PROFILE: Endpoint = Endpoint::new("GET", "/api/v1/orcid/{orcid_id}");
pub const INGEST_ORCID: Endpoint = Endpoint::new("POST", "/api/v1/ingest/orcid");

/// Cite proxies this to the dashboard save inbox. The body is CSL-JSON for
/// the signed-in user. It never carries a user id or a library key.
///
/// Kept out of [`ALL`] until `./contract/regen.sh` encrypts a spec that
/// declares this path. `tests/api_contract.rs` checks [`ALL`] when
/// `OOKCITE_CONTRACT_KEY` is set, and skips when the key is unset.
pub const RIDLEY_INBOX: Endpoint = Endpoint::new("POST", "/api/v1/ridley/libraries/{id}/inbox");

/// The Ridley libraries the caller can see. Cite accepts an API key or a
/// session bearer and asks the dashboard on the caller's behalf. Kept out of
/// [`ALL`] until `./contract/regen.sh` encrypts a spec that declares it.
pub const RIDLEY_LIBRARIES: Endpoint = Endpoint::new("GET", "/api/v1/ridley/libraries");

/// Local-corpus retraction, withdrawal, correction, and expression-of-concern
/// flags for up to 32 identifiers per request. Kept out of [`ALL`] until
/// `./contract/regen.sh` encrypts a spec that declares this path.
pub const LIBRARY_FLAGS: Endpoint = Endpoint::new("GET", "/api/v1/library/flags");

// --- Scoped key balance & shared lab workspaces (Lab plan) ---
pub const API_KEY_BALANCE: Endpoint = Endpoint::new("GET", "/api/v1/key");
pub const WORKSPACES_LIST: Endpoint = Endpoint::new("GET", "/api/v1/workspaces");
pub const WORKSPACES_CREATE: Endpoint = Endpoint::new("POST", "/api/v1/workspaces");
pub const WORKSPACE_GET: Endpoint = Endpoint::new("GET", "/api/v1/workspaces/{wid}");
pub const WORKSPACE_INVITES_CREATE: Endpoint =
    Endpoint::new("POST", "/api/v1/workspaces/{wid}/invites");
pub const WORKSPACE_INVITE_ACCEPT: Endpoint =
    Endpoint::new("POST", "/api/v1/workspaces/invites/{token}/accept");
pub const WORKSPACE_MEMBER_ROLE: Endpoint =
    Endpoint::new("PATCH", "/api/v1/workspaces/{wid}/members/{username}");
pub const WORKSPACE_MEMBER_REMOVE: Endpoint =
    Endpoint::new("DELETE", "/api/v1/workspaces/{wid}/members/{username}");
pub const WORKSPACE_COLLECTIONS_LIST: Endpoint =
    Endpoint::new("GET", "/api/v1/workspaces/{wid}/collections");
pub const WORKSPACE_COLLECTIONS_CREATE: Endpoint =
    Endpoint::new("POST", "/api/v1/workspaces/{wid}/collections");
pub const WORKSPACE_COLLECTION_GET: Endpoint =
    Endpoint::new("GET", "/api/v1/workspaces/{wid}/collections/{cid}");
pub const WORKSPACE_COLLECTION_ENTRIES_ADD: Endpoint =
    Endpoint::new("POST", "/api/v1/workspaces/{wid}/collections/{cid}/entries");
pub const WORKSPACE_COLLECTION_ENTRIES_BATCH: Endpoint = Endpoint::new(
    "POST",
    "/api/v1/workspaces/{wid}/collections/{cid}/entries/batch",
);
pub const WORKSPACE_COLLECTION_IMPORT: Endpoint =
    Endpoint::new("POST", "/api/v1/workspaces/{wid}/collections/{cid}/import");
pub const WORKSPACE_COLLECTION_EXPORT_BIB: Endpoint = Endpoint::new(
    "GET",
    "/api/v1/workspaces/{wid}/collections/{cid}/export.bib",
);

/// Tools already call these. They join [`ALL`] after `./contract/regen.sh`.
pub const CONTRACT_AFTER_REGEN: &[Endpoint] = &[
    RIDLEY_INBOX,
    RIDLEY_LIBRARIES,
    LIBRARY_FLAGS,
    API_KEY_BALANCE,
    WORKSPACES_LIST,
    WORKSPACES_CREATE,
    WORKSPACE_GET,
    WORKSPACE_INVITES_CREATE,
    WORKSPACE_INVITE_ACCEPT,
    WORKSPACE_MEMBER_ROLE,
    WORKSPACE_MEMBER_REMOVE,
    WORKSPACE_COLLECTIONS_LIST,
    WORKSPACE_COLLECTIONS_CREATE,
    WORKSPACE_COLLECTION_GET,
    WORKSPACE_COLLECTION_ENTRIES_ADD,
    WORKSPACE_COLLECTION_ENTRIES_BATCH,
    WORKSPACE_COLLECTION_IMPORT,
    WORKSPACE_COLLECTION_EXPORT_BIB,
];

/// Endpoints checked against `contract/openapi.json.age`.
pub const ALL: &[Endpoint] = &[
    HEALTH,
    ME,
    ME_USAGE,
    COLLECTIONS_LIST,
    COLLECTIONS_CREATE,
    COLLECTION_GET,
    COLLECTION_UPDATE,
    COLLECTION_DELETE,
    COLLECTION_ENTRIES_ADD,
    COLLECTION_ENTRIES_BATCH,
    COLLECTION_ENTRY_REMOVE,
    COLLECTION_ENTRY_METADATA,
    COLLECTION_ENTRY_MERGE,
    COLLECTION_EXPORT_BIB,
    COLLECTION_IMPORT,
    COLLECTION_TAGS,
    COLLECTION_CHECK_DUPLICATES,
    COLLECTION_REORDER,
    COLLECTION_SHARE,
    COLLECTION_UNSHARE,
    COLLECTIONS_MERGE,
    COLLECTIONS_BATCH_MOVE,
    SHARED_GET,
    JOURNAL_EXPAND,
    ORCID_SEARCH,
    ORCID_PROFILE,
    INGEST_ORCID,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_substitutes_placeholders() {
        assert_eq!(
            COLLECTION_GET.render(&[("id", "abc-123")]),
            "/api/v1/collections/abc-123"
        );
    }

    #[test]
    fn render_url_encodes_values() {
        assert_eq!(
            SHARED_GET.render(&[("token", "a b/c")]),
            "/api/v1/shared/a%20b%2Fc"
        );
    }

    #[test]
    fn render_handles_two_placeholders() {
        assert_eq!(
            COLLECTION_ENTRY_REMOVE.render(&[("id", "col1"), ("eid", "ent2")]),
            "/api/v1/collections/col1/entries/ent2"
        );
    }

    #[test]
    #[should_panic(expected = "no placeholder named")]
    fn render_panics_on_unknown_placeholder() {
        COLLECTION_GET.render(&[("nope", "x")]);
    }

    #[test]
    #[should_panic(expected = "still has unfilled placeholders")]
    fn render_panics_on_missing_substitution() {
        COLLECTION_GET.render(&[]);
    }

    #[test]
    fn the_save_inbox_endpoint_waits_for_the_encrypted_contract() {
        assert!(CONTRACT_AFTER_REGEN.iter().any(|endpoint| {
            endpoint.method == RIDLEY_INBOX.method && endpoint.path == RIDLEY_INBOX.path
        }));
        assert!(ALL.iter().all(|endpoint| {
            endpoint.method != RIDLEY_INBOX.method || endpoint.path != RIDLEY_INBOX.path
        }));
    }

    #[test]
    fn the_library_list_endpoint_waits_for_the_encrypted_contract() {
        assert_eq!(RIDLEY_LIBRARIES.method, "GET");
        assert_eq!(RIDLEY_LIBRARIES.render(&[]), "/api/v1/ridley/libraries");
        assert!(CONTRACT_AFTER_REGEN.iter().any(|endpoint| {
            endpoint.method == RIDLEY_LIBRARIES.method && endpoint.path == RIDLEY_LIBRARIES.path
        }));
        assert!(ALL
            .iter()
            .all(|endpoint| endpoint.path != RIDLEY_LIBRARIES.path));
    }

    #[test]
    fn all_endpoints_have_unique_method_path_pairs() {
        let mut seen = std::collections::HashSet::new();
        assert_eq!(CITATIONS.method, "POST");
        assert_eq!(CITATIONS.render(&[]), "/api/citations");
        assert!(seen.insert((CITATIONS.method, CITATIONS.path)));
        for ep in ALL {
            assert!(
                seen.insert((ep.method, ep.path)),
                "duplicate endpoint in ALL: {} {}",
                ep.method,
                ep.path
            );
        }
        for ep in CONTRACT_AFTER_REGEN {
            assert!(
                seen.insert((ep.method, ep.path)),
                "duplicate or overlapping endpoint in CONTRACT_AFTER_REGEN: {} {}",
                ep.method,
                ep.path
            );
        }
    }

    #[test]
    fn workspace_endpoints_percent_encode_path_segments() {
        assert_eq!(
            WORKSPACE_GET.render(&[("wid", "ws/1 2")]),
            "/api/v1/workspaces/ws%2F1%202"
        );
        assert_eq!(
            WORKSPACE_INVITE_ACCEPT.render(&[("token", "ws-invite|tok123")]),
            "/api/v1/workspaces/invites/ws-invite%7Ctok123/accept"
        );
        assert_eq!(
            WORKSPACE_MEMBER_ROLE.render(&[("wid", "ws_1"), ("username", "bob/admin?x")]),
            "/api/v1/workspaces/ws_1/members/bob%2Fadmin%3Fx"
        );
        assert_eq!(
            WORKSPACE_COLLECTION_EXPORT_BIB.render(&[("wid", "ws_1"), ("cid", "col#2")]),
            "/api/v1/workspaces/ws_1/collections/col%232/export.bib"
        );
    }
}
