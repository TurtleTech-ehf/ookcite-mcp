//! `check_bibliography`: a pasted BibTeX or RIS bibliography, checked for
//! what a reference manager hides.
//!
//! For each entry the tool reports a resolved DOI (the one written, or one
//! found from the title when it is missing and the match is strict), a
//! retraction, withdrawal, or expression of concern read from the publisher
//! record, and, for a preprint, the published version the publisher
//! records and any such notice about that version. Across entries it groups
//! duplicates. Field-by-field comparison with the record stays with
//! `audit_bibliography`.

use std::collections::{BTreeMap, HashMap, HashSet};

use futures::{stream, StreamExt};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::{tool, tool_router};
use serde::Deserialize;
use serde_json::Value;

use crate::batch_limits::read_only_concurrency;
use crate::bib_audit::{
    audit_quota_refusal, parse_bibtex, unmarked_title, AuditQuota, BibEntry, DoiOutcome,
    NoticeAbout, NoticeKind, PublisherNotice,
};
use crate::constants::{
    ANON_BATCH_SOFT_CAP, ANON_DAILY_LOOKUPS, AUDIT_BIB_MAX_BYTES, AUDIT_BIB_MAX_ENTRIES,
    FREE_DAILY_LOOKUPS,
};
use crate::http_error::one_line;
use crate::named_record::TextMatch;
use crate::server::Server;
use ookcite_mcp::{citation_capnp::Intent, citations::Query};

/// A title found for an entry with no DOI must agree this closely with the
/// entry's own title, as the Jaccard overlap of their word sets.
const TITLE_MATCH_THRESHOLD: f64 = 0.85;
/// A title shorter than this, in letters and digits, is too short to call
/// two entries duplicates on.
const MIN_DUPLICATE_TITLE_CHARS: usize = 12;

/// Reserve one resolution and one record check for a title with no DOI.
const TITLE_LOOKUP_COST: usize = 2;

/// Published versions read for one paste beyond those it lists itself.
const MAX_PUBLISHED_READS: usize = 32;

const NO_PROVIDER_RECORD: &str = "no Crossref or DataCite record was read";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum BibFormat {
    /// Decide from the text: RIS when it has `TY  -` records, BibTeX otherwise.
    #[default]
    Auto,
    Bibtex,
    Ris,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CheckBibliographyArgs {
    /// The bibliography as text: BibTeX (`@article{...}`) or RIS (`TY  - JOUR` records). Up to 1 MiB and 2000 entries.
    #[schemars(length(min = 5, max = 1048576))]
    pub content: String,
    /// `bibtex`, `ris`, or `auto` (default), which reads RIS when the text has `TY  -` records.
    #[serde(default)]
    pub format: BibFormat,
    /// For an entry with no DOI, look one up from its title, first author, and year, and accept it only when the title agrees closely and the year does not conflict (default true). Each lookup counts against the daily quota.
    #[serde(default = "default_true")]
    pub resolve_missing_dois: bool,
}

// ---------------------------------------------------------------- RIS

struct RisRecord {
    fields: Vec<(String, String)>,
}

fn ris_tag(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start_matches('\u{feff}');
    let bytes = line.as_bytes();
    if bytes.len() < 4 {
        return None;
    }
    let tag = line.get(..2)?;
    let mut chars = tag.chars();
    let first = chars.next()?;
    let second = chars.next()?;
    if !first.is_ascii_uppercase() || !(second.is_ascii_uppercase() || second.is_ascii_digit()) {
        return None;
    }
    let rest = line.get(2..)?.trim_start();
    let value = rest.strip_prefix('-')?;
    Some((tag, value.trim()))
}

fn ris_entry_type(raw: &str) -> &'static str {
    match raw.trim().to_ascii_uppercase().as_str() {
        "JOUR" | "JFULL" | "MGZN" | "NEWS" => "article",
        "CONF" | "CPAPER" => "inproceedings",
        "BOOK" | "EBOOK" => "book",
        "CHAP" | "ECHAP" => "incollection",
        "RPRT" => "techreport",
        "THES" => "phdthesis",
        "UNPB" | "INPR" | "PREPRINT" => "unpublished",
        _ => "misc",
    }
}

fn first_year(raw: &str) -> Option<i32> {
    let digits: Vec<char> = raw.chars().collect();
    digits
        .windows(4)
        .find(|window| window.iter().all(char::is_ascii_digit))
        .and_then(|window| window.iter().collect::<String>().parse().ok())
}

fn record_to_entry(record: &RisRecord, ordinal: usize) -> BibEntry {
    let first = |tags: &[&str]| -> Option<String> {
        tags.iter().find_map(|wanted| {
            record
                .fields
                .iter()
                .find(|(tag, value)| tag == wanted && !value.is_empty())
                .map(|(_, value)| value.clone())
        })
    };
    let entry_type = ris_entry_type(&first(&["TY"]).unwrap_or_default());
    let authors: Vec<String> = record
        .fields
        .iter()
        .filter(|(tag, value)| matches!(tag.as_str(), "AU" | "A1") && !value.is_empty())
        .map(|(_, value)| value.clone())
        .collect();
    let pages = match (first(&["SP"]), first(&["EP"])) {
        (Some(start), Some(end)) => Some(format!("{start}-{end}")),
        (Some(start), None) => Some(start),
        _ => None,
    };
    let raw_doi = first(&["DO"]).or_else(|| first(&["UR", "L3"]));
    let (doi, malformed_doi) = match raw_doi {
        Some(raw) => match crate::bib_audit::clean_doi(&raw) {
            Some(doi) => (Some(doi), None),
            None if first(&["DO"]).is_some() => (None, Some(raw)),
            None => (None, None),
        },
        None => (None, None),
    };
    BibEntry {
        key: first(&["ID"]).unwrap_or_else(|| format!("ris{ordinal}")),
        entry_type: entry_type.to_string(),
        title: first(&["TI", "T1"]),
        authors,
        year: first(&["PY", "Y1", "DA"]).and_then(|raw| first_year(&raw)),
        journal: first(&["JO", "JF", "T2", "JA"]),
        volume: first(&["VL"]),
        issue: first(&["IS"]),
        pages,
        doi,
        alt_dois: Vec::new(),
        malformed_doi,
        isbn: first(&["SN"]),
    }
}

pub(super) fn parse_ris(content: &str) -> Result<Vec<BibEntry>, String> {
    if content.len() > AUDIT_BIB_MAX_BYTES {
        return Err(format!(
            "bibliography is {} bytes; the limit is {AUDIT_BIB_MAX_BYTES}",
            content.len()
        ));
    }
    let mut entries = Vec::new();
    let mut current: Option<RisRecord> = None;
    let finish = |record: Option<RisRecord>, entries: &mut Vec<BibEntry>| {
        let Some(record) = record else {
            return Ok(());
        };
        if entries.len() == AUDIT_BIB_MAX_ENTRIES {
            return Err(format!(
                "bibliography has more than {AUDIT_BIB_MAX_ENTRIES} entries"
            ));
        }
        let ordinal = entries.len() + 1;
        entries.push(record_to_entry(&record, ordinal));
        Ok(())
    };
    for line in content.lines() {
        match ris_tag(line) {
            Some(("TY", value)) => {
                finish(current.take(), &mut entries)?;
                current = Some(RisRecord {
                    fields: vec![("TY".to_string(), value.to_string())],
                });
            }
            Some(("ER", _)) => finish(current.take(), &mut entries)?,
            Some((tag, value)) => {
                if let Some(record) = current.as_mut() {
                    record.fields.push((tag.to_string(), value.to_string()));
                }
            }
            None => {
                let text = line.trim();
                if let (false, Some(record)) = (text.is_empty(), current.as_mut()) {
                    if let Some((_, value)) = record.fields.last_mut() {
                        value.push(' ');
                        value.push_str(text);
                    }
                }
            }
        }
    }
    finish(current.take(), &mut entries)?;
    Ok(entries)
}

// ------------------------------------------------------ text matching

fn words(text: &str) -> Vec<String> {
    crate::bibliographic::folded_words(text)
}

pub(super) fn title_overlap(left: &str, right: &str) -> f64 {
    let left: HashSet<String> = words(left).into_iter().collect();
    let right: HashSet<String> = words(right).into_iter().collect();
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let common = left.intersection(&right).count() as f64;
    let union = left.union(&right).count() as f64;
    common / union
}

fn family_name(author: &str) -> String {
    crate::bibliographic::surname_key(author)
}

fn title_key(title: &str) -> String {
    words(title).join("")
}

// ----------------------------------------------- publisher record facts

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PreprintFacts {
    /// DOIs the publisher records as the published version.
    pub(super) published: Vec<String>,
    /// Which record said this entry is a preprint.
    pub(super) basis: &'static str,
    /// True when the publisher record (Crossref/DataCite) was read to check
    /// for a published-version relation; false when inferred from local
    /// corpus metadata alone.
    pub(super) publisher_checked: bool,
}

pub(super) fn preprint_facts(provider: &Value, doi: &str) -> Option<PreprintFacts> {
    let mut published = Vec::new();
    let mut basis = None;
    if let Some(message) = provider.get("crossref").filter(|value| value.is_object()) {
        if message["type"].as_str() == Some("posted-content") {
            basis = Some("Crossref type posted-content");
        }
        if let Some(items) = message["relation"]["is-preprint-of"].as_array() {
            basis = basis.or(Some("Crossref is-preprint-of"));
            for item in items {
                let id = item["id"].as_str().unwrap_or("");
                let id_type = item["id-type"].as_str().unwrap_or("doi");
                if id_type.eq_ignore_ascii_case("doi") {
                    if let Some(found) = crate::bib_audit::clean_doi(id) {
                        published.push(found);
                    }
                }
            }
        }
    }
    if let Some(attrs) = provider.get("datacite").filter(|value| value.is_object()) {
        if attrs["types"]["resourceTypeGeneral"].as_str() == Some("Preprint") {
            basis = Some("DataCite resource type Preprint");
        }
        for relation in attrs["relatedIdentifiers"].as_array().into_iter().flatten() {
            let kind = relation["relationType"].as_str().unwrap_or("");
            let id_type = relation["relatedIdentifierType"].as_str().unwrap_or("");
            if kind == "IsPreprintOf" && id_type.eq_ignore_ascii_case("doi") {
                basis = basis.or(Some("DataCite IsPreprintOf"));
                if let Some(found) = relation["relatedIdentifier"]
                    .as_str()
                    .and_then(crate::bib_audit::clean_doi)
                {
                    published.push(found);
                }
            }
        }
    }
    if basis.is_none() && doi.starts_with("10.48550/arxiv.") {
        basis = Some("arXiv DOI prefix");
    }
    published.sort();
    published.dedup();
    published.retain(|candidate| candidate != doi);
    basis.map(|basis| PreprintFacts {
        published,
        basis,
        publisher_checked: true,
    })
}

fn is_preprint_doi(doi: &str) -> bool {
    let doi = doi.to_ascii_lowercase();
    doi.starts_with("10.48550/arxiv.")
        || doi
            .strip_prefix("10.1101/")
            .is_some_and(is_biorxiv_medrxiv_suffix)
        // bioRxiv and medRxiv since openRxiv took them over.
        || doi.starts_with("10.64898/")
        || doi.starts_with("10.26434/")
        || doi.starts_with("10.21203/rs.")
        || doi.starts_with("10.31219/osf.io/")
        || doi.starts_with("10.20944/preprints")
}

/// `2020.01.01.123456v2` and `2020.01.01.123456.v2` name a version of the
/// preprint `2020.01.01.123456`.
fn without_preprint_version(suffix: &str) -> &str {
    let Some((head, version)) = suffix.rsplit_once('v') else {
        return suffix;
    };
    if version.is_empty() || !version.bytes().all(|byte| byte.is_ascii_digit()) {
        return suffix;
    }
    head.strip_suffix('.').unwrap_or(head)
}

fn is_biorxiv_medrxiv_suffix(suffix: &str) -> bool {
    let suffix = without_preprint_version(suffix);
    if suffix.len() >= 6 && suffix.bytes().all(|byte| byte.is_ascii_digit()) {
        return true;
    }
    let mut parts = suffix.split('.');
    let (Some(year), Some(month), Some(day), Some(article), None) = (
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
        parts.next(),
    ) else {
        return false;
    };
    year.len() == 4
        && month.len() == 2
        && day.len() == 2
        && article.len() >= 6
        && [year, month, day, article]
            .into_iter()
            .all(|part| part.bytes().all(|byte| byte.is_ascii_digit()))
}

pub(super) fn preprint_facts_from_metadata(metadata: &Value, doi: &str) -> Option<PreprintFacts> {
    let doi = crate::bib_audit::clean_doi(doi).unwrap_or_else(|| doi.to_ascii_lowercase());
    let mut published = Vec::new();
    let mut basis = None;
    let entry_type = metadata["entry_type"]
        .as_str()
        .or_else(|| metadata["entry_type"].get("Other").and_then(Value::as_str))
        .or_else(|| metadata["type"].as_str())
        .unwrap_or("");
    if entry_type.eq_ignore_ascii_case("posted-content")
        || entry_type.eq_ignore_ascii_case("preprint")
    {
        basis = Some("OokCite corpus entry type preprint");
    }
    if let Some(alt_ids) = metadata.get("alternative_ids").and_then(Value::as_array) {
        let matched_preprint_alias = alt_ids.iter().any(|item| {
            item.get("kind")
                .and_then(Value::as_str)
                .is_some_and(|k| k.eq_ignore_ascii_case("preprint"))
                && item
                    .get("value")
                    .and_then(Value::as_str)
                    .and_then(crate::bib_audit::clean_doi)
                    .is_some_and(|val| val == doi)
        });
        if matched_preprint_alias {
            basis = basis.or(Some("OokCite corpus preprint alias"));
        }
    }
    if let Some(found) = metadata
        .get("published_doi")
        .and_then(Value::as_str)
        .and_then(crate::bib_audit::clean_doi)
    {
        if found != doi && !is_preprint_doi(&found) {
            basis = basis.or(Some("OokCite corpus published_doi"));
            published.push(found);
        }
    }
    if basis.is_none() && doi.starts_with("10.48550/arxiv.") {
        basis = Some("arXiv DOI prefix");
    } else if basis.is_none() && is_preprint_doi(&doi) {
        basis = Some("preprint DOI prefix");
    }
    if basis.is_some() {
        if let Some(canonical) = metadata
            .get("doi")
            .and_then(Value::as_str)
            .and_then(crate::bib_audit::clean_doi)
        {
            if canonical != doi && !is_preprint_doi(&canonical) {
                published.push(canonical);
            }
        }
        if let Some(alt_ids) = metadata.get("alternative_ids").and_then(Value::as_array) {
            for item in alt_ids {
                if item
                    .get("kind")
                    .and_then(Value::as_str)
                    .is_some_and(|k| k.eq_ignore_ascii_case("doi"))
                {
                    if let Some(found) = item
                        .get("value")
                        .and_then(Value::as_str)
                        .and_then(crate::bib_audit::clean_doi)
                    {
                        if found != doi && !is_preprint_doi(&found) {
                            published.push(found);
                        }
                    }
                }
            }
        }
    }
    published.sort();
    published.dedup();
    basis.map(|basis| PreprintFacts {
        published,
        basis,
        publisher_checked: false,
    })
}

#[derive(Debug, Clone)]
pub(super) struct DoiFacts {
    pub(super) notices: Vec<PublisherNotice>,
    /// What the record is about when it is a notice itself.
    pub(super) about: Vec<NoticeAbout>,
    pub(super) preprint: Option<PreprintFacts>,
    /// The publisher record could not be read, so notices and preprint
    /// status are unknown. Holds the reason.
    pub(super) unread: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) enum DoiState {
    Broken(String),
    Upstream(String),
    Read(DoiFacts),
}

pub(super) fn state_from_outcome(doi: &str, outcome: &DoiOutcome) -> DoiState {
    match outcome {
        DoiOutcome::Broken(reason) => DoiState::Broken(reason.clone()),
        DoiOutcome::Upstream(error) => DoiState::Upstream(first_line(error)),
        DoiOutcome::Resolved {
            metadata,
            provider,
            provider_error,
            corpus_notices,
        } => {
            if let Some(error) = provider_error
                .as_deref()
                .filter(|error| crate::http_error::is_stopping_failure(error))
            {
                return DoiState::Upstream(first_line(error));
            }
            let unread = match (provider, provider_error, corpus_notices) {
                (Some(_), None, _) | (_, None, Some(_)) => None,
                (_, Some(error), _) => Some(first_line(error)),
                (None, None, None) => Some(NO_PROVIDER_RECORD.to_string()),
            };
            let notices = crate::bib_audit::resolved_notices(
                metadata,
                provider.as_ref(),
                corpus_notices.as_deref(),
            );
            let preprint = match provider.as_ref() {
                Some(record) => preprint_facts(record, doi),
                None => preprint_facts_from_metadata(metadata, doi),
            };
            DoiState::Read(DoiFacts {
                notices,
                about: crate::bib_audit::notice_about(provider.as_ref()),
                preprint,
                unread,
            })
        }
    }
}

/// Reverse only explicit preprint aliases within the same checked publication.
/// The printed edition keeps its own DOI, author list and notices.
fn link_submitted_versions(
    outcomes: &[(String, DoiOutcome)],
    states: &mut HashMap<String, DoiState>,
) {
    fn publication(metadata: &Value) -> Option<(u64, u64, u64)> {
        (metadata["notice_current"] == true).then_some((
            metadata["generation"].as_u64()?,
            metadata["policy"].as_u64()?,
            metadata["notice_sequence"].as_u64()?,
        ))
    }

    let checked: HashMap<_, _> = outcomes
        .iter()
        .filter_map(|(doi, outcome)| {
            let DoiOutcome::Resolved { metadata, .. } = outcome else {
                return None;
            };
            let id = crate::bib_audit::clean_doi(metadata["doi"].as_str()?)?;
            (id == *doi).then_some((id, (publication(metadata)?, metadata)))
        })
        .collect();
    for (doi, (version, record)) in &checked {
        if !matches!(states.get(doi), Some(DoiState::Read(f)) if f.preprint.is_none() && f.about.is_empty())
        {
            continue;
        }
        for alias in record["alternative_ids"].as_array().into_iter().flatten() {
            if alias["kind"] != "preprint" {
                continue;
            }
            let Some(id) = alias["value"]
                .as_str()
                .and_then(crate::bib_audit::clean_doi)
            else {
                continue;
            };
            if id == *doi || checked.get(&id).map(|(v, _)| v) != Some(version) {
                continue;
            }
            let Some(DoiState::Read(facts)) = states.get_mut(&id) else {
                continue;
            };
            let Some(preprint) = &mut facts.preprint else {
                continue;
            };
            if !preprint.published.contains(doi) {
                preprint.published.push(doi.clone());
                preprint.published.sort();
            }
        }
    }
}

fn first_line(text: &str) -> String {
    text.lines().next().unwrap_or("").trim().to_string()
}

/// Published versions that the preprints of a paste name and that are no
/// entries of it, in the order of the entries.
fn unread_published_versions(founds: &[Found], states: &HashMap<String, DoiState>) -> Vec<String> {
    let mut seen = HashSet::new();
    founds
        .iter()
        .filter_map(|found| match states.get(found.doi()?)? {
            DoiState::Read(facts) => facts.preprint.as_ref(),
            _ => None,
        })
        .flat_map(|preprint| &preprint.published)
        .filter(|doi| !states.contains_key(*doi) && seen.insert(*doi))
        .take(MAX_PUBLISHED_READS)
        .cloned()
        .collect()
}

/// What is known about the published version of a preprint.
enum Version<'a> {
    Sound,
    /// The gravest notice about it, and the lines of all of them.
    Noticed(Status, String),
    Unread(&'a str),
}

fn published_version<'a>(doi: &str, states: &'a HashMap<String, DoiState>) -> Version<'a> {
    let facts = match states.get(doi) {
        Some(DoiState::Read(facts)) => facts,
        Some(DoiState::Upstream(reason)) => return Version::Unread(reason),
        _ => return Version::Unread("its record was not read"),
    };
    let serious: Vec<(Status, String)> = facts
        .notices
        .iter()
        .filter_map(|notice| Some((notice_status(notice.kind)?, notice.line())))
        .collect();
    let lines: Vec<&str> = serious.iter().map(|(_, line)| line.as_str()).collect();
    match (
        serious.iter().map(|(status, _)| *status).min(),
        &facts.unread,
    ) {
        (Some(worst), _) => Version::Noticed(worst, lines.join("; ")),
        (None, Some(reason)) => Version::Unread(reason),
        (None, None) => Version::Sound,
    }
}

// ----------------------------------------------------- DOI resolution

#[derive(Debug, Clone)]
pub(super) enum Found {
    Given(String),
    FromTitle {
        doi: String,
        overlap: f64,
        /// Which of year and first author stood on both sides.
        compared: &'static str,
    },
    Rejected(String),
    Missing(&'static str),
    Failed(String),
}

impl Found {
    pub(super) fn doi(&self) -> Option<&str> {
        match self {
            Self::Given(doi) | Self::FromTitle { doi, .. } => Some(doi),
            _ => None,
        }
    }
}

/// Accept a corpus answer for an entry that has no DOI only when it names
/// the same paper: a close title, and a year or a first author that both have.
/// Neither may conflict. A title alone is shared by too many works.
pub(super) fn accept_title_match(entry: &BibEntry, answer: &Value) -> Found {
    let Some(doi) = answer["doi"].as_str().and_then(crate::bib_audit::clean_doi) else {
        return Found::Missing("the lookup answered without a DOI");
    };
    let title = entry.title.as_deref().unwrap_or("");
    let found_title = answer["title"].as_str().unwrap_or("");
    // A retracted article keeps its title behind a mark.
    let overlap = title_overlap(unmarked_title(title), unmarked_title(found_title));
    if overlap < TITLE_MATCH_THRESHOLD {
        return Found::Rejected(format!(
            "closest record doi:{doi} has a different title ({:.0}% word overlap)",
            overlap * 100.0
        ));
    }
    let years = entry.year.zip(answer["date"]["year"].as_i64());
    if let Some((year, found_year)) = years {
        if i64::from(year) != found_year {
            return Found::Rejected(format!(
                "closest record doi:{doi} is from {found_year}, the entry says {year}"
            ));
        }
    }
    let first = entry.authors.first();
    let listed = answer["authors"].as_array();
    let listed = first.zip(listed).and_then(|(first, listed)| {
        crate::bibliographic::author_matches_record_list(first, listed)
            .map(|listed| (family_name(first), listed))
    });
    if let Some((wanted, false)) = &listed {
        return Found::Rejected(format!(
            "closest record doi:{doi} does not list {wanted} among its authors"
        ));
    }
    let compared = match (years.is_some(), listed.is_some()) {
        (true, true) => "year and first author do not conflict",
        (true, false) => "the year does not conflict, no first author to compare",
        (false, true) => "the first author does not conflict, no year to compare",
        (false, false) => {
            return Found::Rejected(format!(
                "closest record doi:{doi} has the same title, but no year or first author to compare"
            ));
        }
    };
    Found::FromTitle {
        doi,
        overlap,
        compared,
    }
}

/// A title can lead to the notice about an article, since many notices repeat
/// it. The DOI of the notice is not the DOI of the entry.
fn unless_a_notice(found: Found, states: &HashMap<String, DoiState>) -> Found {
    let Found::FromTitle { doi, .. } = &found else {
        return found;
    };
    let Some(DoiState::Read(facts)) = states.get(doi) else {
        return found;
    };
    match facts.about.first() {
        Some(about) => Found::Rejected(format!("closest record doi:{doi} is {}", about.what())),
        None => found,
    }
}

fn resolution_query(entry: &BibEntry) -> String {
    let mut parts = vec![entry.title.clone().unwrap_or_default()];
    if let Some(author) = entry.authors.first() {
        parts.push(family_name(author));
    }
    if let Some(year) = entry.year {
        parts.push(year.to_string());
    }
    parts.join(" ")
}

// ------------------------------------------------------------- report

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Status {
    Broken,
    Retracted,
    Withdrawn,
    Concern,
    Upstream,
    Upgrade,
    Preprint,
    Unchecked,
    NoDoi,
    Ok,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Broken => "BROKEN",
            Self::Retracted => "RETRACTED",
            Self::Withdrawn => "WITHDRAWN",
            Self::Concern => "CONCERN",
            Self::Upstream => "UPSTREAM",
            Self::Upgrade => "UPGRADE",
            Self::Preprint => "PREPRINT",
            Self::Unchecked => "UNCHECKED",
            Self::NoDoi => "NO DOI",
            Self::Ok => "OK",
        }
    }
}

struct Row {
    key: String,
    entry_type: String,
    doi: Option<String>,
    status: Status,
    notes: Vec<String>,
}

fn notice_status(kind: NoticeKind) -> Option<Status> {
    match kind {
        NoticeKind::Retraction => Some(Status::Retracted),
        NoticeKind::Withdrawal => Some(Status::Withdrawn),
        NoticeKind::Concern => Some(Status::Concern),
        NoticeKind::Correction => None,
    }
}

fn row_for(entry: &BibEntry, found: &Found, states: &HashMap<String, DoiState>) -> Row {
    let mut row = Row {
        key: entry.key.clone(),
        entry_type: entry.entry_type.clone(),
        doi: found.doi().map(str::to_string),
        status: Status::Ok,
        notes: Vec::new(),
    };
    if let Some(bad) = &entry.malformed_doi {
        row.status = Status::Broken;
        row.notes
            .push(format!("the doi field `{bad}` is not a DOI"));
        return row;
    }
    match found {
        Found::Rejected(why) => {
            row.status = Status::NoDoi;
            row.notes.push(format!("no DOI; not guessed: {why}"));
            return row;
        }
        Found::Missing(why) => {
            row.status = Status::NoDoi;
            row.notes.push(format!("no DOI; {why}"));
            return row;
        }
        Found::Failed(error) => {
            row.status = Status::Upstream;
            // The provider line already starts with its marker (`PAYMENT
            // REQUIRED`, `RATE LIMITED`, …). A lead-in on the same line
            // would hide that marker from `upstream_failure_report`.
            row.notes.push(error.clone());
            return row;
        }
        Found::Given(_) | Found::FromTitle { .. } => {}
    }
    let Some(doi) = found.doi() else {
        return row;
    };
    match states.get(doi) {
        None => {
            row.status = Status::Unchecked;
            row.notes.push("not looked up".into());
        }
        Some(DoiState::Broken(reason)) => {
            row.status = Status::Broken;
            row.notes.push(reason.clone());
        }
        Some(DoiState::Upstream(error)) => {
            row.status = Status::Upstream;
            row.notes.push(error.clone());
        }
        Some(DoiState::Read(facts)) => {
            row.notes.extend(facts.about.iter().map(NoticeAbout::line));
            let mut worst: Option<(Status, &PublisherNotice)> = None;
            for notice in &facts.notices {
                if let Some(status) = notice_status(notice.kind) {
                    row.notes.push(notice.line());
                    if worst.is_none_or(|(current, _)| status < current) {
                        worst = Some((status, notice));
                    }
                }
            }
            if let Some((status, _)) = worst {
                row.status = status;
            }
            if let Some(preprint) = &facts.preprint {
                match preprint.published.as_slice() {
                    [] => {
                        let suffix = if preprint.publisher_checked {
                            "the publisher records no published version"
                        } else {
                            "publisher record was not read for a published version"
                        };
                        row.notes
                            .push(format!("preprint ({}); {suffix}", preprint.basis));
                        if row.status == Status::Ok {
                            row.status = Status::Preprint;
                        }
                    }
                    versions => {
                        let mut citable = Vec::new();
                        let mut remarks = Vec::new();
                        let mut gravest = Status::Upgrade;
                        for doi in versions {
                            let version = format!("published version doi:{doi}");
                            match published_version(doi, states) {
                                Version::Sound => citable.push(format!("doi:{doi}")),
                                Version::Unread(reason) => {
                                    citable.push(format!("doi:{doi}"));
                                    remarks.push(format!(
                                        "{version} was not checked for a retraction: {reason}"
                                    ));
                                }
                                Version::Noticed(status, lines) => {
                                    gravest = gravest.min(status);
                                    remarks.push(format!(
                                        "{version}: {lines}. Do not cite it as sound work."
                                    ));
                                }
                            }
                        }
                        let basis = preprint.basis;
                        if citable.is_empty() {
                            row.notes.push(format!("preprint ({basis})"));
                            row.status = row.status.min(gravest);
                        } else {
                            row.notes.push(format!(
                                "preprint ({basis}); published version {}. Cite the published version.",
                                citable.join(", ")
                            ));
                            row.status = row.status.min(Status::Upgrade);
                        }
                        row.notes.extend(remarks);
                    }
                }
            }
            if let Some(reason) = &facts.unread {
                row.notes.push(format!("not checked: {reason}"));
                if matches!(row.status, Status::Ok | Status::Preprint | Status::Upgrade) {
                    row.status = Status::Unchecked;
                }
            }
        }
    }
    if let Found::FromTitle {
        doi,
        overlap,
        compared,
    } = found
    {
        let advice = match row.status {
            Status::Ok | Status::Preprint => " Add it to the entry.",
            _ => "",
        };
        row.notes.insert(
            0,
            format!(
                "DOI found from the title: doi:{doi} (title overlap {:.0}%, {compared}).{advice}",
                overlap * 100.0
            ),
        );
    }
    row
}

/// Groups of entry indexes that are the same work, with the reason. Two
/// entries are the same work when they share a DOI, when their titles are
/// identical and their years and first authors do not conflict, or when
/// one is a preprint whose published version the other cites.
pub(super) fn duplicate_groups(
    entries: &[BibEntry],
    dois: &[Option<String>],
    states: &HashMap<String, DoiState>,
) -> Vec<(Vec<usize>, String)> {
    let count = entries.len();
    let mut parent: Vec<usize> = (0..count).collect();
    let mut reasons: BTreeMap<usize, Vec<String>> = BTreeMap::new();
    fn root(parent: &mut [usize], mut node: usize) -> usize {
        while parent[node] != node {
            parent[node] = parent[parent[node]];
            node = parent[node];
        }
        node
    }
    let mut join = |parent: &mut Vec<usize>, a: usize, b: usize, reason: String| {
        let (ra, rb) = (root(parent, a), root(parent, b));
        if ra != rb {
            parent[rb] = ra;
        }
        let top = root(parent, a);
        let list = reasons.entry(top).or_default();
        if !list.contains(&reason) {
            list.push(reason);
        }
    };
    let mut by_doi: HashMap<&str, Vec<usize>> = HashMap::new();
    for (index, doi) in dois.iter().enumerate() {
        if let Some(doi) = doi {
            by_doi.entry(doi.as_str()).or_default().push(index);
        }
    }
    for (doi, members) in &by_doi {
        for pair in members.windows(2) {
            join(&mut parent, pair[0], pair[1], format!("same DOI doi:{doi}"));
        }
    }
    let keys: Vec<String> = entries
        .iter()
        .map(|entry| title_key(entry.title.as_deref().unwrap_or("")))
        .collect();
    for left in 0..count {
        if keys[left].chars().count() < MIN_DUPLICATE_TITLE_CHARS {
            continue;
        }
        for right in (left + 1)..count {
            if keys[left] != keys[right] {
                continue;
            }
            let year_conflict = matches!(
                (entries[left].year, entries[right].year),
                (Some(a), Some(b)) if a != b
            );
            let author_conflict = match (
                entries[left].authors.first(),
                entries[right].authors.first(),
            ) {
                (Some(a), Some(b)) => family_name(a) != family_name(b),
                _ => false,
            };
            if !year_conflict && !author_conflict {
                join(&mut parent, left, right, "same title".to_string());
            }
        }
    }
    for (index, doi) in dois.iter().enumerate() {
        let Some(DoiState::Read(facts)) = doi.as_deref().and_then(|doi| states.get(doi)) else {
            continue;
        };
        let Some(preprint) = &facts.preprint else {
            continue;
        };
        for published in &preprint.published {
            for other in by_doi.get(published.as_str()).into_iter().flatten() {
                if *other != index {
                    join(
                        &mut parent,
                        index,
                        *other,
                        format!(
                            "preprint doi:{} and its published version doi:{published}",
                            doi.as_deref().unwrap_or("")
                        ),
                    );
                }
            }
        }
    }
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for index in 0..count {
        let top = root(&mut parent, index);
        groups.entry(top).or_default().push(index);
    }
    let mut out = Vec::new();
    for (top, members) in groups {
        if members.len() < 2 {
            continue;
        }
        let why = reasons
            .get(&top)
            .map(|list| list.join("; "))
            .unwrap_or_default();
        out.push((members, why));
    }
    out.sort_by_key(|(members, _)| members[0]);
    out
}

pub(super) fn render_check(
    format_label: &str,
    entries: &[BibEntry],
    founds: &[Found],
    states: &HashMap<String, DoiState>,
) -> String {
    let dois: Vec<Option<String>> = founds
        .iter()
        .map(|found| found.doi().map(str::to_string))
        .collect();
    let rows: Vec<Row> = entries
        .iter()
        .zip(founds)
        .map(|(entry, found)| row_for(entry, found, states))
        .collect();
    let groups = duplicate_groups(entries, &dois, states);

    let with_doi = founds
        .iter()
        .filter(|found| matches!(found, Found::Given(_)))
        .count();
    let from_title = founds
        .iter()
        .filter(|found| matches!(found, Found::FromTitle { .. }))
        .count();
    let mut counts: BTreeMap<Status, usize> = BTreeMap::new();
    for row in &rows {
        *counts.entry(row.status).or_default() += 1;
    }
    let summary = counts
        .iter()
        .map(|(status, count)| format!("{count} {}", status.label()))
        .collect::<Vec<_>>()
        .join(", ");

    let mut out = vec![
        format!(
            "BIBLIOGRAPHY CHECK ({format_label}): {} entries, {with_doi} with a DOI, {from_title} DOI(s) found from titles",
            entries.len()
        ),
        format!(
            "Summary: {}; {} duplicate group(s)",
            if summary.is_empty() {
                "no entries".to_string()
            } else {
                summary
            },
            groups.len()
        ),
    ];
    for row in &rows {
        let doi = row
            .doi
            .as_deref()
            .map(|doi| format!(" doi:{doi}"))
            .unwrap_or_default();
        out.push(one_line(&format!(
            "[{}] {}{doi} ({})",
            row.key,
            row.status.label(),
            row.entry_type
        )));
        for note in &row.notes {
            out.push(format!("    {}", one_line(note)));
        }
    }
    if !groups.is_empty() {
        out.push("Duplicates:".into());
        for (members, why) in &groups {
            let keys = members
                .iter()
                .map(|index| format!("[{}]", entries[*index].key))
                .collect::<Vec<_>>()
                .join(", ");
            out.push(one_line(&format!("- {keys}: {why}")));
        }
    }
    out.push(
        "Metadata only. This does not compare titles, authors, or pages with the record: run audit_bibliography on the corrected .bib for that."
            .into(),
    );
    out.join("\n")
}

// --------------------------------------------------------------- tool

impl Server {
    async fn find_doi_for_entry(&self, entry: &BibEntry) -> Found {
        let Some(title) = entry.title.as_deref().filter(|t| !t.trim().is_empty()) else {
            return Found::Missing("the entry has no title to search with");
        };
        if words(title).len() < 3 {
            return Found::Missing("the title is too short to search with");
        }
        let text = resolution_query(entry);
        let mut query = Query::new(Intent::Citation, &text);
        query.title = title.trim();
        query.authors = entry
            .authors
            .iter()
            .map(|s| {
                s.split_once(',')
                    .map_or(s.as_str(), |(family, _)| family)
                    .trim()
            })
            .filter(|s| !s.is_empty())
            .collect();
        if let Some(year) = entry.year {
            if !(1..=9999).contains(&year) {
                return Found::Rejected("invalid publication year".into());
            }
            query.year = year as u16;
        }
        query.venue = entry.journal.as_deref().unwrap_or_default().trim();
        query.volume = entry.volume.as_deref().unwrap_or_default().trim();
        query.locator = entry.pages.as_deref().unwrap_or_default().trim();
        match self.match_claim(&text, query).await {
            Ok(TextMatch::Named(answer)) => accept_title_match(entry, &answer),
            Ok(TextMatch::Closest(answer)) => match accept_title_match(entry, &answer) {
                Found::FromTitle { doi, .. } => {
                    Found::Rejected(format!("closest record doi:{doi} is not verified"))
                }
                other => other,
            },
            Ok(TextMatch::Missing) => Found::Missing("no record matches the title"),
            Err(error) => Found::Failed(first_line(&error)),
        }
    }

    /// The Crossref or DataCite record of a published version. It is no entry
    /// of the paste, so OokCite is not asked and nothing is metered.
    async fn published_version_state(&self, doi: &str) -> DoiState {
        let (provider, unread) = match self.provider_record(doi).await {
            Ok(Some(record)) => (Some(record), None),
            Ok(None) => (None, Some(NO_PROVIDER_RECORD.to_string())),
            Err(error) => (None, Some(first_line(&error))),
        };
        DoiState::Read(DoiFacts {
            notices: crate::bib_audit::notices_from_provider(provider.as_ref()),
            about: crate::bib_audit::notice_about(provider.as_ref()),
            preprint: None,
            unread,
        })
    }
}

#[tool_router(router = check_bibliography_tool_router, vis = "pub(super)")]
impl Server {
    #[tool(
        name = "check_bibliography",
        description = "Check a pasted BibTeX or RIS bibliography for what a reference manager hides. For each entry it reports the DOI (the one written, or one found from the title when it is missing and the title, year, and first author agree; a weak match is not guessed), a retraction, withdrawal, or expression of concern read from the Crossref or DataCite record, and, for a preprint, the published version the publisher records and whether that version was retracted. It also groups duplicates: the same DOI, the same title, or a preprint next to its published version. Call this on a bibliography the user pasted, as text, before submission or before merging two lists. For a manuscript .bib compared field by field with the record (title, authors, pages) use audit_bibliography; for a collection use check_duplicates. RIS is read here and not in audit_bibliography. Every DOI looked up counts against the daily quota, and a large paste is refused up front when it cannot fit. A 429 or 402 is reported with its Retry-After and the entry is UPSTREAM, never clean.",
        annotations(
            title = "Check bibliography",
            read_only_hint = true,
            idempotent_hint = true,
            open_world_hint = true
        )
    )]
    async fn check_bibliography(
        &self,
        Parameters(args): Parameters<CheckBibliographyArgs>,
    ) -> String {
        let (format_label, parsed) = match args.format {
            BibFormat::Bibtex => ("BibTeX", parse_bibtex(&args.content)),
            BibFormat::Ris => ("RIS", parse_ris(&args.content)),
            BibFormat::Auto if crate::plaintext::looks_like_ris(&args.content) => {
                ("RIS", parse_ris(&args.content))
            }
            BibFormat::Auto => ("BibTeX", parse_bibtex(&args.content)),
        };
        let entries = match parsed {
            Ok(entries) => entries,
            Err(error) => return format!("CLIENT ERROR: {format_label} parse error: {error}"),
        };
        if entries.is_empty() {
            return format!("CLIENT ERROR: no {format_label} entries found in the text.");
        }

        let mut seen = HashSet::new();
        let given_unique = entries
            .iter()
            .filter(|entry| entry.malformed_doi.is_none())
            .filter_map(|entry| entry.doi.clone())
            .filter(|doi| seen.insert(doi.clone()))
            .count();
        let to_resolve: Vec<usize> = if args.resolve_missing_dois {
            entries
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.doi.is_none() && entry.malformed_doi.is_none())
                .map(|(index, _)| index)
                .collect()
        } else {
            Vec::new()
        };

        let access = if given_unique + to_resolve.len() == 0 {
            crate::server::AuditAccess::anonymous()
        } else {
            self.audit_access().await
        };
        if let Some(message) = access.rejected {
            return message;
        }
        let metered =
            u32::try_from(given_unique + to_resolve.len() * TITLE_LOOKUP_COST).unwrap_or(u32::MAX);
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
            return "REFUSED: the API key could not be checked, so this check did not call doi.org."
                .into();
        }

        let conc = read_only_concurrency();
        let lookups: Vec<_> = to_resolve
            .iter()
            .map(|index| {
                let server = self.clone();
                let entry = entries[*index].clone();
                let index = *index;
                async move { (index, server.find_doi_for_entry(&entry).await) }
            })
            .collect();
        let resolved: Vec<(usize, Found)> = stream::iter(lookups).buffered(conc).collect().await;
        let mut resolved: HashMap<usize, Found> = resolved.into_iter().collect();

        let founds: Vec<Found> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                if entry.malformed_doi.is_some() {
                    return Found::Missing("the doi field is not a DOI");
                }
                match &entry.doi {
                    Some(doi) => Found::Given(doi.clone()),
                    None => resolved.remove(&index).unwrap_or(Found::Missing(
                        "resolve_missing_dois is false, so no lookup was made",
                    )),
                }
            })
            .collect();

        let mut unique: Vec<String> = Vec::new();
        let mut once = HashSet::new();
        for found in &founds {
            if let Some(doi) = found.doi() {
                if once.insert(doi.to_string()) {
                    unique.push(doi.to_string());
                }
            }
        }
        let mut local_flags = if access.has_key && access.checked {
            self.audit_records(&unique).await
        } else {
            HashMap::new()
        };
        let inspections: Vec<_> = unique
            .into_iter()
            .map(|doi| {
                let server = self.clone();
                let local_notices = crate::bib_audit::clean_doi(&doi)
                    .and_then(|key| local_flags.remove(&key))
                    .or_else(|| local_flags.remove(&doi));
                async move {
                    let outcome = server.inspect_record(&doi, local_notices).await;
                    (doi, outcome)
                }
            })
            .collect();
        let outcomes: Vec<(String, DoiOutcome)> =
            stream::iter(inspections).buffered(conc).collect().await;
        let mut states: HashMap<String, DoiState> = outcomes
            .iter()
            .map(|(doi, outcome)| (doi.clone(), state_from_outcome(doi, outcome)))
            .collect();
        link_submitted_versions(&outcomes, &mut states);
        let founds: Vec<Found> = founds
            .into_iter()
            .map(|found| unless_a_notice(found, &states))
            .collect();

        let versions: Vec<_> = unread_published_versions(&founds, &states)
            .into_iter()
            .map(|doi| {
                let server = self.clone();
                async move {
                    let state = server.published_version_state(&doi).await;
                    (doi, state)
                }
            })
            .collect();
        let versions: Vec<(String, DoiState)> =
            stream::iter(versions).buffered(conc).collect().await;
        states.extend(versions);

        render_check(format_label, &entries, &founds, &states)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::test_peer::{self as peer, Action};
    use crate::server::tests::EnvGuard;
    use rmcp::model::{CallToolResult, ContentBlock};
    use rmcp::ServerHandler;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn server(mock: &MockServer) -> Server {
        Server::new_with_base(mock.uri()).with_providers(mock.uri())
    }

    fn args(content: &str) -> CheckBibliographyArgs {
        CheckBibliographyArgs {
            content: content.into(),
            format: BibFormat::Auto,
            resolve_missing_dois: true,
        }
    }

    fn enc(doi: &str) -> String {
        crate::server::encode_path_segment(doi)
    }

    /// A DOI the registry, OokCite, and Crossref (or DataCite) all know.
    async fn mount_doi(
        mock: &MockServer,
        doi: &str,
        crossref: Option<Value>,
        datacite: Option<Value>,
    ) {
        Mock::given(method("GET"))
            .and(path(format!("/handles/{}", enc(doi))))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"responseCode": 1})))
            .mount(mock)
            .await;
        Mock::given(peer::is(Action::Doi))
            .and(peer::has(doi))
            .respond_with(peer::reply(json!({
                "doi": doi,
                "title": "A mock record"
            })))
            .mount(mock)
            .await;

        let crossref_response = match crossref {
            Some(message) => ResponseTemplate::new(200)
                .set_body_json(json!({"status": "ok", "message": message})),
            None => ResponseTemplate::new(404),
        };
        Mock::given(method("GET"))
            .and(path(format!("/works/{}", enc(doi))))
            .respond_with(crossref_response)
            .mount(mock)
            .await;
        if let Some(attributes) = datacite {
            Mock::given(method("GET"))
                .and(path(format!("/dois/{}", enc(doi))))
                .respond_with(
                    ResponseTemplate::new(200)
                        .set_body_json(json!({"data": {"attributes": attributes}})),
                )
                .mount(mock)
                .await;
        }
    }

    const BIB: &str = r#"
@article{clean2020,
  title = {Crystal nucleation in sheared colloidal glasses},
  author = {Ada Example and Ben Sample},
  year = {2020},
  doi = {10.5555/clean.2020}
}
@article{clean2020b,
  title = {Crystal nucleation in sheared colloidal glasses (extended)},
  year = {2020},
  doi = {10.5555/clean.2020}
}
@article{retracted2019,
  title = {A claim that did not survive},
  year = {2019},
  doi = {10.5555/retracted.2019}
}
@misc{preprint2021,
  title = {Shear-induced ordering, a preprint},
  year = {2021},
  doi = {10.5555/preprint.2021}
}
@article{published2021,
  title = {Shear-induced ordering},
  year = {2021},
  doi = {10.5555/pub.2021}
}
@misc{arxiv2022,
  title = {An arXiv-only study},
  year = {2022},
  doi = {10.48550/arXiv.2201.00001}
}
@article{nodoi2018,
  title = {Fast crystallisation of sheared colloidal suspensions},
  author = {Smith, Jo},
  year = {2018}
}
@article{ghost2017,
  title = {An entirely unknown manuscript about nothing},
  author = {Doe, Jane},
  year = {2017}
}
"#;

    async fn mount_bib_world(mock: &MockServer) {
        let plain = |doi: &str| json!({"DOI": doi, "type": "journal-article"});
        mount_doi(
            mock,
            "10.5555/clean.2020",
            Some(plain("10.5555/clean.2020")),
            None,
        )
        .await;
        mount_doi(
            mock,
            "10.5555/retracted.2019",
            Some(json!({
                "DOI": "10.5555/retracted.2019",
                "updated-by": [{"type": "retraction", "DOI": "10.5555/notice.2020", "updated": {"date-parts": [[2020, 6]]}}]
            })),
            None,
        )
        .await;
        mount_doi(
            mock,
            "10.5555/preprint.2021",
            Some(json!({
                "DOI": "10.5555/preprint.2021",
                "type": "posted-content",
                "subtype": "preprint",
                "relation": {"is-preprint-of": [{"id-type": "doi", "id": "10.5555/pub.2021"}]}
            })),
            None,
        )
        .await;
        mount_doi(
            mock,
            "10.5555/pub.2021",
            Some(plain("10.5555/pub.2021")),
            None,
        )
        .await;
        mount_doi(
            mock,
            "10.48550/arxiv.2201.00001",
            None,
            Some(json!({
                "types": {"resourceTypeGeneral": "Preprint"},
                "relatedIdentifiers": [
                    {"relationType": "IsPreprintOf", "relatedIdentifierType": "DOI", "relatedIdentifier": "10.5555/pub.2022"}
                ]
            })),
        )
        .await;
        mount_doi(
            mock,
            "10.5555/pub.2022",
            Some(plain("10.5555/pub.2022")),
            None,
        )
        .await;
        mount_doi(
            mock,
            "10.5555/found.2018",
            Some(plain("10.5555/found.2018")),
            None,
        )
        .await;
        Mock::given(peer::is(Action::Words))
            .and(peer::has("Fast crystallisation"))
            .respond_with(peer::reply(
                json!({"verification":{"status":"verified"},"paper": {
                    "doi": "10.5555/found.2018",
                    "title": "Fast crystallisation of sheared colloidal suspensions",
                    "date": {"year": 2018},
                    "authors": [{"family": "Smith"}, {"family": "Jones"}]
                }}),
            ))
            .mount(mock)
            .await;

        Mock::given(peer::is(Action::Words))
            .and(peer::has("entirely unknown manuscript"))
            .respond_with(peer::reply(json!({})))
            .mount(mock)
            .await;
    }

    #[tokio::test]
    async fn a_bibtex_paste_reports_dois_retractions_upgrades_and_duplicates() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        mount_bib_world(&mock).await;

        let text = server(&mock)
            .check_bibliography(Parameters(args(BIB)))
            .await;

        assert!(
            text.starts_with(
                "BIBLIOGRAPHY CHECK (BibTeX): 8 entries, 6 with a DOI, 1 DOI(s) found from titles"
            ),
            "{text}"
        );
        assert!(
            text.contains("[clean2020] OK doi:10.5555/clean.2020 (article)"),
            "{text}"
        );
        assert!(
            text.contains("[retracted2019] RETRACTED doi:10.5555/retracted.2019"),
            "{text}"
        );
        assert!(
            text.contains("    retracted by doi:10.5555/notice.2020 on 2020-06"),
            "{text}"
        );
        assert!(
            text.contains("[preprint2021] UPGRADE doi:10.5555/preprint.2021"),
            "{text}"
        );
        assert!(
            text.contains("preprint (Crossref type posted-content); published version doi:10.5555/pub.2021. Cite the published version."),
            "{text}"
        );
        assert!(
            text.contains("[arxiv2022] UPGRADE doi:10.48550/arxiv.2201.00001"),
            "{text}"
        );
        assert!(
            text.contains("published version doi:10.5555/pub.2022"),
            "{text}"
        );
        assert!(
            text.contains("[nodoi2018] OK doi:10.5555/found.2018"),
            "{text}"
        );
        assert!(
            text.contains("DOI found from the title: doi:10.5555/found.2018 (title overlap 100%"),
            "{text}"
        );
        assert!(text.contains("[ghost2017] NO DOI (article)"), "{text}");
        assert!(
            text.contains("no DOI; no record matches the title"),
            "{text}"
        );
        assert!(text.contains("Duplicates:"), "{text}");
        assert!(
            text.contains("- [clean2020], [clean2020b]: same DOI doi:10.5555/clean.2020"),
            "{text}"
        );
        assert!(
            text.contains("- [preprint2021], [published2021]: preprint doi:10.5555/preprint.2021 and its published version doi:10.5555/pub.2021"),
            "{text}"
        );
        assert!(text.contains("2 duplicate group(s)"), "{text}");
        assert!(
            crate::http_error::upstream_failure_report(&text).is_none(),
            "{text}"
        );
    }

    #[test]
    fn a_retracted_article_is_found_behind_the_mark_of_its_title() {
        let title = "Stimulus-triggered fate conversion of somatic cells into pluripotency";
        let entries = parse_bibtex(&format!(
            "@article{{k, title={{{title}}}, author={{Obokata, Haruko}}, year={{2014}}}}"
        ))
        .unwrap();
        let answer = json!({
            "doi": "10.5555/article",
            "title": format!("RETRACTED ARTICLE: {title}"),
            "date": {"year": 2014},
            "authors": [{"family": "Obokata", "given": "Haruko"}]
        });
        let found = accept_title_match(&entries[0], &answer);
        assert!(
            matches!(&found, Found::FromTitle { doi, overlap, .. } if doi == "10.5555/article" && *overlap > 0.99),
            "{found:?}"
        );
    }

    #[test]
    fn a_title_match_says_what_it_compared_and_a_title_alone_is_not_enough() {
        let title = "Fast crystallisation of sheared colloidal suspensions";
        let entry = |fields: &str| {
            parse_bibtex(&format!("@article{{k, title={{{title}}}{fields}}}"))
                .unwrap()
                .remove(0)
        };
        let record = |year: Value, authors: Value| {
            json!({
                "doi": "10.5555/found.2018",
                "title": title,
                "date": {"year": year},
                "authors": authors
            })
        };
        let full = record(json!(2018), json!([{"family": "Smith"}]));
        let compared = |entry: &BibEntry, answer: &Value| match accept_title_match(entry, answer) {
            Found::FromTitle { compared, .. } => compared,
            other => panic!("{other:?}"),
        };
        let both = entry(", author={Smith, Jo}, year={2018}");
        assert_eq!(
            compared(&both, &full),
            "year and first author do not conflict"
        );
        assert_eq!(
            compared(&both, &record(json!(2018), json!([]))),
            "the year does not conflict, no first author to compare"
        );
        assert_eq!(
            compared(&entry(", author={Smith, Jo}"), &full),
            "the first author does not conflict, no year to compare"
        );
        for (entry, answer) in [(entry(""), full), (both, record(Value::Null, Value::Null))] {
            assert!(
                matches!(
                    accept_title_match(&entry, &answer),
                    Found::Rejected(why) if why.contains("doi:10.5555/found.2018 has the same title, but no year")
                ),
                "{entry:?}"
            );
        }
    }

    #[test]
    fn the_doi_of_a_retracted_article_is_not_recommended() {
        let entry = parse_bibtex("@article{k, title={A claim that did not survive}}")
            .unwrap()
            .remove(0);
        let doi = "10.5555/retracted.2019";
        let found = Found::FromTitle {
            doi: doi.into(),
            overlap: 1.0,
            compared: "year and first author do not conflict",
        };
        let state = |notices: Vec<PublisherNotice>| {
            let facts = DoiFacts {
                notices,
                about: Vec::new(),
                preprint: None,
                unread: None,
            };
            HashMap::from([(doi.to_string(), DoiState::Read(facts))])
        };
        let row = row_for(&entry, &found, &state(Vec::new()));
        assert_eq!(row.status, Status::Ok);
        assert!(
            row.notes[0].ends_with("Add it to the entry."),
            "{:?}",
            row.notes
        );
        let row = row_for(
            &entry,
            &found,
            &state(vec![PublisherNotice {
                kind: NoticeKind::Retraction,
                doi: Some("10.5555/notice.2020".into()),
                date: None,
                from_title: false,
                source: "crossref".into(),
            }]),
        );
        assert_eq!(row.status, Status::Retracted);
        assert_eq!(
            row.notes,
            [
                "DOI found from the title: doi:10.5555/retracted.2019 (title overlap 100%, \
                 year and first author do not conflict).",
                "retracted by doi:10.5555/notice.2020 [source: crossref]"
            ]
        );
    }

    #[tokio::test]
    async fn a_retracted_published_version_is_not_recommended() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        let preprint = |published: &[&str]| {
            let published: Vec<Value> = published
                .iter()
                .map(|doi| json!({"id-type": "doi", "id": doi}))
                .collect();
            json!({"type": "posted-content", "relation": {"is-preprint-of": published}})
        };
        let retracted = json!({
            "type": "journal-article",
            "updated-by": [{"type": "retraction", "DOI": "10.5555/notice.2023", "updated": {"date-parts": [[2023, 4]]}}]
        });
        for (doi, record) in [
            (
                "10.5555/pre.one",
                Some(preprint(&["10.5555/pub.retracted"])),
            ),
            (
                "10.5555/pre.two",
                Some(preprint(&["10.5555/pub.retracted", "10.5555/pub.sound"])),
            ),
            (
                "10.5555/pre.three",
                Some(preprint(&["10.5555/pub.unknown"])),
            ),
            ("10.5555/pub.retracted", Some(retracted)),
            (
                "10.5555/pub.sound",
                Some(json!({"type": "journal-article"})),
            ),
        ] {
            mount_doi(&mock, doi, record, None).await;
        }

        let bib = "@misc{one, title={One}, doi={10.5555/pre.one}}\n\
                   @misc{two, title={Two}, doi={10.5555/pre.two}}\n\
                   @misc{three, title={Three}, doi={10.5555/pre.three}}";
        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[1..11],
            [
                "Summary: 1 RETRACTED, 2 UPGRADE; 0 duplicate group(s)",
                "[one] RETRACTED doi:10.5555/pre.one (misc)",
                "    preprint (Crossref type posted-content)",
                "    published version doi:10.5555/pub.retracted: retracted by doi:10.5555/notice.2023 on 2023-04 [source: crossref]. Do not cite it as sound work.",
                "[two] UPGRADE doi:10.5555/pre.two (misc)",
                "    preprint (Crossref type posted-content); published version doi:10.5555/pub.sound. Cite the published version.",
                "    published version doi:10.5555/pub.retracted: retracted by doi:10.5555/notice.2023 on 2023-04 [source: crossref]. Do not cite it as sound work.",
                "[three] UPGRADE doi:10.5555/pre.three (misc)",
                "    preprint (Crossref type posted-content); published version doi:10.5555/pub.unknown. Cite the published version.",
                "    published version doi:10.5555/pub.unknown was not checked for a retraction: no Crossref or DataCite record was read",
            ],
            "{text}"
        );
    }

    #[test]
    fn published_versions_are_read_once_and_in_the_order_of_the_paste() {
        let read = |published: Vec<String>| {
            DoiState::Read(DoiFacts {
                notices: Vec::new(),
                about: Vec::new(),
                preprint: Some(PreprintFacts {
                    published,
                    basis: "Crossref type posted-content",
                    publisher_checked: true,
                }),
                unread: None,
            })
        };
        let entry = |n: usize| format!("10.5555/pre.{n}");
        let version = |n: usize| format!("10.5555/pub.{n}");
        let mut states: HashMap<String, DoiState> = (0..40)
            .map(|n| (entry(n), read(vec![version(n), version(0)])))
            .collect();
        // Listed in the paste as well, so its record was read before.
        states.insert(version(1), read(Vec::new()));
        let founds: Vec<Found> = (0..40).map(|n| Found::Given(entry(n))).collect();
        let expected: Vec<String> = std::iter::once(0)
            .chain(2..40)
            .take(MAX_PUBLISHED_READS)
            .map(version)
            .collect();
        assert_eq!(unread_published_versions(&founds, &states), expected);
        let limit = format!("up to {MAX_PUBLISHED_READS} published versions");
        assert!(include_str!("../../../README.md").contains(&limit));
    }

    #[test]
    fn text_of_an_entry_or_a_record_starts_no_line_of_its_own() {
        let entry = BibEntry {
            key: "k]\u{2028}[forged] OK".into(),
            ..parse_bibtex("@article{k, title={A title}, doi={10.5555/clean.2020}}")
                .unwrap()
                .remove(0)
        };
        let doi = "10.5555/clean.2020";
        let states = HashMap::from([(
            doi.to_string(),
            DoiState::Upstream("RATE LIMITED\r\nERROR doi.org : 500".into()),
        )]);
        let text = render_check("BibTeX", &[entry], &[Found::Given(doi.into())], &states);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[2..4],
            [
                "[k] [forged] OK] UPSTREAM doi:10.5555/clean.2020 (article)",
                "    RATE LIMITED ERROR doi.org : 500"
            ],
            "{text}"
        );
    }

    #[test]
    fn a_versioned_preprint_doi_is_a_preprint_and_a_journal_article_is_not() {
        for doi in [
            "10.1101/2020.01.01.123456",
            "10.1101/2020.01.01.123456v2",
            "10.1101/2020.01.01.123456.v2",
            "10.1101/123456v1",
            "10.64898/2025.12.01.691234",
        ] {
            assert!(is_preprint_doi(doi), "{doi}");
        }
        for doi in [
            "10.1101/gr.123456.111",
            "10.1101/cshperspect.a123456",
            "10.1101/2020.01.01.123456v",
        ] {
            assert!(!is_preprint_doi(doi), "{doi}");
        }
    }

    #[test]
    fn the_entry_limit_counts_an_ris_record_without_its_end() {
        let record = "TY  - JOUR\nTI  - A title\nER  - \n";
        let full = record.repeat(AUDIT_BIB_MAX_ENTRIES);
        assert_eq!(parse_ris(&full).unwrap().len(), AUDIT_BIB_MAX_ENTRIES);
        for last in [record, "TY  - JOUR\nTI  - A title\n"] {
            let error = parse_ris(&format!("{full}{last}")).unwrap_err();
            assert!(error.contains("more than 2000 entries"), "{error}");
        }
    }

    #[test]
    fn the_doi_of_a_retraction_notice_is_named_and_not_given_to_an_entry() {
        let doi = "10.5555/notice.2020";
        let outcome = DoiOutcome::Resolved {
            metadata: json!({"doi": doi, "title": "Retracted: A claim that did not survive"}),
            provider: Some(json!({
                "crossref": {
                    "DOI": doi,
                    "title": ["Retracted: A claim that did not survive"],
                    "update-to": [{"type": "retraction", "DOI": "10.5555/retracted.2019"}]
                }
            })),
            provider_error: None,
            corpus_notices: None,
        };
        let states = HashMap::from([(doi.to_string(), state_from_outcome(doi, &outcome))]);
        let entries = parse_bibtex(
            "@article{given, title={A claim}, doi={10.5555/notice.2020}}
             @article{bare, title={A claim that did not survive}}",
        )
        .unwrap();
        let founds = [
            Found::Given(doi.into()),
            Found::FromTitle {
                doi: doi.into(),
                overlap: 0.9,
                compared: "year and first author do not conflict",
            },
        ]
        .map(|found| unless_a_notice(found, &states));

        let text = render_check("BibTeX", &entries, &founds, &states);

        assert!(
            text.contains(
                "[given] OK doi:10.5555/notice.2020 (article)\n    \
                 this record is the retraction notice for doi:10.5555/retracted.2019\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "[bare] NO DOI (article)\n    no DOI; not guessed: closest record \
                 doi:10.5555/notice.2020 is the retraction notice for doi:10.5555/retracted.2019\n"
            ),
            "{text}"
        );
        assert!(text.contains("0 DOI(s) found from titles"), "{text}");
    }

    #[tokio::test]
    async fn an_ris_paste_is_read_and_checked() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        mount_doi(
            &mock,
            "10.5555/retracted.2019",
            Some(json!({
                "DOI": "10.5555/retracted.2019",
                "updated-by": [{"type": "retraction", "DOI": "10.5555/notice.2020"}]
            })),
            None,
        )
        .await;
        let ris = "TY  - JOUR\nID  - lee2019\nAU  - Lee, Kim\nTI  - A claim that did\n     not survive\nPY  - 2019///\nJO  - Journal of Mock Results\nDO  - 10.5555/retracted.2019\nER  - \n";

        let text = server(&mock)
            .check_bibliography(Parameters(args(ris)))
            .await;

        assert!(
            text.starts_with("BIBLIOGRAPHY CHECK (RIS): 1 entries, 1 with a DOI"),
            "{text}"
        );
        assert!(
            text.contains("[lee2019] RETRACTED doi:10.5555/retracted.2019 (article)"),
            "{text}"
        );
    }

    #[test]
    fn ris_records_become_entries_with_their_fields() {
        let ris = "\u{feff}TY  - JOUR\nID  - a1\nA1  - Ng, Ana\nAU  - Roe, Rae\nT1  - First title\nPY  - 2018/05/01\nJF  - Journal One\nVL  - 7\nIS  - 2\nSP  - 100\nEP  - 110\nUR  - https://doi.org/10.5555/AA.1\nER  - \n\nTY  - CONF\nTI  - Second title\nDA  - 2020\nDO  - not-a-doi\n";
        let entries = parse_ris(ris).unwrap();
        assert_eq!(entries.len(), 2);
        let first = &entries[0];
        assert_eq!(first.key, "a1");
        assert_eq!(first.entry_type, "article");
        assert_eq!(first.authors, ["Ng, Ana", "Roe, Rae"]);
        assert_eq!(first.title.as_deref(), Some("First title"));
        assert_eq!(first.year, Some(2018));
        assert_eq!(first.journal.as_deref(), Some("Journal One"));
        assert_eq!(
            (first.volume.as_deref(), first.issue.as_deref()),
            (Some("7"), Some("2"))
        );
        assert_eq!(first.pages.as_deref(), Some("100-110"));
        assert_eq!(first.doi.as_deref(), Some("10.5555/aa.1"));
        let second = &entries[1];
        assert_eq!(second.key, "ris2");
        assert_eq!(second.entry_type, "inproceedings");
        assert_eq!(second.year, Some(2020));
        assert_eq!(second.doi, None);
        assert_eq!(second.malformed_doi.as_deref(), Some("not-a-doi"));
    }

    #[tokio::test]
    async fn forcing_the_wrong_format_finds_no_entries() {
        let mock = MockServer::start().await;
        let mut request = args("TY  - JOUR\nTI  - Something\nER  - \n");
        request.format = BibFormat::Bibtex;

        let text = server(&mock).check_bibliography(Parameters(request)).await;

        assert_eq!(text, "CLIENT ERROR: no BibTeX entries found in the text.");
    }

    #[tokio::test]
    async fn a_different_title_is_not_accepted_as_the_missing_doi() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(peer::is(Action::Words))
            .respond_with(peer::reply(json!({"paper": {
                "doi": "10.5555/other.1999",
                "title": "Completely unrelated work on weather",
                "date": {"year": 1999}
            }})))
            .mount(&mock)
            .await;

        Mock::given(peer::is(Action::Ranking))
            .respond_with(peer::reply(json!([])))
            .mount(&mock)
            .await;

        let bib = "@article{x, title={Fast crystallisation of sheared colloidal suspensions}, year={2018}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert!(text.contains("[x] NO DOI (article)"), "{text}");
        assert!(
            text.contains(
                "no DOI; not guessed: closest record doi:10.5555/other.1999 has a different title"
            ),
            "{text}"
        );
        assert!(!text.contains("DOI found from the title"), "{text}");
    }

    #[tokio::test]
    async fn resolve_missing_dois_false_makes_no_title_lookup() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
        let mut request =
            args("@article{x, title={Fast crystallisation of sheared colloidal suspensions}}");
        request.resolve_missing_dois = false;

        let text = server(&mock).check_bibliography(Parameters(request)).await;

        assert!(
            text.contains("no DOI; resolve_missing_dois is false, so no lookup was made"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_429_on_one_lookup_marks_the_entry_upstream_with_its_retry_after() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/handles/{}", enc("10.5555/slow.1"))))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"responseCode": 1})))
            .mount(&mock)
            .await;
        Mock::given(peer::is(Action::Doi))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "30")
                    .set_body_json(json!({"message": "Daily limit reached"})),
            )
            .mount(&mock)
            .await;

        let bib = "@article{slow, title={Slow}, doi={10.5555/slow.1}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert!(
            text.contains("[slow] UPSTREAM doi:10.5555/slow.1"),
            "{text}"
        );
        assert!(text.contains("RATE LIMITED 10.5555/slow.1 : 429 Too Many Requests: Daily limit reached (Retry-After: 30)"), "{text}");
        assert!(!text.contains("] OK"), "{text}");
        let mut result = CallToolResult::success(vec![ContentBlock::text(text)]);
        crate::server::promote_upstream_failure(&mut result);
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(
            (
                structured["http_status"].as_u64(),
                structured["retry_after"].as_str()
            ),
            (Some(429), Some("30"))
        );
    }

    #[tokio::test]
    async fn a_402_on_one_lookup_marks_the_entry_upstream_with_its_retry_after() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/handles/{}", enc("10.5555/paid.1"))))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"responseCode": 1})))
            .mount(&mock)
            .await;
        Mock::given(peer::is(Action::Doi))
            .respond_with(
                ResponseTemplate::new(402)
                    .insert_header("retry-after", "86400")
                    .set_body_json(json!({"message": "Plan required"})),
            )
            .mount(&mock)
            .await;

        let bib = "@article{paid, title={Paid}, doi={10.5555/paid.1}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert!(
            text.contains("[paid] UPSTREAM doi:10.5555/paid.1"),
            "{text}"
        );
        let report = crate::http_error::upstream_failure_report(&text).unwrap();
        assert_eq!(
            (report.kind, report.http_status),
            ("payment_required", Some(402))
        );
        assert_eq!(report.retry_after.as_deref(), Some("86400"));
    }

    async fn mount_registered_and_in_corpus(mock: &MockServer, doi: &str) {
        Mock::given(method("GET"))
            .and(path(format!("/handles/{}", enc(doi))))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"responseCode": 1})))
            .mount(mock)
            .await;
        Mock::given(peer::is(Action::Doi))
            .respond_with(peer::reply(json!({"doi": doi, "title": "A mock record"})))
            .mount(mock)
            .await;
    }

    async fn assert_provider_stop(
        text: &str,
        key: &str,
        marker: &str,
        kind: &str,
        status: u64,
        retry_after: &str,
    ) {
        assert!(text.contains(&format!("[{key}] UPSTREAM doi:")), "{text}");
        assert!(text.contains(marker), "{text}");
        assert!(!text.contains("UNCHECKED"), "{text}");
        assert!(!text.contains("] OK"), "{text}");
        let mut result = CallToolResult::success(vec![ContentBlock::text(text.to_string())]);
        crate::server::promote_upstream_failure(&mut result);
        assert_eq!(result.is_error, Some(true), "{text}");
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["kind"], kind);
        assert_eq!(structured["http_status"].as_u64(), Some(status));
        assert_eq!(structured["retry_after"], retry_after);
    }

    #[tokio::test]
    async fn a_registered_doi_with_no_corpus_or_publisher_record_is_broken() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let doi = "10.5555/no.record";
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/handles/{}", enc(doi))))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"responseCode": 1})))
            .mount(&mock)
            .await;
        Mock::given(peer::is(Action::Doi))
            .and(peer::has(doi))
            .respond_with(peer::reply(serde_json::Value::Null))
            .expect(1)
            .mount(&mock)
            .await;
        for (verb, route) in [
            ("GET", format!("/works/{}", enc(doi))),
            ("GET", format!("/dois/{}", enc(doi))),
        ] {
            Mock::given(method(verb))
                .and(path(route))
                .respond_with(ResponseTemplate::new(404))
                .mount(&mock)
                .await;
        }
        let bib =
            format!("@article{{k, title={{Registered, but nobody holds it}}, doi={{{doi}}}}}");

        let text = server(&mock)
            .check_bibliography(Parameters(args(&bib)))
            .await;

        assert!(text.contains(&format!("[k] BROKEN doi:{doi}")), "{text}");
        assert!(
            text.contains("not in the OokCite corpus and no Crossref or DataCite record"),
            "{text}"
        );
        assert!(!text.contains("not registered"), "{text}");
        assert!(
            !text.contains("UPSTREAM") && !text.contains("UNCHECKED"),
            "{text}"
        );
    }

    /// The places that produce a BROKEN verdict, counted in the non-test
    /// source. A new producer changes a count and fails here until the README
    /// list and the pin tests are updated.
    #[test]
    fn the_broken_producers_are_the_three_the_readme_lists() {
        fn production(source: &str) -> &str {
            source.split("\n#[cfg(test)]\nmod tests").next().unwrap()
        }
        let server = [
            production(include_str!("../../server.rs")),
            production(include_str!("../providers_io.rs")),
            production(include_str!("../probes.rs")),
        ]
        .join("\n");
        let audit = production(include_str!("../../bib_audit.rs"));
        let check = production(include_str!("check_bibliography.rs"));
        assert_eq!(
            server.matches("DoiOutcome::Broken(").count(),
            2,
            "doi.org 100; no record"
        );
        assert_eq!(
            audit.matches("status: AuditStatus::Broken").count(),
            2,
            "malformed; outcome"
        );
        assert_eq!(
            check.matches("row.status = Status::Broken;").count(),
            2,
            "malformed; state"
        );
        assert_eq!(
            check.matches("DoiState::Broken(").count(),
            2,
            "built from an outcome; matched"
        );

        for readme in [
            include_str!("../../../README.md"),
            include_str!("../../../npm/README.md"),
        ] {
            let flat = readme.split_whitespace().collect::<Vec<_>>().join(" ");
            assert!(
                flat.contains("`BROKEN` in exactly three cases"),
                "README lacks the BROKEN list"
            );
            assert!(flat.contains("its `doi` field is not a DOI"));
            for reason in [
                crate::bib_audit::BROKEN_NOT_REGISTERED,
                crate::bib_audit::BROKEN_NO_RECORD,
            ] {
                assert!(
                    flat.contains(&format!("`{reason}`")),
                    "README lacks `{reason}`"
                );
            }
            assert!(flat.contains(
                "A 404 from doi.org whose body is not the `responseCode` 100 verdict is `UPSTREAM`."
            ),);
            assert!(
                !flat.contains("only `responseCode` 100"),
                "stale, too broad"
            );
        }
    }

    #[tokio::test]
    async fn a_malformed_doi_field_is_broken_without_any_request() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
        let bib = "@article{k, title={Not a real identifier}, doi={soon}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert!(text.contains("[k] BROKEN"), "{text}");
        assert!(text.contains("the doi field `soon` is not a DOI"), "{text}");
        assert!(
            !text.contains("UPSTREAM") && !text.contains("UNCHECKED"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn a_publisher_refusal_with_a_corpus_record_is_an_unchecked_success_row() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let doi = "10.5555/publisher.refused";
        let table: [(&str, u16, &str); 4] = [
            ("crossref", 403, "ACCESS DENIED"),
            ("crossref", 401, "ACCESS DENIED"),
            ("datacite", 403, "ACCESS DENIED"),
            ("datacite", 422, "ERROR"),
        ];
        for (publisher, status, marker) in table {
            let mock = MockServer::start().await;
            mount_registered_and_in_corpus(&mock, doi).await;
            let refusing = if publisher == "crossref" {
                format!("/works/{}", enc(doi))
            } else {
                Mock::given(method("GET"))
                    .and(path(format!("/works/{}", enc(doi))))
                    .respond_with(ResponseTemplate::new(404))
                    .mount(&mock)
                    .await;
                format!("/dois/{}", enc(doi))
            };
            Mock::given(method("GET"))
                .and(path(refusing))
                .respond_with(
                    ResponseTemplate::new(status).set_body_json(json!({"message": "nope"})),
                )
                .mount(&mock)
                .await;
            let bib = format!("@article{{k, title={{A mock record}}, doi={{{doi}}}}}");

            let text = server(&mock)
                .check_bibliography(Parameters(args(&bib)))
                .await;

            let case = format!("{publisher} {status}: {text}");
            assert!(text.contains(&format!("[k] UNCHECKED doi:{doi}")), "{case}");
            assert!(text.contains(&format!("not checked: {marker}")), "{case}");
            assert!(text.contains(&format!("{status} ")), "{case}");
            assert!(
                !text.contains("UPSTREAM") && !text.contains("BROKEN") && !text.contains("] OK"),
                "{case}"
            );
            assert!(
                crate::http_error::upstream_failure_report(&text).is_none(),
                "a publisher refusal on a registered DOI is a success result: {case}"
            );
            let mut result = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
            crate::server::promote_upstream_failure(&mut result);
            assert_ne!(result.is_error, Some(true), "{case}");
        }
    }

    #[tokio::test]
    async fn a_crossref_429_marks_the_entry_upstream_and_the_result_an_error() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        mount_registered_and_in_corpus(&mock, "10.5555/crossref.429").await;
        Mock::given(method("GET"))
            .and(path(format!("/works/{}", enc("10.5555/crossref.429"))))
            .respond_with(
                ResponseTemplate::new(429)
                    .insert_header("retry-after", "45")
                    .set_body_json(json!({"message": "Slow down"})),
            )
            .mount(&mock)
            .await;
        let bib = "@article{c429, title={Throttled at Crossref}, doi={10.5555/crossref.429}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert_provider_stop(&text, "c429", "RATE LIMITED", "rate_limited", 429, "45").await;
    }

    #[tokio::test]
    async fn a_crossref_402_marks_the_entry_upstream_and_the_result_an_error() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        mount_registered_and_in_corpus(&mock, "10.5555/crossref.402").await;
        Mock::given(method("GET"))
            .and(path(format!("/works/{}", enc("10.5555/crossref.402"))))
            .respond_with(
                ResponseTemplate::new(402)
                    .insert_header("retry-after", "600")
                    .set_body_json(json!({"message": "Plan required"})),
            )
            .mount(&mock)
            .await;
        let bib = "@article{c402, title={Walled at Crossref}, doi={10.5555/crossref.402}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert_provider_stop(
            &text,
            "c402",
            "PAYMENT REQUIRED",
            "payment_required",
            402,
            "600",
        )
        .await;
    }

    #[tokio::test]
    async fn a_datacite_402_marks_the_entry_upstream_and_the_result_an_error() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        mount_registered_and_in_corpus(&mock, "10.5555/datacite.402").await;
        Mock::given(method("GET"))
            .and(path(format!("/works/{}", enc("10.5555/datacite.402"))))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/dois/{}", enc("10.5555/datacite.402"))))
            .respond_with(
                ResponseTemplate::new(402)
                    .insert_header("retry-after", "900")
                    .set_body_json(json!({"errors": [{"title": "Plan required"}]})),
            )
            .mount(&mock)
            .await;
        let bib = "@misc{d402, title={Walled at DataCite}, doi={10.5555/datacite.402}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert_provider_stop(
            &text,
            "d402",
            "PAYMENT REQUIRED",
            "payment_required",
            402,
            "900",
        )
        .await;
    }

    #[tokio::test]
    async fn a_datacite_429_marks_the_entry_upstream_and_the_result_an_error() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        mount_registered_and_in_corpus(&mock, "10.5555/datacite.429").await;
        Mock::given(method("GET"))
            .and(path(format!("/works/{}", enc("10.5555/datacite.429"))))
            .respond_with(ResponseTemplate::new(404))
            .mount(&mock)
            .await;
        Mock::given(method("GET"))
            .and(path(format!("/dois/{}", enc("10.5555/datacite.429"))))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "20"))
            .mount(&mock)
            .await;
        let bib = "@misc{d429, title={Throttled at DataCite}, doi={10.5555/datacite.429}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert_provider_stop(&text, "d429", "RATE LIMITED", "rate_limited", 429, "20").await;
    }

    #[tokio::test]
    async fn a_doi_org_refusal_is_an_error_result_with_its_own_status() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let table: [(u16, &str); 5] = [
            (400, "error"),
            (401, "access_denied"),
            (403, "access_denied"),
            (409, "error"),
            (422, "error"),
        ];
        for (status, kind) in table {
            let mock = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(format!("/handles/{}", enc("10.5555/refused.1"))))
                .respond_with(
                    ResponseTemplate::new(status).set_body_json(json!({"message": "nope"})),
                )
                .mount(&mock)
                .await;
            let bib = "@article{k, title={A paper that exists}, doi={10.5555/refused.1}}";

            let text = server(&mock)
                .check_bibliography(Parameters(args(bib)))
                .await;

            assert!(
                text.contains("[k] UPSTREAM doi:10.5555/refused.1"),
                "{status}: {text}"
            );
            assert!(
                !text.contains("BROKEN") && !text.contains("not registered"),
                "{status}: {text}"
            );
            assert!(text.contains(&format!("{status} ")), "{status}: {text}");
            let mut result = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
            crate::server::promote_upstream_failure(&mut result);
            assert_eq!(result.is_error, Some(true), "{status}: {text}");
            let structured = result.structured_content.unwrap();
            assert_eq!(structured["kind"], kind, "{status}");
            assert_eq!(structured["http_status"], status, "{status}");
            assert!(
                structured["message"]
                    .as_str()
                    .unwrap()
                    .contains("doi:10.5555/refused.1"),
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn an_oversized_or_redirecting_doi_org_answer_stops_the_entry() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let bib = "@article{k, title={A paper that exists}, doi={10.5555/odd.1}}";
        let handle = format!("/handles/{}", enc("10.5555/odd.1"));
        let big = json!({"responseCode": 1, "padding": "x".repeat(crate::constants::PROVIDER_BODY_LIMIT + 1024)});
        let answers = [
            (
                ResponseTemplate::new(200).set_body_json(big),
                "provider response exceeded",
            ),
            (
                ResponseTemplate::new(302).insert_header("location", "https://evil.example/x"),
                "provider redirect refused",
            ),
        ];
        for (answer, cause) in answers {
            let mock = MockServer::start().await;
            Mock::given(method("GET"))
                .and(path(handle.clone()))
                .respond_with(answer)
                .mount(&mock)
                .await;

            let text = server(&mock)
                .check_bibliography(Parameters(args(bib)))
                .await;

            assert!(
                text.contains("[k] UPSTREAM doi:10.5555/odd.1"),
                "{cause}: {text}"
            );
            assert!(text.contains(cause), "{cause}: {text}");
            assert!(
                !text.contains("UNCHECKED") && !text.contains("BROKEN"),
                "{text}"
            );
            let mut result = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
            crate::server::promote_upstream_failure(&mut result);
            assert_eq!(result.is_error, Some(true), "{cause}: {text}");
        }
    }

    #[tokio::test]
    async fn a_transport_failure_is_an_error_result_that_keeps_the_doi_and_the_cause() {
        use crate::server::discovery::test_support::{closed_base, handle_ok, split};
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let slow = MockServer::start().await;
        handle_ok(&slow, "10.5555/t.4").await;
        Mock::given(method("GET"))
            .and(path(format!("/works/{}", enc("10.5555/t.4"))))
            .respond_with(ResponseTemplate::new(200).set_delay(std::time::Duration::from_secs(3)))
            .mount(&slow)
            .await;
        let bib = "@article{k, title={A paper that exists}, doi={10.5555/t.4}}";
        for (elsewhere, cause) in [
            (slow.uri(), "timed out reading 127.0.0.1"),
            (closed_base(), "could not connect to 127.0.0.1"),
        ] {
            let text = split(&slow, &elsewhere)
                .check_bibliography(Parameters(args(bib)))
                .await;

            assert!(text.contains("[k] UPSTREAM doi:10.5555/t.4"), "{text}");
            assert!(
                text.contains(&format!("UNREACHABLE 10.5555/t.4 : {cause}")),
                "{text}"
            );
            assert!(!text.contains("UNCHECKED"), "{text}");
            let mut result = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
            crate::server::promote_upstream_failure(&mut result);
            assert_eq!(result.is_error, Some(true), "{text}");
            assert_eq!(result.structured_content.unwrap()["kind"], "unreachable");
        }
    }

    #[tokio::test]
    async fn a_doi_org_429_marks_the_entry_upstream_not_broken() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path(format!("/handles/{}", enc("10.5555/handle.429"))))
            .respond_with(ResponseTemplate::new(429).insert_header("retry-after", "15"))
            .mount(&mock)
            .await;
        let bib = "@article{h429, title={Throttled at doi.org}, doi={10.5555/handle.429}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert!(!text.contains("BROKEN"), "{text}");
        assert_provider_stop(&text, "h429", "RATE LIMITED", "rate_limited", 429, "15").await;
    }

    #[tokio::test]
    async fn a_402_on_a_title_lookup_makes_the_result_an_error() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(peer::is(Action::Words))
            .respond_with(
                ResponseTemplate::new(402)
                    .insert_header("retry-after", "3600")
                    .set_body_json(json!({"message": "Plan required"})),
            )
            .mount(&mock)
            .await;

        Mock::given(peer::is(Action::Ranking))
            .respond_with(peer::reply(json!([])))
            .mount(&mock)
            .await;

        let bib = "@article{t402, title={Fast crystallisation of sheared colloidal suspensions}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert!(text.contains("[t402] UPSTREAM"), "{text}");
        let mut result = CallToolResult::success(vec![ContentBlock::text(text.clone())]);
        crate::server::promote_upstream_failure(&mut result);
        assert_eq!(result.is_error, Some(true), "{text}");
        assert_eq!(
            result.structured_content.unwrap()["http_status"].as_u64(),
            Some(402)
        );
    }

    #[test]
    fn a_failed_title_lookup_note_starts_with_the_provider_marker() {
        let entry = parse_bibtex(
            "@article{k, title={Fast crystallisation of sheared colloidal suspensions}}",
        )
        .unwrap()
        .remove(0);
        for (error, kind, status, retry_after) in [
            (
                "RATE LIMITED: 429 Too Many Requests: Daily limit reached (Retry-After: 30)",
                "rate_limited",
                429,
                "30",
            ),
            (
                "RATE LIMITED 10.5555/q.1 : 429 Too Many Requests: Daily limit reached (Retry-After: 30)",
                "rate_limited",
                429,
                "30",
            ),
            (
                "PAYMENT REQUIRED: 402 Payment Required: Plan required (Retry-After: 3600)",
                "payment_required",
                402,
                "3600",
            ),
            (
                "PAYMENT REQUIRED 10.5555/q.1 : 402 Payment Required: Plan required (Retry-After: 3600)",
                "payment_required",
                402,
                "3600",
            ),
            (
                "TEMPORARY ERROR: 503 Service Unavailable: restarting (Retry-After: 5)",
                "temporary_error",
                503,
                "5",
            ),
            (
                "TEMPORARY ERROR 10.5555/q.1 : 503 Service Unavailable: restarting (Retry-After: 5)",
                "temporary_error",
                503,
                "5",
            ),
        ] {
            let found = Found::Failed(error.into());
            let row = row_for(&entry, &found, &HashMap::new());
            assert_eq!(row.status, Status::Upstream, "{error}");
            assert_eq!(row.notes, [error]);

            let text = render_check(
                "BibTeX",
                std::slice::from_ref(&entry),
                std::slice::from_ref(&found),
                &HashMap::new(),
            );
            let report = crate::http_error::upstream_failure_report(&text)
                .unwrap_or_else(|| panic!("no upstream failure in: {text}"));
            assert_eq!(
                (
                    report.kind,
                    report.http_status,
                    report.retry_after.as_deref()
                ),
                (kind, Some(status), Some(retry_after)),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn a_provider_stop_on_a_title_lookup_keeps_its_status_and_retry_after() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        // Each query is a single resolution with an explicit intent.
        let titles = [
            (
                Action::Words,
                "Fast crystallisation of sheared colloidal suspensions",
            ),
            (Action::Words, "10.5555/queue.study of sheared colloids"),
        ];
        for (status, retry_after, marker, kind) in [
            (429, "30", "RATE LIMITED", "rate_limited"),
            (402, "3600", "PAYMENT REQUIRED", "payment_required"),
            (503, "0", "TEMPORARY ERROR", "temporary_error"),
        ] {
            for (route, title) in titles {
                let mock = MockServer::start().await;
                Mock::given(peer::is(route))
                    .respond_with(
                        ResponseTemplate::new(status)
                            .insert_header("retry-after", retry_after)
                            .set_body_json(json!({"message": "provider stop"})),
                    )
                    .mount(&mock)
                    .await;
                Mock::given(peer::is(Action::Ranking))
                    .respond_with(peer::reply(json!([])))
                    .mount(&mock)
                    .await;

                let bib = format!("@article{{k, title={{{title}}}}}");

                let text = server(&mock)
                    .check_bibliography(Parameters(args(&bib)))
                    .await;

                assert!(text.contains("[k] UPSTREAM ("), "{text}");
                assert!(text.contains(&format!("\n    {marker}")), "{text}");
                assert!(!text.contains("DOI lookup failed"), "{text}");
                let report = crate::http_error::upstream_failure_report(&text)
                    .unwrap_or_else(|| panic!("no upstream failure in: {text}"));
                assert_eq!(
                    (
                        report.kind,
                        report.http_status,
                        report.retry_after.as_deref()
                    ),
                    (kind, Some(status), Some(retry_after)),
                    "{route:?}: {text}"
                );
            }
        }
    }

    #[tokio::test]
    async fn one_title_lookup_makes_as_many_ookcite_calls_as_the_quota_check_counts() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        mount_bib_world(&mock).await;
        let bib = "@article{n, title={Fast crystallisation of sheared colloidal suspensions}, author={Smith, Jo}, year={2018}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert!(text.contains("[n] OK doi:10.5555/found.2018"), "{text}");
        let requests = mock.received_requests().await.unwrap();
        let title = requests
            .iter()
            .filter_map(peer::decode)
            .find(|r| r.action == Action::Words)
            .unwrap();
        let q = &title.data["inputs"][0];
        assert_eq!(
            q["title"],
            "Fast crystallisation of sheared colloidal suspensions"
        );
        assert_eq!(q["authors"], json!(["Smith"]));
        assert_eq!(q["year"], 2018);
        assert_eq!(q["live"], false);
        let ookcite_calls = requests
            .iter()
            .filter(|request| request.url.path() == "/api/citations")
            .count();
        assert_eq!(ookcite_calls, TITLE_LOOKUP_COST);
    }

    /// The resolver answered with the preprint, whose year the entry does not
    /// give, and the article in the ranking was not looked at.
    #[tokio::test]
    async fn an_entry_without_a_doi_gets_the_version_of_its_year() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        let version = |doi: &str, year: i64| {
            json!({
                "doi": doi,
                "title": "Fast crystallisation of sheared colloidal suspensions",
                "date": {"year": year},
                "authors": [{"family": "Smith"}]
            })
        };
        let preprint = version("10.5555/preprint.2017", 2017);
        let article = version("10.5555/found.2018", 2018);
        Mock::given(peer::is(Action::Words))
            .respond_with(peer::reply(
                json!({"verification":{"status":"verified"},"paper":article,
                "candidates":[{"metadata":preprint},{"metadata":article}]}),
            ))
            .expect(1)
            .mount(&mock)
            .await;
        mount_doi(
            &mock,
            "10.5555/found.2018",
            Some(json!({"DOI": "10.5555/found.2018", "type": "journal-article"})),
            None,
        )
        .await;
        let bib = "@article{n, title={Fast crystallisation of sheared colloidal suspensions}, author={Smith, Jo}, year={2018}}";

        let text = server(&mock)
            .check_bibliography(Parameters(args(bib)))
            .await;

        assert!(text.contains("[n] OK doi:10.5555/found.2018"), "{text}");
    }

    #[tokio::test]
    async fn the_quota_check_counts_every_call_a_title_lookup_makes() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
        let bib: String = (0..14)
            .map(|n| {
                format!("@article{{k{n}, title={{An entirely unknown manuscript number {n}}}}}\n")
            })
            .collect();

        let text = server(&mock)
            .check_bibliography(Parameters(args(&bib)))
            .await;

        assert!(
            text.starts_with("REFUSED: anonymous / no OOKCITE_API_KEY session"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn an_anonymous_paste_over_the_soft_cap_is_refused_before_any_request() {
        let _key = EnvGuard::unset("OOKCITE_API_KEY");
        let mock = MockServer::start().await;
        Mock::given(wiremock::matchers::any())
            .respond_with(ResponseTemplate::new(200))
            .expect(0)
            .mount(&mock)
            .await;
        let bib: String = (0..45)
            .map(|n| format!("@article{{k{n}, title={{Entry {n}}}, doi={{10.5555/many.{n}}}}}\n"))
            .collect();

        let text = server(&mock)
            .check_bibliography(Parameters(args(&bib)))
            .await;

        assert!(
            text.starts_with("REFUSED: anonymous / no OOKCITE_API_KEY session"),
            "{text}"
        );
    }

    #[test]
    fn a_malformed_doi_field_is_broken_and_not_searched() {
        let entry = parse_bibtex("@article{x, title={Some title here}, doi={nonsense}}")
            .unwrap()
            .remove(0);
        let row = row_for(&entry, &Found::Missing("x"), &HashMap::new());
        assert_eq!(row.status, Status::Broken);
        assert!(
            row.notes[0].contains("`nonsense` is not a DOI"),
            "{:?}",
            row.notes
        );
    }

    #[test]
    fn preprint_facts_read_crossref_and_datacite_and_the_arxiv_prefix() {
        let crossref = json!({"crossref": {
            "type": "posted-content",
            "relation": {"is-preprint-of": [{"id-type": "doi", "id": "https://doi.org/10.5555/PUB.1"}]}
        }});
        let facts = preprint_facts(&crossref, "10.1101/2020.01.01.1").unwrap();
        assert_eq!(facts.published, ["10.5555/pub.1"]);
        assert_eq!(facts.basis, "Crossref type posted-content");

        let datacite = json!({"datacite": {
            "types": {"resourceTypeGeneral": "Preprint"},
            "relatedIdentifiers": [
                {"relationType": "IsPreviousVersionOf", "relatedIdentifierType": "DOI", "relatedIdentifier": "10.5281/zenodo.2"},
                {"relationType": "IsPreprintOf", "relatedIdentifierType": "URL", "relatedIdentifier": "https://example.org"}
            ]
        }});
        let facts = preprint_facts(&datacite, "10.5281/zenodo.1").unwrap();
        assert!(
            facts.published.is_empty(),
            "only IsPreprintOf with a DOI counts: {facts:?}"
        );
        assert_eq!(facts.basis, "DataCite resource type Preprint");

        let by_prefix = preprint_facts(&json!({}), "10.48550/arxiv.2201.00001").unwrap();
        assert_eq!(by_prefix.basis, "arXiv DOI prefix");
        assert!(
            preprint_facts(&json!({"crossref": {"type": "journal-article"}}), "10.1/x").is_none()
        );
    }

    #[test]
    fn duplicate_titles_need_agreeing_years_and_authors_and_enough_letters() {
        let entries = parse_bibtex(
            "@article{a, title={Crystal nucleation in sheared colloidal glasses}, year={2020}, author={Ada Example}}
             @article{b, title={Crystal Nucleation in Sheared Colloidal Glasses.}, year={2020}, author={Example, Ada}}
             @article{c, title={Crystal nucleation in sheared colloidal glasses}, year={2015}}
             @article{d, title={Crystal nucleation in sheared colloidal glasses}, year={2021}}
             @article{e, title={Short}, year={2020}}
             @article{f, title={Short}, year={2020}}",
        )
        .unwrap();
        let none = vec![None; entries.len()];
        let groups = duplicate_groups(&entries, &none, &HashMap::new());
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert_eq!(groups[0].0, vec![0, 1]);
        assert_eq!(groups[0].1, "same title");
    }

    #[test]
    fn a_title_match_is_refused_on_a_year_or_first_author_conflict() {
        let entry = parse_bibtex(
            "@article{x, title={Fast crystallisation of sheared colloidal suspensions}, author={Smith, Jo}, year={2018}}",
        )
        .unwrap()
        .remove(0);
        let answer = |year: i64, family: &str| {
            json!({
                "doi": "10.5555/f.1",
                "title": "Fast crystallisation of sheared colloidal suspensions",
                "date": {"year": year},
                "authors": [{"family": family}]
            })
        };
        assert!(matches!(
            accept_title_match(&entry, &answer(2018, "Smith")),
            Found::FromTitle { .. }
        ));
        assert!(
            matches!(accept_title_match(&entry, &answer(2017, "Smith")), Found::Rejected(why) if why.contains("is from 2017"))
        );
        assert!(
            matches!(accept_title_match(&entry, &answer(2018, "Jones")), Found::Rejected(why) if why.contains("does not list smith"))
        );
        assert!(matches!(
            accept_title_match(&entry, &json!({"title": "x"})),
            Found::Missing(_)
        ));
    }

    #[test]
    fn title_match_and_duplicate_groups_fold_diacritics_and_latex_accents() {
        let entry = parse_bibtex(
            r"@article{j, title={Sollya: An Environment for the Development of Numerical Codes}, author={Jolde\c{s}, Mioara}, year={2010}}",
        )
        .unwrap()
        .remove(0);
        let answer = json!({
            "doi": "10.1007/978-3-642-15582-6_5",
            "title": "Sollya: An Environment for the Development of Numerical Codes",
            "date": {"year": 2010},
            "authors": [{"family": "Chevillard"}, {"family": "Joldeş"}, {"family": "Lauter"}]
        });
        assert!(matches!(
            accept_title_match(&entry, &answer),
            Found::FromTitle { .. }
        ));

        let corp = parse_bibtex(
            "@article{g, title={Gaia Data Release 3 summary of the content and survey properties}, author={Gaia Collaboration}, year={2023}}",
        )
        .unwrap()
        .remove(0);
        let corp_answer = json!({
            "doi": "10.1051/0004-6361/202243940",
            "title": "Gaia Data Release 3 summary of the content and survey properties",
            "date": {"year": 2023},
            "authors": [{"name": "Gaia Collaboration"}, {"family": "Vallenari"}]
        });
        assert!(matches!(
            accept_title_match(&corp, &corp_answer),
            Found::FromTitle { .. }
        ));

        let entries = parse_bibtex(
            r#"@article{a, title={Schr\"{o}dinger equation for Levy processes}, year={2020}, author={L\'{e}vy, Paul and S{\o}rensen, M. R. and Pober{\v{z}}nik, Matic}}
               @article{b, title={Schrödinger equation for Lévy processes}, year={2020}, author={Paul Levy and M. R. Sørensen and Matic Poberžnik}}"#,
        )
        .unwrap();
        assert_eq!(entries[0].authors[1], "Sorensen, M. R.");
        assert_eq!(entries[0].authors[2], "Poberznik, Matic");
        let none = vec![None; entries.len()];
        let groups = duplicate_groups(&entries, &none, &HashMap::new());
        assert_eq!(groups.len(), 1, "{groups:?}");
        assert_eq!(groups[0].0, vec![0, 1]);
    }

    #[test]
    fn the_input_schema_is_closed_bounded_and_names_every_format() {
        let tool = Server::new_with_base("http://127.0.0.1:9".into())
            .get_tool("check_bibliography")
            .expect("tool is registered");
        let schema = Value::Object((*tool.input_schema).clone());
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["required"], json!(["content"]));
        let content = &schema["properties"]["content"];
        assert_eq!(
            (content["minLength"].as_i64(), content["maxLength"].as_i64()),
            (Some(5), Some(1_048_576))
        );
        assert_eq!(
            schema["properties"]["resolve_missing_dois"]["default"],
            true
        );
        let text = schema.to_string();
        for format in ["auto", "bibtex", "ris"] {
            assert!(text.contains(&format!("\"{format}\"")), "{text}");
        }
        assert!(serde_json::from_value::<CheckBibliographyArgs>(
            json!({"content": "@a{b}", "style": "x"})
        )
        .is_err());
    }

    #[test]
    fn the_readme_transcript_is_the_tool_output() {
        let readme = include_str!("../../../README.md");
        let entries = parse_bibtex(BIB).unwrap();
        let founds: Vec<Found> = entries
            .iter()
            .map(|entry| match (&entry.doi, entry.key.as_str()) {
                (Some(doi), _) => Found::Given(doi.clone()),
                (None, "nodoi2018") => Found::FromTitle {
                    doi: "10.5555/found.2018".into(),
                    overlap: 1.0,
                    compared: "year and first author do not conflict",
                },
                _ => Found::Missing("no record matches the title"),
            })
            .collect();
        let read = |notices: Vec<PublisherNotice>, preprint: Option<PreprintFacts>| {
            DoiState::Read(DoiFacts {
                notices,
                about: Vec::new(),
                preprint,
                unread: None,
            })
        };
        let mut states = HashMap::new();
        for doi in [
            "10.5555/clean.2020",
            "10.5555/pub.2021",
            "10.5555/pub.2022",
            "10.5555/found.2018",
        ] {
            states.insert(doi.to_string(), read(vec![], None));
        }
        states.insert(
            "10.5555/retracted.2019".into(),
            read(
                vec![PublisherNotice {
                    kind: NoticeKind::Retraction,
                    doi: Some("10.5555/notice.2020".into()),
                    date: Some("2020-06".into()),
                    from_title: false,
                    source: "crossref".into(),
                }],
                None,
            ),
        );
        states.insert(
            "10.5555/preprint.2021".into(),
            read(
                vec![],
                Some(PreprintFacts {
                    published: vec!["10.5555/pub.2021".into()],
                    basis: "Crossref type posted-content",
                    publisher_checked: true,
                }),
            ),
        );
        states.insert(
            "10.48550/arxiv.2201.00001".into(),
            read(
                vec![],
                Some(PreprintFacts {
                    published: vec!["10.5555/pub.2022".into()],
                    basis: "DataCite resource type Preprint",
                    publisher_checked: true,
                }),
            ),
        );
        let output = render_check("BibTeX", &entries, &founds, &states);
        assert!(
            readme.contains(&output),
            "README transcript for check_bibliography is stale; it should contain:\n{output}"
        );
    }

    #[tokio::test]
    async fn check_bibliography_uses_local_notice_batch_first_without_calling_external_providers() {
        let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_check_local_first");
        let mock = MockServer::start().await;
        let clean = "10.5555/clean.local";
        let published = "10.5555/published.version";
        let retracted = "10.5555/retracted.local";
        let title_retracted = "10.5555/title.retracted.local";
        let title_withdrawn = "10.5555/title.withdrawn.local";
        let arxiv = "10.48550/arxiv.2401.00001";
        let upgraded = "10.48550/arxiv.2401.00002";
        let biorxiv = "10.1101/2024.01.01.123456";
        let csh_journal = "10.1101/gr.123456.111";
        let other_preprint = "10.5555/other.preprint";
        let unchecked = "10.9999/unchecked.local";

        Mock::given(method("GET"))
            .and(path("/api/v1/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "authenticated": true,
                "plan": "academic",
                "lookups_remaining": 500,
                "lookups_limit": 500
            })))
            .expect(1)
            .mount(&mock)
            .await;

        let local_records: [(&str, serde_json::Value); 10] = [
            (
                clean,
                json!({
                    "doi": clean,
                    "entry_type": "Article",
                    "title": "Record for 10.5555/clean.local"
                }),
            ),
            (
                published,
                json!({
                    "doi": published,
                    "entry_type": "Article",
                    "title": "Published journal version",
                    "alternative_ids": [
                        {"kind": "preprint", "value": format!("doi:{upgraded}")}
                    ]
                }),
            ),
            (
                retracted,
                json!({
                    "doi": retracted,
                    "entry_type": "Article",
                    "title": "Record for 10.5555/retracted.local"
                }),
            ),
            (
                title_retracted,
                json!({
                    "doi": title_retracted,
                    "entry_type": "Article",
                    "title": "RETRACTED: Title-marked local paper"
                }),
            ),
            (
                title_withdrawn,
                json!({
                    "doi": title_withdrawn,
                    "entry_type": "Article",
                    "title": "WITHDRAWN: Withdrawn local paper"
                }),
            ),
            (
                arxiv,
                json!({
                    "doi": arxiv,
                    "entry_type": "Article",
                    "title": "Record for 10.48550/arxiv.2401.00001"
                }),
            ),
            (
                upgraded,
                json!({
                    "doi": upgraded,
                    "entry_type": "preprint",
                    "title": "Submitted preprint"
                }),
            ),
            (
                biorxiv,
                json!({
                    "doi": biorxiv,
                    "entry_type": "Article",
                    "title": "BioRxiv posted-content serialized as Article"
                }),
            ),
            (
                csh_journal,
                json!({
                    "doi": csh_journal,
                    "entry_type": "Article",
                    "title": "Genome Research non-preprint under 10.1101"
                }),
            ),
            (
                other_preprint,
                json!({
                    "doi": other_preprint,
                    "entry_type": {"Other": "preprint"},
                    "title": "Externally tagged EntryType::Other preprint"
                }),
            ),
        ];

        let records:Vec<_>=local_records.iter().map(|(doi,record)|{
            let mut m=record.clone();
            m["id"]=format!("doi:{doi}").into();
            if *doi==retracted{
                m["notices"]=json!([{"kind":"retraction","doi":"10.5555/ret-notice","date":"2025-01-10"}]);
            }
            m
        }).collect();
        Mock::given(peer::is(Action::Batch))
            .and(peer::checks(|data| {
                data["inputs"].as_array().unwrap().len() == 11
            }))
            .respond_with(peer::reply(
                json!({"items":records,"unchecked":[format!("doi:{unchecked}")]}),
            ))
            .expect(1)
            .mount(&mock)
            .await;
        Mock::given(peer::is(Action::Doi))
            .respond_with(ResponseTemplate::new(500))
            .expect(0)
            .mount(&mock)
            .await;
        for (doi, _) in local_records {
            Mock::given(method("GET"))
                .and(path(format!("/handles/{}", enc(doi))))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&mock)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/works/{}", enc(doi))))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&mock)
                .await;
            Mock::given(method("GET"))
                .and(path(format!("/dois/{}", enc(doi))))
                .respond_with(ResponseTemplate::new(200))
                .expect(0)
                .mount(&mock)
                .await;
        }

        // Only the unchecked DOI falls back to doi.org handles check.
        Mock::given(method("GET"))
            .and(path(format!("/handles/{}", enc(unchecked))))
            .respond_with(ResponseTemplate::new(404).set_body_json(json!({"responseCode": 100})))
            .expect(1)
            .mount(&mock)
            .await;

        let bib = format!(
            "@article{{ok, title={{Clean}}, doi={{{clean}}}}}\n\
             @article{{pub, title={{Published Version}}, doi={{{published}}}}}\n\
             @article{{bad, title={{Pulled}}, doi={{{retracted}}}}}\n\
             @article{{tret, title={{Title Retracted}}, doi={{{title_retracted}}}}}\n\
             @article{{twith, title={{Title Withdrawn}}, doi={{{title_withdrawn}}}}}\n\
             @misc{{pre, title={{Preprint}}, doi={{{arxiv}}}}}\n\
             @misc{{upg, title={{Upgraded Preprint}}, doi={{{upgraded}}}}}\n\
             @misc{{bio, title={{BioRxiv Preprint}}, doi={{{biorxiv}}}}}\n\
             @article{{csh, title={{Genome Research}}, doi={{{csh_journal}}}}}\n\
             @misc{{oth, title={{Tagged Preprint}}, doi={{{other_preprint}}}}}\n\
             @article{{ghost, title={{Missing}}, doi={{{unchecked}}}}}"
        );
        let text = server(&mock)
            .check_bibliography(Parameters(args(&bib)))
            .await;

        assert!(text.contains("[ok] OK doi:10.5555/clean.local"), "{text}");
        assert!(
            text.contains("[pub] OK doi:10.5555/published.version"),
            "published article carrying preprint alt-id must stay OK:\n{text}"
        );
        assert!(
            text.contains("[bad] RETRACTED doi:10.5555/retracted.local"),
            "{text}"
        );
        assert!(
            text.contains("retracted by doi:10.5555/ret-notice on 2025-01-10"),
            "{text}"
        );
        assert!(
            text.contains("[tret] RETRACTED doi:10.5555/title.retracted.local"),
            "{text}"
        );
        assert!(
            text.contains("[twith] WITHDRAWN doi:10.5555/title.withdrawn.local"),
            "{text}"
        );
        assert!(
            text.contains("[pre] PREPRINT doi:10.48550/arxiv.2401.00001"),
            "{text}"
        );
        assert!(
            text.contains("publisher record was not read for a published version"),
            "{text}"
        );
        assert!(
            !text.contains("the publisher records no published version"),
            "{text}"
        );
        assert!(
            text.contains("[upg] UPGRADE doi:10.48550/arxiv.2401.00002"),
            "{text}"
        );
        assert!(
            text.contains("published version doi:10.5555/published.version"),
            "{text}"
        );
        assert!(
            text.contains("preprint doi:10.48550/arxiv.2401.00002 and its published version doi:10.5555/published.version"),
            "preprint and published entries must be grouped as duplicates:\n{text}"
        );
        assert!(
            text.contains("[bio] PREPRINT doi:10.1101/2024.01.01.123456"),
            "{text}"
        );
        assert!(
            text.contains("[csh] OK doi:10.1101/gr.123456.111"),
            "{text}"
        );
        assert!(
            text.contains("[oth] PREPRINT doi:10.5555/other.preprint"),
            "{text}"
        );
        assert!(
            text.contains("[ghost] BROKEN doi:10.9999/unchecked.local"),
            "{text}"
        );
        assert!(!text.contains("UNCHECKED"), "{text}");
    }

    #[tokio::test]
    async fn check_bibliography_falls_back_externally_when_the_local_service_is_unavailable() {
        let _key = EnvGuard::set("OOKCITE_API_KEY", "ookc_check_flags_503");
        let mock = MockServer::start().await;
        let doi = "10.5555/fallback.paper";

        Mock::given(method("GET"))
            .and(path("/api/v1/me"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "authenticated": true,
                "plan": "academic",
                "lookups_remaining": 500,
                "lookups_limit": 500
            })))
            .expect(1)
            .mount(&mock)
            .await;

        Mock::given(peer::is(Action::Doi))
            .and(peer::has(doi))
            .respond_with(
                ResponseTemplate::new(503)
                    .insert_header("retry-after", "0")
                    .set_body_string("service unavailable"),
            )
            .expect(3)
            .mount(&mock)
            .await;

        Mock::given(method("GET"))
            .and(path(format!("/handles/{}", enc(doi))))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"responseCode": 1})))
            .expect(1)
            .mount(&mock)
            .await;

        Mock::given(method("GET"))
            .and(path(format!("/works/{}", enc(doi))))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "message": {
                    "DOI": doi,
                    "title": ["Fallback Paper"],
                    "type": "journal-article",
                    "updated-by": [{
                        "type": "retraction",
                        "DOI": "10.5555/fallback.ret",
                        "updated": {"date-parts": [[2025, 3, 15]]}
                    }]
                }
            })))
            .expect(1)
            .mount(&mock)
            .await;

        let bib = format!("@article{{fb, title={{Fallback Paper}}, doi={{{doi}}}}}");
        let text = server(&mock)
            .check_bibliography(Parameters(args(&bib)))
            .await;

        assert!(
            text.contains("[fb] RETRACTED doi:10.5555/fallback.paper"),
            "503 on the local record read must fall back to Crossref and catch retraction:\n{text}"
        );
        assert!(!text.contains("UNCHECKED"), "{text}");
    }

    #[test]
    fn unread_preprint_stays_unchecked_instead_of_masking_as_preprint_or_upgrade() {
        let entry = BibEntry {
            key: "pre".to_string(),
            entry_type: "article".to_string(),
            title: Some("Preprint Without Retraction Check".to_string()),
            authors: vec!["Doe, Jane".to_string()],
            year: Some(2025),
            journal: None,
            volume: None,
            issue: None,
            pages: None,
            doi: Some("10.1101/2025.01.02.123456".to_string()),
            alt_dois: Vec::new(),
            malformed_doi: None,
            isbn: None,
        };
        // Unread preprint with no published version: must stay UNCHECKED, not PREPRINT.
        let bare_state = state_from_outcome(
            "10.1101/2025.01.02.123456",
            &DoiOutcome::Resolved {
                metadata: json!({
                    "doi": "10.1101/2025.01.02.123456",
                    "title": "Preprint Without Retraction Check",
                    "entry_type": "preprint"
                }),
                provider: None,
                provider_error: Some("provider 403".to_string()),
                corpus_notices: None,
            },
        );
        let bare_states = HashMap::from([("10.1101/2025.01.02.123456".to_string(), bare_state)]);
        let bare_row = row_for(
            &entry,
            &Found::Given(entry.doi.clone().unwrap()),
            &bare_states,
        );
        assert_eq!(bare_row.status, Status::Unchecked);
        assert!(
            bare_row
                .notes
                .iter()
                .any(|note| note.contains("not checked: provider 403")),
            "{:?}",
            bare_row.notes
        );

        // Unread preprint carrying a published version: must stay UNCHECKED, not UPGRADE.
        let upgrade_state = state_from_outcome(
            "10.48550/arxiv.2501.00001",
            &DoiOutcome::Resolved {
                metadata: json!({
                    "doi": "10.5555/published.vor",
                    "title": "Preprint With Published Version",
                    "alternative_ids": [{"kind": "preprint", "value": "10.48550/arxiv.2501.00001"}]
                }),
                provider: None,
                provider_error: None,
                corpus_notices: None,
            },
        );
        let upgrade_states =
            HashMap::from([("10.48550/arxiv.2501.00001".to_string(), upgrade_state)]);
        let upgrade_row = row_for(
            &entry,
            &Found::Given("10.48550/arxiv.2501.00001".to_string()),
            &upgrade_states,
        );
        assert_eq!(upgrade_row.status, Status::Unchecked);
        assert!(
            upgrade_row
                .notes
                .iter()
                .any(|note| note.contains("not checked:")),
            "{:?}",
            upgrade_row.notes
        );
    }

    #[test]
    fn provider_present_without_preprint_type_does_not_claim_publisher_unread() {
        let doi = "10.1101/2025.02.03.654321";
        let state = state_from_outcome(
            doi,
            &DoiOutcome::Resolved {
                metadata: json!({
                    "doi": doi,
                    "title": "Journal Article Carrying Preprint-Shaped Prefix",
                    "entry_type": "preprint"
                }),
                provider: Some(json!({
                    "DOI": doi,
                    "type": "journal-article",
                    "title": ["Journal Article Carrying Preprint-Shaped Prefix"]
                })),
                provider_error: None,
                corpus_notices: None,
            },
        );
        let entry = BibEntry {
            key: "pub".to_string(),
            entry_type: "article".to_string(),
            title: Some("Journal Article Carrying Preprint-Shaped Prefix".to_string()),
            authors: vec!["Doe, Jane".to_string()],
            year: Some(2025),
            journal: None,
            volume: None,
            issue: None,
            pages: None,
            doi: Some(doi.to_string()),
            alt_dois: Vec::new(),
            malformed_doi: None,
            isbn: None,
        };
        let states = HashMap::from([(doi.to_string(), state)]);
        let row = row_for(&entry, &Found::Given(doi.to_string()), &states);
        assert_eq!(row.status, Status::Ok);
        assert!(
            !row.notes
                .iter()
                .any(|note| note.contains("publisher record was not read")),
            "provider was read; must not claim publisher record was unread: {:?}",
            row.notes
        );
    }
}
