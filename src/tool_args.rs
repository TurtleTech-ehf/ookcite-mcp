//! MCP tool argument types (JSON schema via schemars).

use serde::Deserialize;

/// Fields of a citation the caller is asserting. Empty means the check is
/// only that the identifier exists.
#[derive(Debug, Clone, Default, Deserialize, schemars::JsonSchema)]
pub struct BibliographicClaim {
    /// Title as published, not a paraphrase.
    #[serde(default)]
    pub title: Option<String>,
    /// Family names. "Voth", "Voth, Gregory A.", and "Gregory A. Voth" are the same claim.
    #[serde(default)]
    pub authors: Option<Vec<String>>,
    /// Publication year.
    #[serde(default)]
    pub year: Option<i32>,
    /// Journal or container. Abbreviations such as "J. Chem. Phys." are compared with the full name.
    #[serde(default)]
    pub journal: Option<String>,
    /// Volume.
    #[serde(default)]
    pub volume: Option<String>,
    /// Issue.
    #[serde(default)]
    pub issue: Option<String>,
    /// First page or a page range (e.g. "7749" or "7749-7760").
    #[serde(default)]
    pub pages: Option<String>,
}

impl BibliographicClaim {
    pub fn is_empty(&self) -> bool {
        self.title.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.authors.as_ref().is_none_or(|names| names.is_empty())
            && self.year.is_none()
            && self.journal.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.volume.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.issue.as_deref().is_none_or(|s| s.trim().is_empty())
            && self.pages.as_deref().is_none_or(|s| s.trim().is_empty())
    }
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct DoiArgs {
    /// DOI to validate (e.g. "10.1038/187493a0")
    pub doi: String,
    /// Bibliographic claim. Pass every field the citation states.
    /// VALID means each supplied field agrees. A disagreement is MISMATCH.
    #[serde(flatten)]
    #[schemars(flatten)]
    pub claim: BibliographicClaim,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct IsbnArgs {
    /// ISBN to look up (e.g. "978-0-521-85629-7")
    pub isbn: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReverseArgs {
    /// Free-text search: DOI, ISBN, author name, title, journal, or any combination (e.g. "Goswami JCTC 2026", "Einstein relativity 1905")
    pub text: String,
    /// Optional author name to filter/boost results (e.g. "Goswami")
    #[serde(default)]
    pub author: Option<String>,
    /// Optional journal name to filter/boost results (e.g. "MethodsX", "JCTC")
    #[serde(default)]
    pub journal: Option<String>,
    /// Optional publication year to filter/boost results (e.g. 2026)
    #[serde(default)]
    pub year: Option<i32>,
    /// Optional ORCID ID to filter/boost results by author's ORCID (e.g. "0000-0002-1234-5678")
    #[serde(default)]
    pub orcid: Option<String>,
    /// When true, allow live upstream provider queries in addition to the local corpus.
    #[serde(default)]
    pub use_live_queries: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ParseCitationsArgs {
    /// Raw bibliography text (can contain multiple citations separated by newlines or numbered)
    pub text: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct DebugResolveArgs {
    /// Citation text to debug (free-text query)
    pub text: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FormatArgs {
    /// DOI of the paper
    pub doi: String,
    /// CSL style (default: "apa"). Options: apa, ieee, chicago-author-date, mla, nature, vancouver, etc.
    #[serde(default = "default_style")]
    pub style: String,
    /// CSL locale (default: "en-US"). Only used when `format` is `csl` or `both`. Examples: "en-GB", "de-DE", "fr-FR".
    #[serde(default = "default_locale")]
    pub locale: String,
    /// Output format: `csl` (default, in-text + bibliography text), `bibtex` (one @-entry), `ris` (one RIS record), or `both` (CSL text plus the BibTeX entry).
    #[serde(default = "default_format")]
    pub format: String,
}
pub fn default_style() -> String {
    "apa".into()
}
pub fn default_locale() -> String {
    "en-US".into()
}
pub fn default_format() -> String {
    "csl".into()
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct VerifyArgs {
    /// List of DOIs to verify.
    pub dois: Vec<String>,
    /// Claims parallel to `dois`. Omit, or leave an element empty, to only check that the DOI exists.
    /// A disagreement with the resolved record is MISMATCH, not VALID.
    #[serde(default)]
    pub claims: Vec<BibliographicClaim>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct AuditBibliographyArgs {
    /// Manuscript bibliography in BibTeX. Each entry is checked in order. A DOI comes from the `doi` field, or from a `url` that is a doi.org link. Entries without a DOI are reported and not guessed.
    pub content: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BatchArgs {
    /// Citation strings to resolve (one per entry)
    pub citations: Vec<String>,
    /// CSL style for formatting
    #[serde(default = "default_style")]
    pub style: String,
    /// CSL locale (BCP-47) that the format API uses to localise
    /// punctuation and author/year joining. Defaults to en-US. Pass
    /// fr-FR, de-DE, ja-JP, ... when the formatted output should be in
    /// that language.
    #[serde(default = "default_locale")]
    pub locale: String,
    /// When true, allow live upstream provider queries in addition to the local corpus.
    #[serde(default)]
    pub use_live_queries: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct StyleSearchArgs {
    /// Query to search for a CSL style (e.g., "american chemical society", "apa", "ieee")
    pub query: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GroupCiteArgs {
    /// List of DOIs to group into a single in-text citation
    pub dois: Vec<String>,
    /// CSL style (default: "apa")
    #[serde(default = "default_style")]
    pub style: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListCollectionsArgs {}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveToRidleyArgs {
    /// Ridley library id (26-character ULID) from the library picker.
    pub library_id: String,
    /// CSL-JSON object for one paper. The Ridley client writes this into the library.
    pub csl: serde_json::Value,
    /// Stable source reference, usually the DOI.
    pub source_ref: String,
    /// Caller-chosen idempotency key. The same key returns the same queued row.
    pub idempotency_key: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct AddToCollectionArgs {
    /// Collection name (creates if doesn't exist)
    pub collection: String,
    /// DOI, ISBN, or free-text search to find the paper to add
    pub query: String,
    /// When true, allow live upstream provider queries in addition to the local corpus.
    #[serde(default)]
    pub use_live_queries: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ExportCollectionArgs {
    /// Collection name to export
    pub collection: String,
    /// `bib` (default) for a `.bib` file, `csl` for formatted bibliography text, or a CSL style id (`apa`, `ieee`, …)
    #[serde(default = "default_export_format")]
    pub format: String,
    /// CSL style when `format` is `csl` (default: "apa")
    #[serde(default = "default_style")]
    pub style: String,
    /// CSL locale (BCP-47) for the formatted output. Defaults to en-US.
    /// Only consulted when `format` is `csl` or a CSL style id.
    #[serde(default = "default_locale")]
    pub locale: String,
    /// How a software record is written in BibTeX: `software` (default) or `misc` (with `howpublished`)
    #[serde(default = "default_software_entry")]
    pub software_entry: String,
    /// Where an article number goes: `eid` (default), `pages` (for styles such as elsarticle-num that ignore `eid`), or `note`
    #[serde(default = "default_eid_as")]
    pub eid_as: String,
    /// Lay the local override file of this collection over the server record (default true)
    #[serde(default = "default_true")]
    pub local_overrides: bool,
    /// Fill empty fields of an imported source entry from the resolver. Default off.
    /// A field the source already has is never replaced.
    #[serde(default)]
    pub enrich: bool,
}
pub fn default_eid_as() -> String {
    "eid".into()
}

pub fn default_export_format() -> String {
    "bib".into()
}

pub fn default_software_entry() -> String {
    "software".into()
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct SearchCollectionArgs {
    /// Collection name to search within
    pub collection: String,
    /// Search query (matches title, author, journal)
    pub query: String,
}

// --- Phase 1: High-value new tools ---

#[derive(Deserialize, schemars::JsonSchema)]
pub struct HealthCheckArgs {}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ImportBibliographyArgs {
    /// Collection name. Omit for a small plaintext paste: resolve and return `.bib` with no API key. BibTeX/RIS file import still needs a collection and a key.
    #[serde(default)]
    pub collection: Option<String>,
    /// Bibliography content: BibTeX, RIS, or a pasted plaintext citation list
    pub content: String,
    /// `auto` (default), `bibtex`, `ris`, or `plaintext`
    #[serde(default = "default_import_format")]
    pub format: String,
    /// Optional CSL style; when set, plaintext import also returns formatted bibliography text
    #[serde(default)]
    pub style: Option<String>,
    /// CSL locale (BCP-47) for the formatted output when `style` is set.
    /// Defaults to en-US.
    #[serde(default = "default_locale")]
    pub locale: String,
}
pub fn default_import_format() -> String {
    "auto".into()
}
pub fn default_bibtex() -> String {
    "bibtex".into()
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct CheckDuplicatesArgs {
    /// Collection name to check within
    pub collection: String,
    /// DOI or free-text query to check for duplicates
    pub query: String,
    /// When true, allow live upstream provider queries in addition to the local corpus.
    #[serde(default)]
    pub use_live_queries: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BatchAddArgs {
    /// Collection name (creates if doesn't exist)
    pub collection: String,
    /// List of DOIs or free-text queries to resolve and add
    pub queries: Vec<String>,
    /// When true, allow live upstream provider queries in addition to the local corpus.
    #[serde(default)]
    pub use_live_queries: bool,
}

// --- Phase 2: Collection management ---

#[derive(Deserialize, schemars::JsonSchema)]
pub struct DeleteCollectionArgs {
    /// Collection name to delete
    pub collection: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct UpdateCollectionArgs {
    /// Current collection name
    pub collection: String,
    /// New name (optional)
    #[serde(default)]
    pub name: Option<String>,
    /// New description (optional)
    #[serde(default)]
    pub description: Option<String>,
    /// New default CSL style (optional)
    #[serde(default)]
    pub default_style: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RemoveFromCollectionArgs {
    /// Collection name
    pub collection: String,
    /// Entry to remove: opaque entry id from search_collection, `doi:10.x/y`, or bare DOI
    pub entry_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct UpdateTagsArgs {
    /// Collection name
    pub collection: String,
    /// New tag list (replaces existing tags)
    pub tags: Vec<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ReorderCollectionArgs {
    /// Collection name
    pub collection: String,
    /// Ordered list of entry IDs
    pub entry_ids: Vec<String>,
}

// --- Phase 3: Sharing and bulk ops ---

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ShareCollectionArgs {
    /// Collection name to share
    pub collection: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct UnshareCollectionArgs {
    /// Collection name to unshare
    pub collection: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct MergeCollectionsArgs {
    /// Collection names to merge (first becomes target)
    pub collections: Vec<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BatchMoveArgs {
    /// Source collection name
    pub source: String,
    /// Target collection name
    pub target: String,
    /// Entry IDs to move
    pub entry_ids: Vec<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ViewSharedArgs {
    /// Share token from a shared collection URL
    pub share_token: String,
}

// --- New utility tools ---

#[derive(Deserialize, schemars::JsonSchema)]
pub struct GenerateCitationKeysArgs {
    /// List of DOIs to generate citation keys for
    pub dois: Vec<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ExpandJournalArgs {
    /// Journal abbreviation to expand (e.g. "JACS", "J. Am. Chem. Soc.")
    pub abbreviation: String,
}

// --- Quota, styles, and batch resolve ---

#[derive(Deserialize, schemars::JsonSchema)]
pub struct UsageArgs {}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct ListStylesArgs {
    /// Pagination offset into the style list (default: 0)
    #[serde(default)]
    pub offset: u32,
    /// Maximum styles to return in this page (default: 50)
    #[serde(default = "default_style_page")]
    pub limit: u32,
}
pub fn default_style_page() -> u32 {
    50
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct BatchResolveArgs {
    /// Citation strings to resolve, one per entry (maximum 50 per call)
    pub citations: Vec<String>,
    /// When true, allow live upstream provider queries in addition to the local corpus.
    #[serde(default)]
    pub use_live_queries: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct NormalizeBibliographyArgs {
    /// Raw BibTeX or RIS content to re-render as canonical BibTeX
    pub content: String,
    /// Input format: "bibtex" or "ris" (default: "bibtex")
    #[serde(default = "default_bibtex")]
    pub format: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnhancedSearchArgs {
    /// Search query text (title words, author names, topic, or a full citation string). Pass "*" when only the filters matter (e.g. "every work in Nature since 2026-10-01").
    pub q: String,
    /// Maximum matches to return (default: 20)
    #[serde(default = "default_enhanced_limit")]
    pub limit: u32,
    /// Offset into the ranked match list (default: 0)
    #[serde(default)]
    pub offset: u32,
    /// When true, include the aggregated author facet (name, count, publication years)
    #[serde(default)]
    pub include_authors: bool,
    /// When true, include the aggregated category/topic facet
    #[serde(default)]
    pub include_categories: bool,
    /// When true, include aggregate citation statistics over the whole result set
    #[serde(default)]
    pub include_citation_stats: bool,
    /// Keep only works first indexed on or after this date. ISO date (YYYY-MM-DD) or ISO-8601 instant. Use this for a related-work watch: "new since the last run".
    #[serde(default)]
    pub created_after: Option<String>,
    /// Keep only works whose published date is on or after this date. ISO date or ISO-8601 instant. Use this for a topic watch that follows embargoes.
    #[serde(default)]
    pub published_after: Option<String>,
    /// Keep only works in this container (journal name, book series, or conference). Compared after the same abbreviation expansion validate_doi uses.
    #[serde(default)]
    pub container: Option<String>,
    /// Keep only DOIs whose prefix is this value (e.g. "10.1038" for Nature). Trailing slash is ignored.
    #[serde(default)]
    pub doi_prefix: Option<String>,
    /// Order the matches. "relevance" (default, lexical rank) or "date" (newest first by published date, then indexed date).
    #[serde(default)]
    pub sort: Option<String>,
}
pub fn default_enhanced_limit() -> u32 {
    20
}

// --- ORCID ---

#[derive(Deserialize, schemars::JsonSchema)]
pub struct OrcidSearchArgs {
    /// Author name as free text (e.g. "Rohit Goswami", "Goswami, R.")
    #[serde(default)]
    pub author: Option<String>,
    /// Affiliation hint: institution name or acronym (e.g. "EPFL", "University of Iceland")
    #[serde(default)]
    pub affiliation: Option<String>,
    /// ORCID ID; when given it overrides the author and affiliation filters
    #[serde(default)]
    pub orcid: Option<String>,
    /// Maximum profiles to return (default 10, server caps at 50)
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct OrcidProfileArgs {
    /// ORCID ID to look up (e.g. "0000-0002-2393-8056")
    pub orcid_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct IngestOrcidArgs {
    /// ORCID identifier or profile URL (e.g. "0000-0002-2393-8056")
    pub orcid: String,
    /// When true, enrich works that carry a DOI with CrossRef metadata (default: true)
    #[serde(default = "default_true")]
    pub enrich_via_crossref: bool,
}
pub fn default_true() -> bool {
    true
}

// --- Entry-level collection edits ---

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct UpdateEntryMetadataArgs {
    /// Collection name holding the entry
    pub collection: String,
    /// Entry to edit: opaque entry id from search_collection, `doi:10.x/y`, or bare DOI
    pub entry_id: String,
    /// Replacement title. An empty string deletes the field.
    #[serde(default)]
    pub title: Option<String>,
    /// Replacement author list, one name per entry ("Goswami, Rohit" or "Rohit Goswami"). Brace an organisation: "{IEEE Computer Society}". An empty list deletes authors.
    #[serde(default)]
    pub authors: Option<Vec<String>>,
    /// Replacement journal or container title. An empty string deletes the field.
    #[serde(default)]
    pub journal: Option<String>,
    /// Replacement publication year
    #[serde(default)]
    pub year: Option<i32>,
    /// Replacement volume. An empty string deletes the field.
    #[serde(default)]
    pub volume: Option<String>,
    /// Replacement issue. An empty string deletes the field.
    #[serde(default)]
    pub issue: Option<String>,
    /// Replacement page range (e.g. "1021-1035"). An empty string deletes the field.
    #[serde(default)]
    pub pages: Option<String>,
    /// Replacement publisher. An empty string deletes the field.
    #[serde(default)]
    pub publisher: Option<String>,
    /// Replacement DOI. An empty string deletes the field.
    #[serde(default)]
    pub doi: Option<String>,
    /// Replacement URL. An empty string deletes the field.
    #[serde(default)]
    pub url: Option<String>,
    /// Software or standard version. An empty string deletes the field.
    #[serde(default)]
    pub version: Option<String>,
    /// Article number (`eid`). An empty string deletes the field.
    #[serde(default)]
    pub eid: Option<String>,
    /// Proceedings or book title. An empty string deletes the field.
    #[serde(default)]
    pub booktitle: Option<String>,
    /// BibTeX or Crossref entry type (`article`, `inproceedings`, `techreport`, ...). An empty string deletes the field.
    #[serde(default)]
    pub entry_type: Option<String>,
    /// Report institution, such as IETF for an RFC. An empty string deletes the field.
    #[serde(default)]
    pub institution: Option<String>,
    /// Chapter number for an incollection. An empty string deletes the field.
    #[serde(default)]
    pub chapter: Option<String>,
    /// Report or issue number when it is not the `issue` field. An empty string deletes the field.
    #[serde(default)]
    pub number: Option<String>,
    /// Citation key to keep on export. An empty string deletes the field.
    #[serde(default)]
    pub citation_key: Option<String>,
    /// BibTeX `howpublished`, such as "IEEE Std 754-2019". An empty string deletes the field.
    #[serde(default)]
    pub howpublished: Option<String>,
    /// BibTeX `note`. An empty string deletes the field.
    #[serde(default)]
    pub note: Option<String>,
    /// Replacement editor list, in the same form as `authors`. An empty list deletes editors.
    #[serde(default)]
    pub editor: Option<Vec<String>>,
    /// Field names to remove (`affiliation`, `editor`, `issn`, `year`, ...). A cleared field is also left out of the export, even when Crossref or DataCite supplies it, until it is set again.
    #[serde(default)]
    pub clear: Option<Vec<String>>,
    /// Write the edit only to the local override file and skip the server update. Only a server on the caller's machine (stdio, or HTTP with auth=none) keeps local overrides; a signed-in HTTP server returns an error and changes nothing.
    #[serde(default)]
    pub local_only: bool,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct MergeEntriesArgs {
    /// Collection name holding both entries
    pub collection: String,
    /// Entry to keep: opaque entry id from search_collection, `doi:10.x/y`, or bare DOI
    pub keep_entry_id: String,
    /// Entry to absorb and delete: opaque entry id, `doi:10.x/y`, or bare DOI
    pub absorb_entry_id: String,
}

// --- Scoped API key balance & shared lab workspaces (Lab plan) ---

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct KeyStatusArgs {}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct ListWorkspacesArgs {}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct GetWorkspaceArgs {
    /// Workspace ID (`ws_...`). Falls back to `OOKCITE_WORKSPACE_ID` if omitted.
    #[serde(default)]
    pub workspace_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct CreateWorkspaceArgs {
    /// Human-readable workspace name (e.g. "FemtoLab Shared")
    pub name: String,
    /// Optional short description of the lab or project
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct InviteWorkspaceMemberArgs {
    /// Workspace ID (`ws_...`). Falls back to `OOKCITE_WORKSPACE_ID` if omitted.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Role to grant when the invite is accepted: `viewer`, `editor`, or `admin`
    #[serde(default = "default_editor_role")]
    pub role: String,
    /// Optional target username (exact username; if set, only that user can redeem; omit to allow any authenticated account)
    #[serde(default, alias = "label")]
    pub invitee: Option<String>,
    /// Optional invite lifetime in hours (1..=168; defaults to 168h / 7 days)
    #[serde(default)]
    pub expires_in_hours: Option<u64>,
}

pub fn default_editor_role() -> String {
    "editor".into()
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct AcceptWorkspaceInviteArgs {
    /// Signed invite token issued by a workspace owner or admin (`ws-invite|...`)
    pub token: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct WorkspaceMemberRoleArgs {
    /// Workspace ID (`ws_...`). Falls back to `OOKCITE_WORKSPACE_ID` if omitted.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Username of the member whose role will change
    pub username: String,
    /// New role: `viewer`, `editor`, or `admin`
    pub role: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct RemoveWorkspaceMemberArgs {
    /// Workspace ID (`ws_...`). Falls back to `OOKCITE_WORKSPACE_ID` if omitted.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Username of the member to remove
    pub username: String,
}

#[derive(Debug, Default, Deserialize, schemars::JsonSchema)]
pub struct WorkspaceCollectionsArgs {
    /// Workspace ID (`ws_...`). Falls back to `OOKCITE_WORKSPACE_ID` if omitted.
    #[serde(default)]
    pub workspace_id: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct WorkspaceCreateCollectionArgs {
    /// Workspace ID (`ws_...`). Falls back to `OOKCITE_WORKSPACE_ID` if omitted.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Collection name inside the shared workspace
    pub name: String,
    /// Optional collection description
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct WorkspaceExportCollectionArgs {
    /// Workspace ID (`ws_...`). Falls back to `OOKCITE_WORKSPACE_ID` if omitted.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Collection ID inside the workspace
    pub collection_id: String,
}

#[derive(Deserialize, schemars::JsonSchema)]
pub struct WorkspaceAddEntriesArgs {
    /// Workspace ID (`ws_...`). Falls back to `OOKCITE_WORKSPACE_ID` if omitted.
    #[serde(default)]
    pub workspace_id: Option<String>,
    /// Collection ID inside the workspace
    pub collection_id: String,
    /// DOIs to resolve and add to the shared collection
    pub dois: Vec<String>,
    /// Optional optimistic-concurrency guard (`updated_at` timestamp from a prior read); returns a conflict if another lab member modified the collection first
    #[serde(default)]
    pub expected_updated_at: Option<String>,
}
