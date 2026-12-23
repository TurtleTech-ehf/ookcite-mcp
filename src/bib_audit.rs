//! Parse a manuscript `.bib` and report broken or retracted entries.
//!
//! The HTTP calls stay on `Server`. This module owns the BibTeX parse, the
//! publisher-notice reading, and the text the tool returns. Counts in that
//! text are the number of parsed entries in each status, not an estimate.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::bibliographic::{claim_verdict, ClaimStatus};
use crate::collection_entries::{doi_segments_safe, looks_like_doi_token, normalize_doi_token};
use crate::http_error::one_line;
use crate::tool_args::BibliographicClaim;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BibEntry {
    pub key: String,
    pub entry_type: String,
    pub title: Option<String>,
    pub authors: Vec<String>,
    pub year: Option<i32>,
    pub journal: Option<String>,
    pub volume: Option<String>,
    pub issue: Option<String>,
    pub pages: Option<String>,
    /// First normalized DOI from a `doi` field or a doi.org `url`.
    pub doi: Option<String>,
    /// Further distinct DOIs from repeated `doi` fields or doi.org `url`s.
    pub alt_dois: Vec<String>,
    /// A `doi` or `url` field was present and was not a DOI, and no DOI was recovered.
    pub malformed_doi: Option<String>,
    /// Optional ISBN field checked against ISO 2108 check digits.
    pub isbn: Option<String>,
}

/// One bibliography entry with field values as written, outer delimiters removed.
/// Brace groups, `--`, and LaTeX commands inside a value are kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawBibEntry {
    pub key: String,
    pub entry_type: String,
    pub fields: Vec<(String, String)>,
    /// Characters between each field name and its value, including `=`.
    pub separators: Vec<String>,
}

/// One entry may carry this many fields. Past that the parse is rejected
/// so duplicate detection cannot scan an unbounded name list.
const MAX_BIB_FIELDS: usize = 256;

/// Brace groups deeper than this are rejected. Author unwrapping then
/// stays a single bounded pass.
const MAX_BRACE_DEPTH: usize = 32;

impl BibEntry {
    pub(crate) fn all_dois(&self) -> Vec<&str> {
        let mut out = Vec::new();
        if let Some(doi) = self.doi.as_deref() {
            out.push(doi);
        }
        for doi in &self.alt_dois {
            if !out.contains(&doi.as_str()) {
                out.push(doi.as_str());
            }
        }
        out
    }

    fn claim(&self) -> BibliographicClaim {
        BibliographicClaim {
            title: self.title.clone(),
            authors: if self.authors.is_empty() {
                None
            } else {
                Some(self.authors.clone())
            },
            year: self.year,
            journal: self.journal.clone(),
            volume: self.volume.clone(),
            issue: self.issue.clone(),
            pages: self.pages.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeKind {
    Correction,
    Concern,
    Withdrawal,
    Retraction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublisherNotice {
    pub kind: NoticeKind,
    pub doi: Option<String>,
    pub date: Option<String>,
    pub from_title: bool,
    /// Source authority tag (`crossref`, `datacite`, `retraction-watch`, `isbn-check-digit`, `ookcite-corpus`).
    pub source: String,
}

impl PublisherNotice {
    pub(crate) fn line(&self) -> String {
        let tag = if self.source.is_empty() {
            String::new()
        } else {
            format!(" [source: {}]", one_line(&self.source))
        };
        if self.from_title {
            let base = match self.kind {
                NoticeKind::Retraction => "title marked retracted",
                NoticeKind::Withdrawal => "title marked withdrawn",
                NoticeKind::Concern => "title marked as an expression of concern",
                NoticeKind::Correction => "title marked as a correction",
            };
            return format!("{base}{tag}");
        }
        // A notice in the place of the article has no DOI to name.
        let (verb, noun) = match self.kind {
            NoticeKind::Retraction => ("retracted by", "retraction"),
            NoticeKind::Withdrawal => ("withdrawn by", "withdrawal"),
            NoticeKind::Concern => ("expression of concern", "expression of concern"),
            NoticeKind::Correction => ("correction", "correction"),
        };
        match (self.doi.as_deref(), self.date.as_deref().map(one_line)) {
            (None, None) => format!("{noun} recorded{tag}"),
            (Some(doi), None) => format!("{verb} doi:{doi}{tag}"),
            (None, Some(date)) => format!("{noun} on {date}{tag}"),
            (Some(doi), Some(date)) => format!("{verb} doi:{doi} on {date}{tag}"),
        }
    }
}

/// A record that is itself a notice, and the works it is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoticeAbout {
    pub kind: NoticeKind,
    pub works: Vec<String>,
}

/// Works named on the line of a notice. One notice can retract a whole volume.
const NAMED_WORKS: usize = 3;

impl NoticeAbout {
    pub(crate) fn line(&self) -> String {
        format!("this record is {}", self.what())
    }

    pub(crate) fn what(&self) -> String {
        let what = match self.kind {
            NoticeKind::Retraction => "the retraction notice for",
            NoticeKind::Withdrawal => "the withdrawal notice for",
            NoticeKind::Concern => "an expression of concern about",
            NoticeKind::Correction => "a correction to",
        };
        let named = self
            .works
            .iter()
            .take(NAMED_WORKS)
            .map(|doi| format!("doi:{doi}"))
            .collect::<Vec<_>>()
            .join(", ");
        let more = match self.works.len().saturating_sub(NAMED_WORKS) {
            0 => String::new(),
            more => format!(" and {more} more"),
        };
        format!("{what} {named}{more}")
    }
}

/// Validate an ISBN-10 or ISBN-13 check digit per ISO 2108.
pub fn validate_isbn_check_digit(raw: &str) -> Result<String, &'static str> {
    let cleaned: String = raw
        .chars()
        .filter(|ch| !matches!(ch, '-' | ' ' | '\t'))
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    match cleaned.chars().count() {
        10 => {
            let mut sum: u32 = 0;
            for (idx, ch) in cleaned.chars().enumerate() {
                let digit = match ch {
                    '0'..='9' => ch as u32 - '0' as u32,
                    'X' if idx == 9 => 10,
                    _ => return Err("invalid character in ISBN-10"),
                };
                sum += digit * (10 - idx as u32);
            }
            if sum.is_multiple_of(11) {
                Ok(cleaned)
            } else {
                Err("ISBN-10 check digit mismatch")
            }
        }
        13 => {
            if !cleaned.starts_with("978") && !cleaned.starts_with("979") {
                return Err("ISBN-13 must start with 978 or 979");
            }
            let mut sum: u32 = 0;
            for (idx, ch) in cleaned.chars().enumerate() {
                let digit = match ch {
                    '0'..='9' => ch as u32 - '0' as u32,
                    _ => return Err("invalid character in ISBN-13"),
                };
                let weight = if idx.is_multiple_of(2) { 1 } else { 3 };
                sum += digit * weight;
            }
            if sum.is_multiple_of(10) {
                Ok(cleaned)
            } else {
                Err("ISBN-13 check digit mismatch")
            }
        }
        _ => Err("ISBN must have 10 or 13 characters"),
    }
}

/// Why an entry is BROKEN when doi.org answers `responseCode` 100.
pub const BROKEN_NOT_REGISTERED: &str = "not registered at doi.org";

/// Why an entry is BROKEN when the DOI is registered but the OokCite corpus,
/// Crossref and DataCite all lack a record of it.
pub const BROKEN_NO_RECORD: &str = "not in the OokCite corpus and no Crossref or DataCite record";

/// What one DOI lookup produced. The server fills this; the report does not
/// call the network.
#[derive(Debug, Clone)]
pub enum DoiOutcome {
    Broken(String),
    Upstream(String),
    Resolved {
        metadata: Value,
        provider: Option<Value>,
        provider_error: Option<String>,
        /// Notices (or an empty list for verified-clean) returned by
        /// OokCite's local canonical corpus via `GET /api/v1/library/flags`.
        /// `Some(_)` means retraction/withdrawal/concern status was checked
        /// locally without calling Crossref or DataCite.
        corpus_notices: Option<Vec<PublisherNotice>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AuditStatus {
    Ok,
    Retracted,
    Withdrawn,
    Concern,
    Broken,
    Mismatch,
    Incomplete,
    Unchecked,
    NoDoi,
    Upstream,
}

impl AuditStatus {
    fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Retracted => "RETRACTED",
            Self::Withdrawn => "WITHDRAWN",
            Self::Concern => "CONCERN",
            Self::Broken => "BROKEN",
            Self::Mismatch => "MISMATCH",
            Self::Incomplete => "INCOMPLETE",
            Self::Unchecked => "UNCHECKED",
            Self::NoDoi => "NO DOI",
            Self::Upstream => "UPSTREAM",
        }
    }
}

/// Stable order for the summary line. A zero is left out; the entry total
/// still counts it.
const SUMMARY_ORDER: [AuditStatus; 10] = [
    AuditStatus::Ok,
    AuditStatus::Retracted,
    AuditStatus::Withdrawn,
    AuditStatus::Concern,
    AuditStatus::Broken,
    AuditStatus::Mismatch,
    AuditStatus::Incomplete,
    AuditStatus::Unchecked,
    AuditStatus::Upstream,
    AuditStatus::NoDoi,
];

struct Row {
    status: AuditStatus,
    head: String,
    details: Vec<String>,
}

/// Numbers the refusal message is allowed to use. They come from the
/// catalogue constants the caller already measured.
pub struct AuditQuota {
    pub metered: u32,
    pub has_api_key: bool,
    pub remaining: Option<u32>,
    pub limit: Option<u32>,
    pub plan: String,
    pub anon_soft_cap: u32,
    pub anon_daily: u32,
    pub free_daily: u32,
}

pub fn audit_quota_refusal(quota: &AuditQuota) -> Option<String> {
    if quota.metered == 0 {
        return None;
    }
    if let (true, Some(remaining)) = (quota.has_api_key, quota.remaining) {
        if quota.metered > remaining {
            let plan = if quota.plan.is_empty() {
                "?"
            } else {
                quota.plan.as_str()
            };
            let limit_hint = quota.limit.map_or_else(
                || format!(" (plan {plan})"),
                |limit| format!(" (plan {plan} limit {limit}/day)"),
            );
            return Some(format!(
                "REFUSED: audit needs {} lookup(s) but only {remaining} remaining{limit_hint}. \
                 Shrink the bibliography, upgrade the plan, or wait for the daily reset. \
                 A collection membership does not skip this audit.",
                quota.metered
            ));
        }
        return None;
    }
    if quota.metered > quota.anon_soft_cap {
        if quota.has_api_key {
            return Some(format!(
                "REFUSED: lookup quota was not confirmed, refusing an audit of {} DOIs \
                 (soft cap {}). A collection membership does not skip this audit.",
                quota.metered, quota.anon_soft_cap
            ));
        }
        return Some(format!(
            "REFUSED: anonymous / no OOKCITE_API_KEY session, refusing an audit of {} DOIs \
             (soft cap {}). Free accounts raise the limit to {}/day: \
             sign up at https://my.turtletech.us/signup?service=ookcite&source=ookcite_mcp, then set \
             OOKCITE_API_KEY. Or shrink the bibliography. IP daily limits still apply \
             (~{}/day anonymous). A collection membership does not skip this audit.",
            quota.metered, quota.anon_soft_cap, quota.free_daily, quota.anon_daily
        ));
    }
    None
}

pub fn parse_bibtex(content: &str) -> Result<Vec<BibEntry>, String> {
    if content.len() > crate::constants::AUDIT_BIB_MAX_BYTES {
        return Err(format!(
            "bibliography is {} bytes; the limit is {}",
            content.len(),
            crate::constants::AUDIT_BIB_MAX_BYTES
        ));
    }
    let mut scan = Scan::new(content, true);
    let mut entries = Vec::new();
    while scan.i < scan.src.len() {
        scan.skip_trivia();
        if scan.i >= scan.src.len() {
            break;
        }
        if scan.peek() != Some('@') {
            scan.bump();
            continue;
        }
        let start = scan.i;
        scan.bump();
        let entry_type = scan.read_ident();
        if entry_type.is_empty() {
            continue;
        }
        if is_directive(&entry_type) {
            if entry_type.eq_ignore_ascii_case("string") {
                scan.read_string_defs()?;
            } else {
                scan.skip_directive()?;
            }
            continue;
        }
        scan.skip_trivia();
        let closer = match scan.bump() {
            Some('{') => '}',
            Some('(') => ')',
            _ => {
                return Err(format!(
                    "entry @{entry_type} at byte {start} is missing its opening brace"
                ));
            }
        };
        let key = scan.read_key(closer)?;
        let ordered = scan.read_fields_ordered(closer)?;
        entries.push(entry_from_ordered(entry_type, key, ordered));
        if entries.len() > crate::constants::AUDIT_BIB_MAX_ENTRIES {
            return Err(format!(
                "bibliography has more than {} entries",
                crate::constants::AUDIT_BIB_MAX_ENTRIES
            ));
        }
    }
    Ok(entries)
}

/// Entries in file order. Field order is the source order. Values keep braces.
pub fn parse_bibtex_raw(content: &str) -> Result<Vec<RawBibEntry>, String> {
    if content.len() > crate::constants::AUDIT_BIB_MAX_BYTES {
        return Err(format!(
            "bibliography is {} bytes; the limit is {}",
            content.len(),
            crate::constants::AUDIT_BIB_MAX_BYTES
        ));
    }
    let mut scan = Scan::new(content, false);
    let mut entries = Vec::new();
    while scan.i < scan.src.len() {
        scan.skip_trivia();
        if scan.i >= scan.src.len() {
            break;
        }
        if scan.peek() != Some('@') {
            scan.bump();
            continue;
        }
        let start = scan.i;
        scan.bump();
        let entry_type = scan.read_ident();
        if entry_type.is_empty() {
            continue;
        }
        if is_directive(&entry_type) {
            scan.skip_directive()?;
            continue;
        }
        scan.skip_trivia();
        let closer = match scan.bump() {
            Some('{') => '}',
            Some('(') => ')',
            _ => {
                return Err(format!(
                    "entry @{entry_type} at byte {start} is missing its opening brace"
                ));
            }
        };
        let key = scan.read_key(closer)?;
        let ordered = scan.read_fields_ordered(closer)?;
        let fields = ordered.fields;
        let separators = ordered.separators;
        entries.push(RawBibEntry {
            key,
            entry_type: entry_type.to_ascii_lowercase(),
            fields,
            separators,
        });
        if entries.len() > crate::constants::AUDIT_BIB_MAX_ENTRIES {
            return Err(format!(
                "bibliography has more than {} entries",
                crate::constants::AUDIT_BIB_MAX_ENTRIES
            ));
        }
    }
    Ok(entries)
}

fn is_directive(entry_type: &str) -> bool {
    matches!(
        entry_type.to_ascii_lowercase().as_str(),
        "comment" | "string" | "preamble"
    )
}

fn entry_from_ordered(entry_type: String, key: String, ordered: OrderedFields) -> BibEntry {
    let entry_type = entry_type.to_ascii_lowercase();
    let mut fields: HashMap<String, String> = HashMap::new();
    let mut doi_values = Vec::new();
    let mut url_values = Vec::new();
    for (name, value) in ordered.fields {
        let folded = name.to_ascii_lowercase();
        if folded == "doi" {
            doi_values.push(value.clone());
        } else if folded == "url" {
            url_values.push(value.clone());
        }
        fields.insert(folded, value);
    }
    let (dois, malformed_doi) = dois_from_values(&doi_values, &url_values);
    let mut dois = dois.into_iter();
    let doi = dois.next();
    let alt_dois = dois.collect();
    BibEntry {
        key,
        title: fields.get("title").map(|value| plain_bib_text(value)),
        authors: fields
            .get("author")
            .map(|value| split_authors(value))
            .unwrap_or_default(),
        year: fields
            .get("year")
            .and_then(|value| first_year(value))
            .or_else(|| fields.get("date").and_then(|value| first_year(value))),
        journal: fields.get("journal").map(|value| plain_bib_text(value)),
        volume: fields.get("volume").map(|value| plain_text(value)),
        issue: issue_field(&entry_type, &fields),
        pages: fields.get("pages").map(|value| plain_text(value)),
        doi,
        alt_dois,
        malformed_doi,
        isbn: fields.get("isbn").map(|value| plain_text(value)),
        entry_type,
    }
}

fn issue_field(entry_type: &str, fields: &HashMap<String, String>) -> Option<String> {
    if let Some(issue) = fields.get("issue").map(|value| plain_text(value)) {
        return Some(issue);
    }
    if matches!(
        entry_type,
        "article" | "inproceedings" | "incollection" | "inbook"
    ) {
        return fields.get("number").map(|value| plain_text(value));
    }
    None
}

fn dois_from_values(doi_values: &[String], url_values: &[String]) -> (Vec<String>, Option<String>) {
    let mut dois = Vec::new();
    let mut malformed = None;
    for raw in doi_values {
        consider_locator(raw, true, &mut dois, &mut malformed);
    }
    for raw in url_values {
        consider_locator(raw, false, &mut dois, &mut malformed);
    }
    if dois.is_empty() {
        (dois, malformed)
    } else {
        (dois, None)
    }
}

fn consider_locator(
    raw: &str,
    from_doi_field: bool,
    dois: &mut Vec<String>,
    malformed: &mut Option<String>,
) {
    if let Some(expr) = crate::bib_source::bare_expr(raw) {
        let expr = expr.trim();
        let ident = !expr.is_empty()
            && expr
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | ':'));
        if ident {
            if (from_doi_field || dois.is_empty()) && malformed.is_none() {
                *malformed = Some(expr.to_string());
            }
            return;
        }
    }
    let shown = plain_text(raw);
    // Keep brace groups so `\href{url}{label}` can drop the label. `plain_text`
    // deletes every brace first and would glue the label onto the DOI.
    let candidate = crate::bib_source::bare_expr(raw).unwrap_or(raw);
    match clean_doi(candidate) {
        Some(doi) => {
            if !dois.iter().any(|have| have == &doi) {
                dois.push(doi);
            }
        }
        None if from_doi_field && malformed.is_none() => *malformed = Some(shown),
        None => {}
    }
}

pub(crate) fn clean_doi(raw: &str) -> Option<String> {
    let glued: String = raw.split_whitespace().collect();
    let decoded = decode_doi_literal(&glued);
    let stripped = strip_latex_doi_commands(&decoded);
    let lower = stripped.trim().to_ascii_lowercase();
    let rest = strip_doi_prefixes(&lower);
    let rest = rest.trim().trim_end_matches([',', ';', ')']);
    let rest = rest.strip_suffix('/').unwrap_or(rest);
    if !doi_segments_safe(rest) {
        return None;
    }
    let rest = rest.trim_end_matches(['.', ',', ';', ')', '/']);
    if !looks_like_doi_token(rest) {
        return None;
    }
    let doi = normalize_doi_token(rest);
    if !doi_segments_safe(&doi) {
        return None;
    }
    Some(doi)
}

/// Unescape `\_`, `\%`, `\#`, and `\&`. An unescaped `?` or `#` ends a URL
/// query or fragment; an escaped `\#` stays in the candidate so segment checks
/// reject it instead of truncating.
fn decode_doi_literal(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(next) = chars.peek().copied() {
                if matches!(next, '&' | '%' | '#' | '_') {
                    chars.next();
                    out.push(next);
                    continue;
                }
            }
            out.push(ch);
            continue;
        }
        if ch == '?' || ch == '#' {
            break;
        }
        out.push(ch);
    }
    out
}

fn strip_latex_doi_commands(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '\\' {
            let rest = chars[index + 1..]
                .iter()
                .collect::<String>()
                .to_ascii_lowercase();
            if let Some(command) = ["url", "href", "doi"]
                .into_iter()
                .find(|command| rest.starts_with(*command))
            {
                index += 1 + command.len();
                // `\href{url}{label}` has two arguments. The DOI lives in the
                // URL. Copying both groups glues the label onto the DOI.
                if command == "href" {
                    skip_ascii_space(&chars, &mut index);
                    if index < chars.len() && chars[index] == '{' {
                        push_balanced_group(&chars, &mut index, &mut out);
                    }
                    skip_ascii_space(&chars, &mut index);
                    if index < chars.len() && chars[index] == '{' {
                        skip_balanced_group(&chars, &mut index);
                    }
                }
                continue;
            }
        }
        if matches!(chars[index], '<' | '>' | '{' | '}') {
            index += 1;
            continue;
        }
        out.push(chars[index]);
        index += 1;
    }
    out
}

fn skip_ascii_space(chars: &[char], index: &mut usize) {
    while *index < chars.len() && chars[*index].is_ascii_whitespace() {
        *index += 1;
    }
}

/// Copy the interior of a `{...}` group at `index`, dropping the braces.
fn push_balanced_group(chars: &[char], index: &mut usize, out: &mut String) {
    *index += 1;
    let mut depth = 1usize;
    while *index < chars.len() && depth > 0 {
        let ch = chars[*index];
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            depth -= 1;
            if depth == 0 {
                *index += 1;
                return;
            }
        } else if !matches!(ch, '<' | '>') {
            out.push(ch);
        }
        *index += 1;
    }
}

/// Drop a `{...}` group at `index`, including nested groups.
fn skip_balanced_group(chars: &[char], index: &mut usize) {
    *index += 1;
    let mut depth = 1usize;
    while *index < chars.len() && depth > 0 {
        if chars[*index] == '{' {
            depth += 1;
        } else if chars[*index] == '}' {
            depth -= 1;
        }
        *index += 1;
    }
}

/// `lower` without the `doi:` and resolver addresses it starts with.
pub(crate) fn strip_doi_prefixes(lower: &str) -> String {
    const PREFIXES: [&str; 22] = [
        "https://www.doi.org/doi/",
        "http://www.doi.org/doi/",
        "https://www.dx.doi.org/doi/",
        "http://www.dx.doi.org/doi/",
        "https://doi.org/doi/",
        "http://doi.org/doi/",
        "https://dx.doi.org/doi/",
        "http://dx.doi.org/doi/",
        "https://www.dx.doi.org/",
        "http://www.dx.doi.org/",
        "https://www.doi.org/",
        "http://www.doi.org/",
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "https://doi.org/",
        "http://doi.org/",
        "www.dx.doi.org/",
        "www.doi.org/",
        "dx.doi.org/",
        "doi.org/",
        "doi:",
        "doi/",
    ];
    let mut rest = lower;
    loop {
        let mut stripped = false;
        for prefix in PREFIXES {
            if let Some(next) = rest.strip_prefix(prefix) {
                rest = next;
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    rest.to_string()
}

fn plain_text(value: &str) -> String {
    let value = value.strip_prefix('\u{1}').unwrap_or(value);
    let stripped: String = value
        .chars()
        .filter(|ch| *ch != '{' && *ch != '}')
        .collect();
    stripped.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Like [`plain_text`], but decodes BibTeX/LaTeX accent escapes (`\c{s}`,
/// `{\o}`, `\v{z}`, `\"{o}`) before dropping protective braces so alphabetic
/// accent macros do not collapse into mangled control sequences (`\cs`).
fn plain_bib_text(value: &str) -> String {
    let value = value.strip_prefix('\u{1}').unwrap_or(value);
    let decoded = crate::bibliographic::decode_latex_accents(value);
    plain_text(&decoded)
}

fn first_year(value: &str) -> Option<i32> {
    let digits: String = value
        .chars()
        .skip_while(|ch| !ch.is_ascii_digit())
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    if digits.len() != 4 {
        return None;
    }
    let year = digits.parse::<i32>().ok()?;
    if (1000..3000).contains(&year) {
        Some(year)
    } else {
        None
    }
}

fn split_authors(value: &str) -> Vec<String> {
    let flat = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    let mut authors = Vec::new();
    let mut current = String::new();
    let mut depth: usize = 0;
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '{' {
            depth += 1;
            current.push(ch);
            index += 1;
            continue;
        }
        if ch == '}' {
            depth = depth.saturating_sub(1);
            current.push(ch);
            index += 1;
            continue;
        }
        if depth == 0 && chars[index..].starts_with(&[' ', 'a', 'n', 'd', ' ']) {
            push_author(&mut authors, &current);
            current.clear();
            index += 5;
            continue;
        }
        current.push(ch);
        index += 1;
    }
    push_author(&mut authors, &current);
    authors
}

fn push_author(authors: &mut Vec<String>, raw: &str) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let unwrapped = unwrap_outer_braces(trimmed);
    let plain = plain_bib_text(unwrapped);
    if !plain.is_empty() {
        authors.push(plain);
    }
}

fn unwrap_outer_braces(value: &str) -> &str {
    let bytes = value.as_bytes();
    let mut start = 0usize;
    let mut end = bytes.len();
    for _ in 0..MAX_BRACE_DEPTH {
        while start < end && bytes[start].is_ascii_whitespace() {
            start += 1;
        }
        while end > start && bytes[end - 1].is_ascii_whitespace() {
            end -= 1;
        }
        if end.saturating_sub(start) < 2 || bytes[start] != b'{' || bytes[end - 1] != b'}' {
            break;
        }
        if brace_depth_returns_to_zero(&value[start + 1..end - 1]) {
            break;
        }
        start += 1;
        end -= 1;
    }
    value[start..end].trim()
}

fn brace_depth_returns_to_zero(value: &str) -> bool {
    let mut depth: usize = 0;
    for ch in value.chars() {
        if ch == '{' {
            depth += 1;
        } else if ch == '}' {
            if depth == 0 {
                return true;
            }
            depth -= 1;
        }
    }
    false
}

/// Parse a `GET /api/v1/library/flags` JSON payload into normalized DOI keys
/// checked by OokCite's local canonical corpus.
///
/// Entries in `items` map to their parsed publisher notices when at least one
/// notice kind (or title retraction/withdrawal mark) is recognized; an item
/// whose notice kinds are all unrecognized is omitted (and excluded from
/// `clean`) so the caller falls back externally instead of marking it clean.
/// Entries in `clean` map to an empty notice list (unless already flagged in
/// `items`). Anything in `unchecked` or unrecognized is omitted so the caller
/// falls back to external registration and publisher checks.
///
/// A top-level error document (non-`ok`/`200` status, an `error`/`errors`
/// field, or a rate-limit, quota, or unavailable message) yields an empty map.
/// `clean` on that document is not a corpus check.
pub fn parse_library_flags(body: &Value) -> HashMap<String, Vec<PublisherNotice>> {
    if error_payload(body) {
        return HashMap::new();
    }
    let mut out: HashMap<String, Vec<PublisherNotice>> = HashMap::new();
    let mut seen_flagged: HashSet<String> = HashSet::new();
    let unchecked: HashSet<String> = body
        .get("unchecked")
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| entry.as_str().and_then(clean_doi))
                .collect()
        })
        .unwrap_or_default();
    if let Some(items) = body.get("items").and_then(Value::as_array) {
        for item in items {
            let Some(doi) = item.get("id").and_then(Value::as_str).and_then(clean_doi) else {
                continue;
            };
            seen_flagged.insert(doi.clone());
            let mut notices = Vec::new();
            if let Some(raw_notices) = item.get("notices").and_then(Value::as_array) {
                for notice in raw_notices {
                    let Some(kind) = notice
                        .get("kind")
                        .and_then(Value::as_str)
                        .and_then(notice_kind)
                    else {
                        continue;
                    };
                    let source = notice
                        .get("source")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("ookcite-corpus")
                        .to_string();
                    notices.push(PublisherNotice {
                        kind,
                        doi: notice
                            .get("doi")
                            .and_then(Value::as_str)
                            .and_then(clean_doi),
                        date: notice
                            .get("date")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned),
                        from_title: false,
                        source,
                    });
                }
            }
            if let Some(title_kind) = item
                .get("title")
                .and_then(Value::as_str)
                .and_then(title_mark)
            {
                notices.push(title_notice(title_kind, "ookcite-corpus"));
            }
            let notices = dedup_notices(notices);
            if !notices.is_empty() {
                out.insert(doi, notices);
            }
        }
    }
    if let Some(clean) = body.get("clean").and_then(Value::as_array) {
        for entry in clean {
            let Some(doi) = entry.as_str().and_then(clean_doi) else {
                continue;
            };
            if !seen_flagged.contains(&doi) && !unchecked.contains(&doi) {
                out.entry(doi).or_default();
            }
        }
    }
    out
}

/// Assemble and deduplicate publisher and local-corpus notices for a resolved
/// DOI, including title-prefix retraction/withdrawal marks when no external
/// provider record was fetched.
pub(crate) fn resolved_notices(
    metadata: &Value,
    provider: Option<&Value>,
    corpus_notices: Option<&[PublisherNotice]>,
) -> Vec<PublisherNotice> {
    let mut notices = notices_from_provider(provider);
    if let Some(local) = corpus_notices {
        notices.extend(local.iter().cloned());
        if provider.is_none() {
            if let Some(kind) = metadata
                .get("title")
                .and_then(Value::as_str)
                .and_then(title_mark)
            {
                notices.push(title_notice(kind, "ookcite-corpus"));
            }
        }
    }
    dedup_notices(notices)
}

pub fn notices_from_provider(provider: Option<&Value>) -> Vec<PublisherNotice> {
    let Some(provider) = provider else {
        return Vec::new();
    };
    let mut notices = Vec::new();
    if let Some(message) = crossref_message(provider) {
        collect_crossref(message, &mut notices);
    }
    if let Some(attrs) = provider.get("datacite").filter(|value| value.is_object()) {
        collect_datacite(attrs, &mut notices);
    } else if provider.get("relatedIdentifiers").is_some() {
        collect_datacite(provider, &mut notices);
    }
    dedup_notices(notices)
}

/// The Crossref record of a provider answer, inside `crossref` or bare.
fn crossref_message(provider: &Value) -> Option<&Value> {
    if let Some(message) = provider.get("crossref").filter(|value| value.is_object()) {
        return Some(message);
    }
    has_crossref_notices(provider).then_some(provider)
}

fn has_crossref_notices(record: &Value) -> bool {
    ["updated-by", "update-to", "relation"]
        .iter()
        .any(|key| record.get(key).is_some())
}

/// Kind and DOI of one entry of `updated-by` or `update-to`.
fn crossref_update(update: &Value) -> Option<(NoticeKind, Option<String>)> {
    let kind = update
        .get("type")
        .and_then(Value::as_str)
        .and_then(notice_kind)?;
    let doi = update
        .get("DOI")
        .or_else(|| update.get("doi"))
        .and_then(Value::as_str)
        .and_then(clean_doi);
    Some((kind, doi))
}

fn crossref_updates<'a>(message: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    message
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn from_retraction_watch(update: &Value) -> bool {
    update["source"] == "retraction-watch"
}

fn own_doi(message: &Value) -> Option<String> {
    message
        .get("DOI")
        .and_then(Value::as_str)
        .and_then(clean_doi)
}

/// What a Crossref record that is itself a notice is about, the gravest kind
/// first. A retraction notice has a DOI and a record of its own, and names the
/// retracted works under `update-to`. A notice in the place of the article
/// names only itself there, which makes the record no notice about others.
pub(crate) fn notice_about(provider: Option<&Value>) -> Vec<NoticeAbout> {
    let Some(message) = provider.and_then(crossref_message) else {
        return Vec::new();
    };
    let own = own_doi(message);
    let mut found: Vec<NoticeAbout> = Vec::new();
    for update in crossref_updates(message, "update-to") {
        let Some((kind, Some(doi))) = crossref_update(update) else {
            continue;
        };
        if own.as_ref() == Some(&doi) {
            continue;
        }
        match found.iter_mut().find(|about| about.kind == kind) {
            Some(about) if about.works.contains(&doi) => {}
            Some(about) => about.works.push(doi),
            None => found.push(NoticeAbout {
                kind,
                works: vec![doi],
            }),
        }
    }
    found.sort_by_key(|about| std::cmp::Reverse(kind_rank(about.kind)));
    found
}

/// Every notice of a provider record as printed: those about the work, and
/// what the record is about when it is a notice itself.
pub(crate) fn notice_lines(provider: Option<&Value>) -> Vec<String> {
    let mut lines: Vec<String> = notices_from_provider(provider)
        .iter()
        .map(PublisherNotice::line)
        .collect();
    lines.extend(notice_about(provider).iter().map(NoticeAbout::line));
    lines
}

/// Notices about the work of this Crossref record. They are listed under
/// `updated-by`: those of the publisher and those Retraction Watch found.
/// `update-to` points the other way and is read by [`notice_about`].
fn collect_crossref(message: &Value, notices: &mut Vec<PublisherNotice>) {
    let own = own_doi(message);
    let mut updates: Vec<&Value> = crossref_updates(message, "updated-by").collect();
    // Both can list the same notice. The entry that comes first names its
    // source, and that is the publisher.
    updates.sort_by_key(|update| from_retraction_watch(update));
    for update in updates {
        let Some((kind, doi)) = crossref_update(update) else {
            continue;
        };
        notices.push(PublisherNotice {
            kind,
            doi: doi.filter(|doi| own.as_ref() != Some(doi)),
            date: update.get("updated").and_then(date_from),
            from_title: false,
            source: if from_retraction_watch(update) {
                "retraction-watch".to_string()
            } else {
                "crossref".to_string()
            },
        });
    }
    if let Some(relation) = message.get("relation").and_then(Value::as_object) {
        for (key, value) in relation {
            let Some(kind) = relation_kind(key) else {
                continue;
            };
            let Some(items) = value.as_array() else {
                continue;
            };
            for item in items {
                notices.push(PublisherNotice {
                    kind,
                    doi: item
                        .get("id")
                        .or_else(|| item.get("DOI"))
                        .or_else(|| item.get("doi"))
                        .and_then(Value::as_str)
                        .and_then(clean_doi),
                    date: None,
                    from_title: false,
                    source: "crossref".to_string(),
                });
            }
        }
    }
    // The title of a notice can repeat the title of the article, mark included.
    if !notice_about(Some(message)).is_empty() {
        return;
    }
    if let Some(title) = message
        .get("title")
        .and_then(Value::as_array)
        .and_then(|titles| titles.first())
        .and_then(Value::as_str)
        .and_then(title_mark)
    {
        notices.push(title_notice(title, "crossref"));
    }
}

fn collect_datacite(attrs: &Value, notices: &mut Vec<PublisherNotice>) {
    if let Some(relations) = attrs.get("relatedIdentifiers").and_then(Value::as_array) {
        for relation in relations {
            let Some(kind) = relation
                .get("relationType")
                .and_then(Value::as_str)
                .and_then(datacite_kind)
            else {
                continue;
            };
            notices.push(PublisherNotice {
                kind,
                doi: relation
                    .get("relatedIdentifier")
                    .and_then(Value::as_str)
                    .and_then(clean_doi),
                date: None,
                from_title: false,
                source: "datacite".to_string(),
            });
        }
    }
    if let Some(title) = attrs
        .get("titles")
        .and_then(Value::as_array)
        .and_then(|titles| titles.first())
        .and_then(|title| title.get("title"))
        .and_then(Value::as_str)
        .and_then(title_mark)
    {
        notices.push(title_notice(title, "datacite"));
    }
}

fn title_notice(kind: NoticeKind, source: &str) -> PublisherNotice {
    PublisherNotice {
        kind,
        doi: None,
        date: None,
        from_title: true,
        source: source.to_string(),
    }
}

fn dedup_notices(notices: Vec<PublisherNotice>) -> Vec<PublisherNotice> {
    let mut out = Vec::new();
    for notice in notices {
        if let Some(existing) = out
            .iter_mut()
            .find(|existing| same_notice(existing, &notice))
        {
            if existing.date.is_none() {
                existing.date = notice.date;
            }
            if existing.source.is_empty() && !notice.source.is_empty() {
                existing.source = notice.source;
            }
            continue;
        }
        out.push(notice);
    }
    out
}

fn same_notice(left: &PublisherNotice, right: &PublisherNotice) -> bool {
    if left.kind != right.kind || left.from_title != right.from_title {
        return false;
    }
    match (&left.doi, &right.doi) {
        (Some(left_doi), Some(right_doi)) => left_doi == right_doi,
        (None, None) => left.date == right.date,
        _ => false,
    }
}

fn notice_kind(raw: &str) -> Option<NoticeKind> {
    match alnum_key(raw).as_str() {
        "retraction" => Some(NoticeKind::Retraction),
        "withdrawal" | "removal" => Some(NoticeKind::Withdrawal),
        "expressionofconcern" => Some(NoticeKind::Concern),
        "correction" | "corrigendum" | "erratum" => Some(NoticeKind::Correction),
        _ => None,
    }
}

fn relation_kind(raw: &str) -> Option<NoticeKind> {
    match alnum_key(raw).as_str() {
        "isretractedby" => Some(NoticeKind::Retraction),
        "iswithdrawnby" => Some(NoticeKind::Withdrawal),
        "hasexpressionofconcern" => Some(NoticeKind::Concern),
        "iscorrectedby" => Some(NoticeKind::Correction),
        _ => None,
    }
}

fn datacite_kind(raw: &str) -> Option<NoticeKind> {
    match alnum_key(raw).as_str() {
        "isretractedby" => Some(NoticeKind::Retraction),
        "iswithdrawnby" => Some(NoticeKind::Withdrawal),
        _ => None,
    }
}

fn alnum_key(raw: &str) -> String {
    raw.chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

/// The mark a publisher puts before the title of a retracted or withdrawn
/// article, as in `RETRACTED ARTICLE: Title`.
fn title_mark(title: &str) -> Option<NoticeKind> {
    split_title_mark(title).0
}

/// The title without that mark.
pub(crate) fn unmarked_title(title: &str) -> &str {
    split_title_mark(title).1
}

fn split_title_mark(title: &str) -> (Option<NoticeKind>, &str) {
    let Some((mark, rest)) = title.split_once(':') else {
        return (None, title);
    };
    // The mark can be set in small capitals: `<scp>RETRACTED</scp>: Title`.
    let kind = match alnum_key(&crate::bib_export::clean_text(mark)).as_str() {
        "retracted" | "retractedarticle" | "retractedchapter" | "retractedpaper" => {
            NoticeKind::Retraction
        }
        "withdrawn" | "withdrawnarticle" | "withdrawnpaper" => NoticeKind::Withdrawal,
        _ => return (None, title),
    };
    (Some(kind), rest.trim_start())
}

pub(crate) fn date_from(value: &Value) -> Option<String> {
    if let Some(text) = value.as_str() {
        let text = text.trim();
        if !text.is_empty() {
            return Some(text.to_string());
        }
    }
    let parts = value.get("date-parts")?.as_array()?.first()?.as_array()?;
    let year = parts.first()?.as_i64()?;
    if !(1000..3000).contains(&year) {
        return None;
    }
    let mut out = format!("{year:04}");
    if let Some(month) = parts.get(1).and_then(Value::as_i64) {
        if (1..=12).contains(&month) {
            out.push_str(&format!("-{month:02}"));
            if let Some(day) = parts.get(2).and_then(Value::as_i64) {
                if (1..=31).contains(&day) {
                    out.push_str(&format!("-{day:02}"));
                }
            }
        }
    }
    Some(out)
}

pub fn render_audit(entries: &[BibEntry], outcomes: &HashMap<String, DoiOutcome>) -> String {
    let rows: Vec<Row> = entries
        .iter()
        .map(|entry| row_for(entry, outcomes))
        .collect();
    let with_doi = entries.iter().filter(|entry| entry.doi.is_some()).count();
    let mut out = Vec::with_capacity(rows.len() + 2);
    out.push(summary(&rows, with_doi));
    out.push(String::new());
    for (index, row) in rows.iter().enumerate() {
        out.push(report_text(&format!("{}. {}", index + 1, row.head)));
        out.extend(row.details.iter().map(|line| report_text(line)));
    }
    out.join("\n")
}

fn summary(rows: &[Row], with_doi: usize) -> String {
    let entries = rows.len();
    let mut parts = Vec::new();
    for status in SUMMARY_ORDER {
        let count = rows.iter().filter(|row| row.status == status).count();
        if count > 0 {
            parts.push(format!("{count} {}", status.label()));
        }
    }
    let breakdown = if parts.is_empty() {
        "0 entries".to_string()
    } else {
        format!("{}.", parts.join(", "))
    };
    format!("Audited {entries} entries, {with_doi} with a DOI.\n{breakdown}")
}

fn report_text(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch == '\n' || ch == '\r' {
            if !out.ends_with(' ') {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn status_severity(status: AuditStatus) -> u8 {
    match status {
        AuditStatus::Retracted => 0,
        AuditStatus::Withdrawn => 1,
        AuditStatus::Concern => 2,
        AuditStatus::Broken => 3,
        AuditStatus::Mismatch => 4,
        AuditStatus::Upstream => 5,
        AuditStatus::Incomplete => 6,
        AuditStatus::Unchecked => 7,
        AuditStatus::NoDoi => 8,
        AuditStatus::Ok => 9,
    }
}

fn error_payload(value: &Value) -> bool {
    let Some(obj) = value.as_object() else {
        return true;
    };
    if obj.get("status").is_some_and(status_is_failure) {
        return true;
    }
    if obj.get("error").is_some_and(error_field_set)
        || obj.get("errors").is_some_and(error_field_set)
    {
        return true;
    }
    field_reports_failure(obj, "message")
        || field_reports_failure(obj, "error")
        || field_reports_failure(obj, "errors")
}

/// `ok` and HTTP 200 are the only success statuses. A missing status is not
/// an error, so `{"crossref": {}}` stays a real empty publisher record.
/// Any other status fails closed, even when `title`, `doi`, or `updated-by`
/// sit on the same object.
fn status_is_failure(status: &Value) -> bool {
    match status {
        Value::Null => false,
        Value::String(text) => {
            let token = text.trim();
            if token.is_empty() {
                return false;
            }
            let lower = token.to_ascii_lowercase();
            !(lower == "ok" || lower == "200")
        }
        Value::Number(number) => !number_is_http_ok(number),
        _ => true,
    }
}

fn number_is_http_ok(number: &serde_json::Number) -> bool {
    number.as_u64() == Some(200) || number.as_i64() == Some(200)
}

fn error_field_set(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
        Value::Number(_) | Value::Bool(true) => true,
    }
}

fn field_reports_failure(obj: &serde_json::Map<String, Value>, key: &str) -> bool {
    obj.get(key).is_some_and(value_reports_failure)
}

fn value_reports_failure(value: &Value) -> bool {
    match value {
        Value::String(text) => text_reports_failure(text),
        Value::Array(items) => items.iter().any(value_reports_failure),
        Value::Object(map) => map.values().any(value_reports_failure),
        _ => false,
    }
}

fn text_reports_failure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("too many requests")
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("quota")
        || lower.contains("unavailable")
}

fn provider_was_checked(provider: Option<&Value>) -> bool {
    let Some(provider) = provider else {
        return false;
    };
    if error_payload(provider) {
        return false;
    }
    if let Some(value) = provider.get("crossref") {
        return value.is_object() && !error_payload(value);
    }
    if has_crossref_notices(provider) {
        return !error_payload(provider);
    }
    if let Some(value) = provider.get("datacite") {
        return value.is_object() && !error_payload(value);
    }
    provider.get("relatedIdentifiers").is_some() && !error_payload(provider)
}

fn row_for(entry: &BibEntry, outcomes: &HashMap<String, DoiOutcome>) -> Row {
    let key_text = report_text(if entry.key.is_empty() {
        "(unnamed)"
    } else {
        entry.key.as_str()
    });
    let key = key_text.as_str();
    let dois = entry.all_dois();
    let mut row = if !dois.is_empty() {
        merge_doi_rows(entry, key, &dois, outcomes)
    } else if let Some(raw) = &entry.malformed_doi {
        Row {
            status: AuditStatus::Broken,
            head: format!("{key} | BROKEN | doi field is not a DOI: {raw}"),
            details: Vec::new(),
        }
    } else {
        let title = entry
            .title
            .as_deref()
            .filter(|title| !title.is_empty())
            .unwrap_or("(no title)");
        Row {
            status: AuditStatus::NoDoi,
            head: format!("{key} | NO DOI | {title}"),
            details: vec!["no DOI in the entry; this audit does not guess one".to_string()],
        }
    };
    if let Some(isbn) = entry
        .isbn
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        if let Err(reason) = validate_isbn_check_digit(isbn) {
            row.details.push(format!(
                "invalid ISBN `{isbn}`: {reason} [source: isbn-check-digit]"
            ));
            if matches!(row.status, AuditStatus::Ok | AuditStatus::NoDoi) {
                let prev_label = row.status.label();
                row.status = AuditStatus::Mismatch;
                row.head = row
                    .head
                    .replacen(&format!(" | {prev_label} | "), " | MISMATCH | ", 1);
            }
        }
    }
    row
}

fn merge_doi_rows(
    entry: &BibEntry,
    key: &str,
    dois: &[&str],
    outcomes: &HashMap<String, DoiOutcome>,
) -> Row {
    let mut rows = Vec::with_capacity(dois.len());
    let mut fingerprints = Vec::new();
    for doi in dois {
        if let Some(DoiOutcome::Resolved { metadata, .. }) = outcomes.get(*doi) {
            if let Some(print) = record_fingerprint(metadata) {
                fingerprints.push(print);
            }
        }
        rows.push(one_doi_row(entry, key, doi, outcomes));
    }
    let mut best = 0usize;
    for index in 1..rows.len() {
        if status_severity(rows[index].status) < status_severity(rows[best].status) {
            best = index;
        }
    }
    let mut chosen = rows.swap_remove(best);
    if chosen.status == AuditStatus::Ok && records_disagree(&fingerprints) {
        let previous = chosen.status.label();
        chosen.status = AuditStatus::Mismatch;
        chosen.head = chosen.head.replacen(
            &format!(" | {previous} | "),
            &format!(" | {} | ", AuditStatus::Mismatch.label()),
            1,
        );
        chosen
            .details
            .push("distinct DOIs resolved to different records".to_string());
    }
    chosen
}

fn one_doi_row(
    entry: &BibEntry,
    key: &str,
    doi: &str,
    outcomes: &HashMap<String, DoiOutcome>,
) -> Row {
    let Some(outcome) = outcomes.get(doi) else {
        return Row {
            status: AuditStatus::Upstream,
            head: format!("{key} | UPSTREAM | doi:{doi}"),
            details: vec!["lookup did not return a result for this DOI".into()],
        };
    };
    match outcome {
        DoiOutcome::Broken(reason) => Row {
            status: AuditStatus::Broken,
            head: format!("{key} | BROKEN | doi:{doi} | {reason}"),
            details: Vec::new(),
        },
        DoiOutcome::Upstream(detail) => {
            let title = entry.title.as_deref().unwrap_or("(no title)");
            Row {
                status: AuditStatus::Upstream,
                head: format!("{key} | UPSTREAM | doi:{doi} | {title}"),
                details: vec![report_text(detail)],
            }
        }
        DoiOutcome::Resolved {
            metadata,
            provider,
            provider_error,
            corpus_notices,
        } => resolved_row(
            entry,
            key,
            doi,
            metadata,
            provider.as_ref(),
            provider_error.as_deref(),
            corpus_notices.as_deref(),
        ),
    }
}

fn record_fingerprint(metadata: &Value) -> Option<(String, Option<i32>)> {
    let title = metadata.get("title").and_then(Value::as_str)?;
    let title = title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    if title.is_empty() {
        return None;
    }
    let year = metadata
        .get("year")
        .and_then(Value::as_i64)
        .or_else(|| {
            metadata
                .get("date")
                .and_then(|date| date.get("year"))
                .and_then(Value::as_i64)
        })
        .and_then(|year| i32::try_from(year).ok());
    Some((title, year))
}

fn records_disagree(prints: &[(String, Option<i32>)]) -> bool {
    let Some((first_title, first_year)) = prints.first() else {
        return false;
    };
    prints.iter().skip(1).any(|(title, year)| {
        title != first_title
            || match (first_year.as_ref(), year.as_ref()) {
                (Some(left), Some(right)) => left != right,
                _ => false,
            }
    })
}

/// Check every parsed entry for local syntax/check-digit issues (malformed DOI
/// or invalid ISO 2108 ISBN-10/ISBN-13 check digit) without network calls.
pub fn local_syntax_issues(entries: &[BibEntry]) -> Vec<String> {
    let mut issues = Vec::new();
    for entry in entries {
        let key = if entry.key.is_empty() {
            "(unnamed)"
        } else {
            entry.key.as_str()
        };
        if let Some(raw) = &entry.malformed_doi {
            issues.push(format!(
                "{key} | BROKEN | malformed DOI `{raw}` [source: local-syntax]"
            ));
        }
        if let Some(isbn) = entry
            .isbn
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
        {
            if let Err(reason) = validate_isbn_check_digit(isbn) {
                issues.push(format!(
                    "{key} | INVALID ISBN | `{isbn}`: {reason} [source: isbn-check-digit]"
                ));
            }
        }
    }
    issues
}

fn resolved_row(
    entry: &BibEntry,
    key: &str,
    doi: &str,
    metadata: &Value,
    provider: Option<&Value>,
    provider_error: Option<&str>,
    corpus_notices: Option<&[PublisherNotice]>,
) -> Row {
    let title = metadata
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .or(entry.title.as_deref().filter(|title| !title.is_empty()))
        .unwrap_or("(no title)");
    let has_corpus_notice = corpus_notices.is_some_and(|local| !local.is_empty());
    if let Some(error) = provider_error
        .filter(|error| !has_corpus_notice && crate::http_error::is_stopping_failure(error))
    {
        return Row {
            status: AuditStatus::Upstream,
            head: format!("{key} | UPSTREAM | doi:{doi} | {title}"),
            details: vec![report_text(error)],
        };
    }
    let notices = resolved_notices(metadata, provider, corpus_notices);
    let verdict = claim_verdict(metadata, &entry.claim());
    // Non-empty corpus notices are a completed local check. An empty `clean`
    // list is authoritative only when the publisher read did not fail: a
    // provider error still renders `retraction unchecked`, and the flag must
    // agree with that line.
    let corpus_authoritative = match corpus_notices {
        Some(local) if !local.is_empty() => true,
        Some(_) => provider_error.is_none() && provider.is_none_or(|p| !error_payload(p)),
        None => false,
    };
    let retraction_checked =
        (provider_was_checked(provider) && provider_error.is_none()) || corpus_authoritative;
    let (status, mut details) = classify(&notices, &verdict, retraction_checked);
    let about = notice_about(provider);
    details.extend(about.iter().map(NoticeAbout::line));
    if about.is_empty() {
        if let Some(note) = manuscript_title_note(entry.title.as_deref(), &notices) {
            details.push(note);
        }
    }
    if !retraction_checked {
        if let Some(error) = provider_error {
            details.push(format!("retraction unchecked: {error}"));
        } else {
            details
                .push("retraction unchecked: no Crossref or DataCite record was read".to_string());
        }
    }
    Row {
        status,
        head: format!("{key} | {} | doi:{doi} | {title}", status.label()),
        details,
    }
}

fn manuscript_title_note(title: Option<&str>, notices: &[PublisherNotice]) -> Option<String> {
    let kind = title.and_then(title_mark)?;
    if notices.iter().any(|notice| notice.kind == kind) {
        return None;
    }
    Some(match kind {
        NoticeKind::Retraction => {
            "manuscript title is marked retracted; the publisher record does not say so".into()
        }
        NoticeKind::Withdrawal => {
            "manuscript title is marked withdrawn; the publisher record does not say so".into()
        }
        NoticeKind::Concern | NoticeKind::Correction => return None,
    })
}

fn classify(
    notices: &[PublisherNotice],
    verdict: &crate::bibliographic::ClaimVerdict,
    retraction_checked: bool,
) -> (AuditStatus, Vec<String>) {
    let mut details: Vec<String> = notices.iter().map(PublisherNotice::line).collect();
    details.extend(verdict.lines.iter().cloned());
    let severe = notices
        .iter()
        .filter(|notice| notice.kind != NoticeKind::Correction)
        .map(|notice| notice.kind)
        .max_by_key(|kind| kind_rank(*kind));
    if let Some(kind) = severe {
        let status = match kind {
            NoticeKind::Retraction => AuditStatus::Retracted,
            NoticeKind::Withdrawal => AuditStatus::Withdrawn,
            NoticeKind::Concern => AuditStatus::Concern,
            NoticeKind::Correction => AuditStatus::Ok,
        };
        return (status, details);
    }
    if !retraction_checked {
        let status = match verdict.status {
            ClaimStatus::Mismatch => AuditStatus::Mismatch,
            ClaimStatus::Incomplete => AuditStatus::Incomplete,
            ClaimStatus::Match => AuditStatus::Unchecked,
        };
        return (status, details);
    }
    let status = match verdict.status {
        ClaimStatus::Match => AuditStatus::Ok,
        ClaimStatus::Mismatch => AuditStatus::Mismatch,
        ClaimStatus::Incomplete => AuditStatus::Incomplete,
    };
    (status, details)
}

fn kind_rank(kind: NoticeKind) -> u8 {
    match kind {
        NoticeKind::Correction => 0,
        NoticeKind::Concern => 1,
        NoticeKind::Withdrawal => 2,
        NoticeKind::Retraction => 3,
    }
}

enum ValuePart {
    Text(String),
    Number(String),
    Macro(String),
}

struct OrderedFields {
    fields: Vec<(String, String)>,
    separators: Vec<String>,
}

struct Scan<'a> {
    src: &'a str,
    i: usize,
    strings: HashMap<String, String>,
    expand_strings: bool,
}

impl<'a> Scan<'a> {
    fn new(src: &'a str, expand_strings: bool) -> Self {
        Self {
            src,
            i: 0,
            strings: HashMap::new(),
            expand_strings,
        }
    }

    fn peek(&self) -> Option<char> {
        self.src[self.i..].chars().next()
    }

    fn bump(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.i += ch.len_utf8();
        Some(ch)
    }

    fn skip_trivia(&mut self) {
        loop {
            while self.peek().is_some_and(char::is_whitespace) {
                self.bump();
            }
            if self.peek() == Some('%') {
                while let Some(ch) = self.bump() {
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
            break;
        }
    }

    fn read_ident(&mut self) -> String {
        let mut out = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' || ch == ':' {
                out.push(ch);
                self.bump();
            } else {
                break;
            }
        }
        out
    }

    fn skip_directive(&mut self) -> Result<(), String> {
        self.skip_trivia();
        match self.peek() {
            Some('{') => {
                self.bump();
                self.skip_group('}')
            }
            Some('(') => {
                self.bump();
                self.skip_group(')')
            }
            _ => {
                while let Some(ch) = self.bump() {
                    if ch == '\n' {
                        break;
                    }
                }
                Ok(())
            }
        }
    }

    fn skip_group(&mut self, closer: char) -> Result<(), String> {
        let opener = if closer == '}' { '{' } else { '(' };
        let mut depth: usize = 1;
        while let Some(ch) = self.bump() {
            if ch == opener {
                depth += 1;
            } else if ch == closer {
                depth -= 1;
                if depth == 0 {
                    return Ok(());
                }
            }
        }
        Err("unclosed BibTeX directive".into())
    }

    fn read_string_defs(&mut self) -> Result<(), String> {
        self.skip_trivia();
        let closer = match self.bump() {
            Some('{') => '}',
            Some('(') => ')',
            _ => return Ok(()),
        };
        self.skip_trivia();
        if self.peek() == Some(',') {
            self.bump();
        }
        loop {
            self.skip_trivia();
            let Some(ch) = self.peek() else {
                return Err("BibTeX @string ended before it closed".into());
            };
            if ch == closer {
                self.bump();
                break;
            }
            if ch == ',' {
                self.bump();
                continue;
            }
            let name_at = self.i;
            let name = self.read_ident();
            if name.is_empty() {
                return Err(format!("BibTeX string name missing at byte {name_at}"));
            }
            self.skip_trivia();
            if self.bump() != Some('=') {
                return Err(format!("BibTeX string {name} is missing '='"));
            }
            self.skip_trivia();
            let value = self.read_value()?;
            if value.len() > crate::constants::AUDIT_BIB_MAX_FIELD_BYTES {
                return Err(format!(
                    "BibTeX string {name} is {} bytes; the limit is {}",
                    value.len(),
                    crate::constants::AUDIT_BIB_MAX_FIELD_BYTES
                ));
            }
            self.strings.insert(name.to_ascii_lowercase(), value);
            self.skip_trivia();
            if self.peek() == Some(',') {
                self.bump();
            }
        }
        Ok(())
    }

    fn read_key(&mut self, closer: char) -> Result<String, String> {
        let mut key = String::new();
        loop {
            let Some(ch) = self.peek() else {
                return Err("BibTeX entry ended before its citation key".into());
            };
            if ch == ',' || ch == closer {
                break;
            }
            if ch == '{' || ch == '=' {
                return Err(format!("citation key contains '{ch}'"));
            }
            self.bump();
            if ch == '\n' || ch == '\r' {
                if !key.ends_with(' ') {
                    key.push(' ');
                }
                continue;
            }
            key.push(ch);
        }
        Ok(key.trim().to_string())
    }

    fn read_fields_ordered(&mut self, closer: char) -> Result<OrderedFields, String> {
        self.skip_trivia();
        if self.peek() == Some(',') {
            self.bump();
        }
        let mut fields: Vec<(String, String)> = Vec::new();
        let mut separators: Vec<String> = Vec::new();
        let mut field_at: HashMap<String, usize> = HashMap::new();
        loop {
            self.skip_trivia();
            let Some(ch) = self.peek() else {
                return Err("BibTeX entry ended before it closed".into());
            };
            if ch == closer {
                self.bump();
                break;
            }
            if ch == ',' {
                self.bump();
                continue;
            }
            let name_at = self.i;
            let name = self.read_ident();
            if name.is_empty() {
                return Err(format!("BibTeX field name missing at byte {name_at}"));
            }
            let before = self.take_trivia();
            if self.bump() != Some('=') {
                return Err(format!("BibTeX field {name} is missing '='"));
            }
            let after = self.take_trivia();
            let value = self.read_value()?;
            if value.len() > crate::constants::AUDIT_BIB_MAX_FIELD_BYTES {
                return Err(format!(
                    "BibTeX field {name} is {} bytes; the limit is {}",
                    value.len(),
                    crate::constants::AUDIT_BIB_MAX_FIELD_BYTES
                ));
            }
            let folded = name.to_ascii_lowercase();
            let repeatable = folded == "doi" || folded == "url";
            if !repeatable {
                if let Some(&index) = field_at.get(&folded) {
                    fields[index].1 = value;
                } else {
                    if fields.len() >= MAX_BIB_FIELDS {
                        return Err(format!(
                            "BibTeX entry has more than {MAX_BIB_FIELDS} fields"
                        ));
                    }
                    field_at.insert(folded, fields.len());
                    fields.push((name, value));
                    separators.push(format!("{before}={after}"));
                }
            } else if fields.len() >= MAX_BIB_FIELDS {
                return Err(format!(
                    "BibTeX entry has more than {MAX_BIB_FIELDS} fields"
                ));
            } else {
                fields.push((name, value));
                separators.push(format!("{before}={after}"));
            }
            self.skip_trivia();
            if self.peek() == Some(',') {
                self.bump();
            }
        }
        Ok(OrderedFields { fields, separators })
    }

    fn take_trivia(&mut self) -> String {
        let start = self.i;
        self.skip_trivia();
        self.src[start..self.i].to_string()
    }

    fn read_value(&mut self) -> Result<String, String> {
        let mut parts = Vec::new();
        let mut bare = false;
        loop {
            self.skip_trivia();
            let part = match self.peek() {
                Some('{') => ValuePart::Text(self.read_braced()?),
                Some('"') => ValuePart::Text(self.read_quoted()?),
                Some(ch) if ch.is_ascii_digit() => ValuePart::Number(self.read_number()),
                Some(_) => {
                    let name = self.read_macro()?;
                    if self.expand_strings {
                        if let Some(value) = self.strings.get(&name.to_ascii_lowercase()).cloned() {
                            ValuePart::Text(value)
                        } else {
                            bare = true;
                            ValuePart::Macro(name)
                        }
                    } else {
                        bare = true;
                        ValuePart::Macro(name)
                    }
                }
                None => return Err("BibTeX value ended early".into()),
            };
            parts.push(part);
            self.skip_trivia();
            if self.peek() == Some('#') {
                self.bump();
                continue;
            }
            break;
        }
        if bare {
            let expr = parts
                .iter()
                .map(|part| match part {
                    ValuePart::Text(text) => format!("{{{text}}}"),
                    ValuePart::Number(text) | ValuePart::Macro(text) => text.clone(),
                })
                .collect::<Vec<_>>()
                .join(" # ");
            Ok(crate::bib_source::bare_value(&expr))
        } else {
            Ok(parts
                .into_iter()
                .map(|part| match part {
                    ValuePart::Text(text) | ValuePart::Number(text) | ValuePart::Macro(text) => {
                        text
                    }
                })
                .collect())
        }
    }

    fn read_braced(&mut self) -> Result<String, String> {
        self.bump();
        let mut out = String::new();
        let mut depth: usize = 1;
        while let Some(ch) = self.bump() {
            if ch == '{' {
                depth += 1;
                if depth > MAX_BRACE_DEPTH {
                    return Err(format!(
                        "BibTeX value is nested more than {MAX_BRACE_DEPTH} braces deep"
                    ));
                }
                out.push(ch);
            } else if ch == '}' {
                depth -= 1;
                if depth == 0 {
                    return Ok(out);
                }
                out.push(ch);
            } else if ch == '%' {
                self.take_percent(&mut out);
            } else {
                out.push(ch);
            }
        }
        Err("unclosed brace in a BibTeX value".into())
    }

    fn read_quoted(&mut self) -> Result<String, String> {
        self.bump();
        let mut out = String::new();
        let mut depth: usize = 0;
        while let Some(ch) = self.bump() {
            if ch == '{' {
                depth += 1;
                if depth > MAX_BRACE_DEPTH {
                    return Err(format!(
                        "BibTeX value is nested more than {MAX_BRACE_DEPTH} braces deep"
                    ));
                }
                out.push(ch);
            } else if ch == '}' {
                depth = depth.saturating_sub(1);
                out.push(ch);
            } else if ch == '"' && depth == 0 {
                return Ok(out);
            } else if ch == '%' {
                self.take_percent(&mut out);
            } else {
                out.push(ch);
            }
        }
        Err("unclosed quote in a BibTeX value".into())
    }

    fn take_percent(&mut self, out: &mut String) {
        let escaped = out.chars().rev().take_while(|ch| *ch == '\\').count() % 2 == 1;
        if escaped || self.percent_encoding_follows() {
            out.push('%');
            return;
        }
        while let Some(ch) = self.peek() {
            if ch == '\n' {
                break;
            }
            self.bump();
        }
    }

    fn percent_encoding_follows(&self) -> bool {
        let bytes = self.src.as_bytes();
        let index = self.i;
        index + 1 < bytes.len()
            && bytes[index].is_ascii_hexdigit()
            && bytes[index + 1].is_ascii_hexdigit()
    }

    fn read_number(&mut self) -> String {
        let mut out = String::new();
        while self.peek().is_some_and(|ch| ch.is_ascii_digit()) {
            out.push(self.bump().unwrap_or_default());
        }
        out
    }

    fn read_macro(&mut self) -> Result<String, String> {
        let mut out = String::new();
        while let Some(ch) = self.peek() {
            if ch.is_whitespace() || matches!(ch, '#' | ',' | '}' | ')' | '=') {
                break;
            }
            out.push(ch);
            self.bump();
        }
        if out.is_empty() {
            Err("empty BibTeX value".into())
        } else {
            Ok(out)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn quota(metered: u32, has_api_key: bool, remaining: Option<u32>) -> AuditQuota {
        AuditQuota {
            metered,
            has_api_key,
            remaining,
            limit: Some(60),
            plan: "free".into(),
            anon_soft_cap: crate::constants::ANON_BATCH_SOFT_CAP,
            anon_daily: crate::constants::ANON_DAILY_LOOKUPS,
            free_daily: crate::constants::FREE_DAILY_LOOKUPS,
        }
    }

    #[test]
    fn a_capitalized_title_field_is_still_the_title() {
        let entries = parse_bibtex("@article{k,\n  Title = {Hello there}\n}\n").unwrap();
        assert_eq!(entries[0].title.as_deref(), Some("Hello there"));
    }

    #[test]
    fn anonymous_audit_refuses_above_the_measured_soft_cap() {
        let cap = crate::constants::ANON_BATCH_SOFT_CAP;
        assert!(audit_quota_refusal(&quota(cap, false, None)).is_none());
        let refused = audit_quota_refusal(&quota(cap + 1, false, None)).unwrap();
        assert!(
            refused.contains(&format!("audit of {} DOIs", cap + 1)),
            "{refused}"
        );
        assert!(refused.contains(&format!("soft cap {cap}")), "{refused}");
        assert!(refused.contains("does not skip this audit"), "{refused}");
    }

    #[test]
    fn signed_in_audit_refuses_only_past_remaining_lookups() {
        assert!(audit_quota_refusal(&quota(2, true, Some(2))).is_none());
        let refused = audit_quota_refusal(&quota(1, true, Some(0))).unwrap();
        assert!(refused.contains("only 0 remaining"), "{refused}");
        assert!(refused.contains("plan free limit 60/day"), "{refused}");
        let cap = crate::constants::ANON_BATCH_SOFT_CAP;
        assert!(audit_quota_refusal(&quota(cap, true, None)).is_none());
        let unconfirmed = audit_quota_refusal(&quota(cap + 1, true, None)).unwrap();
        assert!(
            unconfirmed.contains("quota was not confirmed"),
            "{unconfirmed}"
        );
        assert!(
            unconfirmed.contains(&format!("soft cap {cap}")),
            "{unconfirmed}"
        );
        assert!(
            unconfirmed.contains("does not skip this audit"),
            "{unconfirmed}"
        );
    }

    #[test]
    fn parser_reads_braces_quotes_urls_and_skips_directives() {
        let bib = r#"
            @string{jan = {January}}
            @comment{not an entry}
            @comment this line is also not an entry
            % a comment between entries
            @article{clean,
              title = {{RMSD} projections},
              author = {Goswami, Rohit and {National Institute of Standards and Technology}},
              year = 2024,
              journal = "MethodsX",
              number = {16},
              pages = {1--10},
              doi = {https://doi.org/10.1016/j.mex.2024.1}
            }
            @inproceedings(quoted,
              title = {Hello} # { World},
              url = {https://dx.doi.org/10.1109/example.1}
            )
        "#;
        let entries = parse_bibtex(bib).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].title.as_deref(), Some("RMSD projections"));
        assert_eq!(
            entries[0].authors,
            vec![
                "Goswami, Rohit".to_string(),
                "National Institute of Standards and Technology".to_string()
            ]
        );
        assert_eq!(entries[0].year, Some(2024));
        assert_eq!(entries[0].journal.as_deref(), Some("MethodsX"));
        assert_eq!(entries[0].issue.as_deref(), Some("16"));
        assert_eq!(entries[0].pages.as_deref(), Some("1--10"));
        assert_eq!(entries[0].doi.as_deref(), Some("10.1016/j.mex.2024.1"));
        assert_eq!(entries[1].title.as_deref(), Some("Hello World"));
        assert_eq!(entries[1].doi.as_deref(), Some("10.1109/example.1"));
    }

    #[test]
    fn a_doi_field_that_is_not_a_doi_is_kept_for_the_report() {
        let entries = parse_bibtex("@article{bad, doi = {not-a-doi}}").unwrap();
        assert!(entries[0].doi.is_none());
        assert_eq!(entries[0].malformed_doi.as_deref(), Some("not-a-doi"));
    }

    #[test]
    fn measured_fixture_catalogue_parses_entry_for_entry() {
        let bib = include_str!("../tests/fixtures/sample-bibliography.bib");
        let declared = bib.lines().filter(|line| line.starts_with('@')).count();
        let entries = parse_bibtex(bib).unwrap();
        assert_eq!(
            entries.len(),
            declared,
            "parser dropped or invented entries"
        );
        assert!(declared > 0);
        let sample = entries
            .iter()
            .find(|entry| entry.key == "goswamiReadconcoreConConvel2026")
            .unwrap();
        assert_eq!(sample.doi.as_deref(), Some("10.5281/zenodo.18753567"));
        assert_eq!(sample.year, Some(2026));
        assert!(entries
            .iter()
            .filter_map(|entry| entry.doi.as_deref())
            .all(looks_like_doi_token));
    }

    #[test]
    fn crossref_updated_by_and_relation_and_title_are_notices() {
        let provider = json!({
            "crossref": {
                "title": ["RETRACTED: A result"],
                "updated-by": [{
                    "DOI": "10.5555/notice",
                    "type": "retraction",
                    "updated": {"date-parts": [[2021, 6, 2]]}
                }, {
                    "DOI": "10.5555/fix",
                    "type": "erratum",
                    "updated": {"date-parts": [[2020]]}
                }],
                "relation": {
                    "is-retracted-by": [{"id-type": "doi", "id": "10.5555/notice"}]
                }
            }
        });
        let notices = notices_from_provider(Some(&provider));
        assert!(notices.iter().any(|notice| {
            notice.kind == NoticeKind::Retraction
                && notice.doi.as_deref() == Some("10.5555/notice")
                && notice.date.as_deref() == Some("2021-06-02")
        }));
        assert!(notices
            .iter()
            .any(|notice| notice.kind == NoticeKind::Correction
                && notice.date.as_deref() == Some("2020")));
        assert!(notices
            .iter()
            .any(|notice| notice.kind == NoticeKind::Retraction && notice.from_title));
        assert_eq!(
            notices
                .iter()
                .filter(
                    |notice| notice.doi.as_deref() == Some("10.5555/notice") && !notice.from_title
                )
                .count(),
            1,
            "the same retraction DOI from updated-by and relation is one notice"
        );
    }

    #[test]
    fn an_article_is_retracted_by_the_notices_crossref_lists_for_it() {
        // Retraction Watch and the publisher list the same notice.
        let article = json!({
            "crossref": {
                "DOI": "10.5555/article",
                "title": ["A result"],
                "updated-by": [{
                    "DOI": "10.5555/notice",
                    "type": "retraction",
                    "source": "retraction-watch",
                    "updated": {"date-parts": [[2014, 7, 2]]}
                }, {
                    "DOI": "10.5555/notice",
                    "type": "retraction",
                    "source": "publisher",
                    "updated": {"date-parts": [[2014, 7, 2]]}
                }, {
                    "DOI": "10.5555/concern",
                    "type": "expression_of_concern",
                    "source": "retraction-watch",
                    "updated": {"date-parts": [[2014, 3]]}
                }]
            }
        });
        assert_eq!(
            notice_lines(Some(&article)),
            [
                "retracted by doi:10.5555/notice on 2014-07-02 [source: crossref]",
                "expression of concern doi:10.5555/concern on 2014-03 [source: retraction-watch]"
            ]
        );
    }

    #[test]
    fn a_retraction_notice_is_not_retracted_itself() {
        // Many notices repeat the title of the article with its mark.
        let notice = json!({
            "crossref": {
                "DOI": "10.5555/notice",
                "title": ["Retracted: A result"],
                "update-to": [{
                    "DOI": "10.5555/article",
                    "type": "retraction",
                    "updated": {"date-parts": [[2021, 6, 2]]}
                }]
            }
        });
        assert!(notices_from_provider(Some(&notice)).is_empty());

        let bib = parse_bibtex(
            "@article{n, title={Retracted: A result}, year={2021}, doi={10.5555/notice}}",
        )
        .unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.5555/notice".into(),
            resolved(
                json!({"title": "Retracted: A result", "date": {"year": 2021}}),
                notice,
            ),
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("n | OK | doi:10.5555/notice"), "{report}");
        assert!(
            report.contains("this record is the retraction notice for doi:10.5555/article"),
            "{report}"
        );
        assert!(!report.contains("does not say so"), "{report}");
    }

    #[test]
    fn a_notice_in_the_place_of_the_article_counts_against_it() {
        let article = json!({
            "crossref": {
                "DOI": "10.5555/Article",
                "title": ["WITHDRAWN: A result"],
                "update-to": [{"DOI": "10.5555/article", "type": "removal"}],
                "updated-by": [{
                    "DOI": "10.5555/article",
                    "type": "removal",
                    "source": "publisher",
                    "updated": {"date-parts": [[2019, 3]]}
                }]
            }
        });
        assert!(notice_about(Some(&article)).is_empty());
        assert_eq!(
            notice_lines(Some(&article)),
            [
                "withdrawal on 2019-03 [source: crossref]",
                "title marked withdrawn [source: crossref]"
            ]
        );
    }

    #[test]
    fn a_notice_about_many_works_names_the_first_ones() {
        let works: Vec<Value> = (1..=5)
            .map(|n| json!({"DOI": format!("10.5555/work.{n}"), "type": "retraction"}))
            .collect();
        let notice = json!({"crossref": {"DOI": "10.5555/notice", "update-to": works}});
        assert_eq!(
            notice_lines(Some(&notice)),
            [
                "this record is the retraction notice for doi:10.5555/work.1, \
              doi:10.5555/work.2, doi:10.5555/work.3 and 2 more"
            ]
        );
    }

    #[test]
    fn a_new_version_is_no_notice() {
        let record = json!({
            "crossref": {
                "DOI": "10.5555/second",
                "title": ["RETRACTED: A result"],
                "update-to": [{"DOI": "10.5555/first", "type": "new_version"}],
                "updated-by": [{"DOI": "10.5555/third", "type": "new_version"}]
            }
        });
        assert_eq!(
            notice_lines(Some(&record)),
            ["title marked retracted [source: crossref]"]
        );
    }

    #[test]
    fn the_mark_before_a_title_has_several_forms() {
        for title in [
            "RETRACTED: A result",
            "Retracted : A result",
            "Retracted Article: A result",
            "RETRACTED CHAPTER: A result",
            "<scp>RETRACTED</scp>: A result",
        ] {
            assert_eq!(title_mark(title), Some(NoticeKind::Retraction), "{title}");
            assert_eq!(unmarked_title(title), "A result", "{title}");
        }
        assert_eq!(
            title_mark("WITHDRAWN: A result"),
            Some(NoticeKind::Withdrawal)
        );
        for title in [
            "A result",
            "Retraction: A result",
            "[Retracted] A result",
            "Retracted papers: a survey",
        ] {
            assert_eq!(title_mark(title), None, "{title}");
            assert_eq!(unmarked_title(title), title);
        }
    }

    #[test]
    fn datacite_is_retracted_by_is_a_retraction_and_retracts_is_not() {
        let provider = json!({
            "datacite": {
                "titles": [{"title": "A deposited record"}],
                "relatedIdentifiers": [
                    {"relationType": "IsRetractedBy", "relatedIdentifier": "https://doi.org/10.1234/notice"},
                    {"relationType": "Retracts", "relatedIdentifier": "10.1234/original"}
                ]
            }
        });
        let notices = notices_from_provider(Some(&provider));
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, NoticeKind::Retraction);
        assert_eq!(notices[0].doi.as_deref(), Some("10.1234/notice"));
    }

    #[test]
    fn withdrawal_and_concern_keep_their_own_status() {
        let bib = parse_bibtex(
            "@article{w, title={Left}, year={2019}, doi={10.1/w}}
             @article{c, title={Left}, year={2019}, doi={10.1/c}}",
        )
        .unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/w".into(),
            resolved(json!({"title": "Left", "date": {"year": 2019}}), json!({
                "crossref": {"updated-by": [{"type": "withdrawal", "DOI": "10.1/wd", "updated": {"date-parts": [[2019, 3]]}}]}
            })),
        );
        outcomes.insert(
            "10.1/c".into(),
            resolved(
                json!({"title": "Left", "date": {"year": 2019}}),
                json!({
                    "crossref": {"updated-by": [{"type": "expression_of_concern", "DOI": "10.1/cn"}]}
                }),
            ),
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("1 WITHDRAWN, 1 CONCERN."), "{report}");
        assert!(
            report.contains("withdrawn by doi:10.1/wd on 2019-03"),
            "{report}"
        );
        assert!(
            report.contains("expression of concern doi:10.1/cn"),
            "{report}"
        );
        assert!(!report.contains("RETRACTED"), "{report}");
    }

    #[test]
    fn a_correction_stays_ok_and_a_mismatch_is_not_called_retracted() {
        let bib = parse_bibtex(
            "@article{fixed, title={Left}, year={2020}, doi={10.1/fixed}}
             @article{wrong, title={Left}, year={1989}, doi={10.1/wrong}}
             @article{bare, title={Local note}}
             @article{bad, doi={soon}}",
        )
        .unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/fixed".into(),
            resolved(
                json!({"title": "Left", "date": {"year": 2020}}),
                json!({
                    "crossref": {"updated-by": [{"type": "correction", "DOI": "10.1/erratum"}]}
                }),
            ),
        );
        outcomes.insert(
            "10.1/wrong".into(),
            resolved(
                json!({"title": "Left", "date": {"year": 1993}}),
                json!({"crossref": {}}),
            ),
        );
        let report = render_audit(&bib, &outcomes);
        assert!(
            report.starts_with(
                "Audited 4 entries, 2 with a DOI.\n1 OK, 1 BROKEN, 1 MISMATCH, 1 NO DOI."
            ),
            "{report}"
        );
        assert!(report.contains("correction doi:10.1/erratum"), "{report}");
        assert!(
            report.contains("year: claimed 1989, record 1993"),
            "{report}"
        );
        assert!(report.contains("doi field is not a DOI: soon"), "{report}");
        assert!(report.contains("no DOI in the entry"), "{report}");
        let named: usize = report
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse::<usize>()
            .unwrap_or(0);
        assert_eq!(named, 0, "the total line is 'Audited N', not a bare count");
        let counts = status_counts(&report);
        assert_eq!(counts.iter().sum::<usize>(), 4);
    }

    #[test]
    fn a_manuscript_title_prefix_does_not_retract_the_entry() {
        let bib = parse_bibtex(
            "@article{marked, title={RETRACTED: Left}, year={2020}, doi={10.1/marked}}",
        )
        .unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/marked".into(),
            resolved(
                json!({"title": "RETRACTED: Left", "date": {"year": 2020}}),
                json!({"crossref": {"title": ["Left"]}}),
            ),
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("| OK |"), "{report}");
        assert!(!report.contains("| RETRACTED |"), "{report}");
        assert!(
            report.contains(
                "manuscript title is marked retracted; the publisher record does not say so"
            ),
            "{report}"
        );
    }

    #[test]
    fn bibliography_limits_refuse_bytes_entries_and_long_fields() {
        let bytes = "x".repeat(crate::constants::AUDIT_BIB_MAX_BYTES + 1);
        let too_big = parse_bibtex(&bytes).unwrap_err();
        assert!(
            too_big.contains(&format!(
                "the limit is {}",
                crate::constants::AUDIT_BIB_MAX_BYTES
            )),
            "{too_big}"
        );

        let mut entries = String::new();
        for n in 0..=crate::constants::AUDIT_BIB_MAX_ENTRIES {
            entries.push_str(&format!("@article{{k{n}, title={{T}}}}\n"));
        }
        let too_many = parse_bibtex(&entries).unwrap_err();
        assert!(
            too_many.contains(&format!(
                "more than {} entries",
                crate::constants::AUDIT_BIB_MAX_ENTRIES
            )),
            "{too_many}"
        );

        let field = "a".repeat(crate::constants::AUDIT_BIB_MAX_FIELD_BYTES + 1);
        let too_long = parse_bibtex(&format!("@article{{k, title={{{field}}}}}")).unwrap_err();
        assert!(
            too_long.contains(&format!(
                "the limit is {}",
                crate::constants::AUDIT_BIB_MAX_FIELD_BYTES
            )),
            "{too_long}"
        );
    }

    #[test]
    fn no_publisher_record_is_unchecked_even_when_the_fields_agree() {
        let bib = parse_bibtex("@article{x, title={Left}, doi={10.1/x}}").unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/x".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Left", "doi": "10.1/x"}),
                provider: None,
                provider_error: None,
                corpus_notices: None,
            },
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("| UNCHECKED |"), "{report}");
        assert!(
            report.contains("no Crossref or DataCite record"),
            "{report}"
        );
        assert!(!report.contains("| OK |"), "{report}");
    }

    #[test]
    fn local_corpus_notices_satisfy_retraction_check_without_provider_record() {
        let bib = parse_bibtex(
            "@article{ok, title={Left}, doi={10.1/ok}}\n\
             @article{bad, title={Pulled}, doi={10.1/bad}}",
        )
        .unwrap();
        let flags = parse_library_flags(&json!({
            "items": [{
                "id": "doi:10.1/bad",
                "title": "Pulled",
                "notices": [{
                    "kind": "retraction",
                    "doi": "10.5555/ret-1",
                    "date": "2024-05-01"
                }]
            }],
            "clean": ["doi:10.1/ok"],
            "unchecked": ["doi:10.1/missing"]
        }));
        assert!(flags.contains_key("10.1/ok"));
        assert!(flags.contains_key("10.1/bad"));
        assert!(!flags.contains_key("10.1/missing"));

        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/ok".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Left", "doi": "10.1/ok"}),
                provider: None,
                provider_error: None,
                corpus_notices: flags.get("10.1/ok").cloned(),
            },
        );
        outcomes.insert(
            "10.1/bad".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Pulled", "doi": "10.1/bad"}),
                provider: None,
                provider_error: None,
                corpus_notices: flags.get("10.1/bad").cloned(),
            },
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("ok | OK | doi:10.1/ok | Left"), "{report}");
        assert!(
            report.contains("bad | RETRACTED | doi:10.1/bad | Pulled"),
            "{report}"
        );
        assert!(
            report
                .contains("retracted by doi:10.5555/ret-1 on 2024-05-01 [source: ookcite-corpus]"),
            "{report}"
        );
        assert!(!report.contains("retraction unchecked"), "{report}");
    }

    #[test]
    fn parse_library_flags_omits_unrecognized_items_and_never_marks_them_clean() {
        let flags = parse_library_flags(&json!({
            "items": [
                {
                    "id": "doi:10.1/unknown-only",
                    "title": "Some Paper",
                    "notices": [{"kind": "future-notice-kind", "doi": "10.1/n1"}]
                },
                {
                    "id": "doi:10.1/mixed",
                    "title": "Mixed Paper",
                    "notices": [
                        {"kind": "future-notice-kind", "doi": "10.1/n2"},
                        {"kind": "expression-of-concern", "doi": "10.1/eoc", "date": "2025-02-01"}
                    ]
                }
            ],
            "clean": ["doi:10.1/unknown-only", "doi:10.1/genuinely-clean"],
            "unchecked": []
        }));
        assert!(
            !flags.contains_key("10.1/unknown-only"),
            "item with only unrecognized notices must fall back externally, not be marked clean: {flags:?}"
        );
        assert_eq!(flags.get("10.1/genuinely-clean"), Some(&Vec::new()));
        let mixed = flags.get("10.1/mixed").expect("recognized notice kept");
        assert_eq!(mixed.len(), 1);
        assert_eq!(mixed[0].kind, NoticeKind::Concern);
    }

    #[test]
    fn stopping_provider_error_overrides_clean_corpus_notices_as_upstream() {
        let bib = parse_bibtex(
            "@article{throttled, title={Left}, doi={10.1/throttled}}\n\
             @article{restarting, title={Right}, doi={10.1/restarting}}\n\
             @article{forbidden, title={Denied}, doi={10.1/forbidden}}",
        )
        .unwrap();
        let flags = parse_library_flags(&json!({
            "items": [],
            "clean": ["doi:10.1/throttled", "doi:10.1/restarting", "doi:10.1/forbidden"],
            "unchecked": []
        }));
        assert_eq!(flags.get("10.1/throttled"), Some(&Vec::new()));
        assert_eq!(flags.get("10.1/restarting"), Some(&Vec::new()));
        assert_eq!(flags.get("10.1/forbidden"), Some(&Vec::new()));

        let throttled_err = "RATE LIMITED api.crossref.org for doi:10.1/throttled : \
            429 Too Many Requests (Retry-After: 30)";
        let restarting_err = "TEMPORARY ERROR api.crossref.org for doi:10.1/restarting : \
            503 Service Unavailable";
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/throttled".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Left", "doi": "10.1/throttled"}),
                provider: None,
                provider_error: Some(throttled_err.into()),
                corpus_notices: flags.get("10.1/throttled").cloned(),
            },
        );
        outcomes.insert(
            "10.1/restarting".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Right", "doi": "10.1/restarting"}),
                provider: None,
                provider_error: Some(restarting_err.into()),
                corpus_notices: flags.get("10.1/restarting").cloned(),
            },
        );
        outcomes.insert(
            "10.1/forbidden".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Denied", "doi": "10.1/forbidden"}),
                provider: None,
                provider_error: Some(
                    "ACCESS DENIED api.crossref.org for doi:10.1/forbidden : 403 Forbidden".into(),
                ),
                corpus_notices: flags.get("10.1/forbidden").cloned(),
            },
        );

        let report = render_audit(&bib, &outcomes);
        assert!(
            report.starts_with("Audited 3 entries, 3 with a DOI.\n1 UNCHECKED, 2 UPSTREAM."),
            "{report}"
        );
        assert!(
            report.contains("throttled | UPSTREAM | doi:10.1/throttled | Left"),
            "{report}"
        );
        assert!(
            report.contains("restarting | UPSTREAM | doi:10.1/restarting | Right"),
            "{report}"
        );
        assert!(
            report.contains("forbidden | UNCHECKED | doi:10.1/forbidden | Denied"),
            "{report}"
        );
        assert!(!report.contains("| OK |"), "{report}");
        let failure = crate::http_error::upstream_failure_report(&report)
            .expect("stopping provider error must surface as an upstream failure report");
        assert_eq!(failure.kind, "rate_limited");
        assert_eq!(failure.http_status, Some(429));
        assert_eq!(failure.retry_after.as_deref(), Some("30"));
    }

    #[test]
    fn error_or_empty_provider_payload_is_never_marked_ok() {
        let bib = parse_bibtex("@article{x, title={Left}, doi={10.1/x}}").unwrap();
        let payloads = [
            json!({"crossref": {"status": "429", "message": "Too Many Requests"}}),
            json!({"crossref": {"status": 429, "message": "rate limit exceeded"}}),
            json!({"status": "error", "message": "quota exceeded"}),
            json!({"datacite": {"errors": [{"status": "429", "title": "Too many requests"}]}}),
            json!({}),
        ];
        for payload in payloads {
            let mut outcomes = HashMap::new();
            outcomes.insert(
                "10.1/x".into(),
                DoiOutcome::Resolved {
                    metadata: json!({"title": "Left", "doi": "10.1/x"}),
                    provider: Some(payload.clone()),
                    provider_error: None,
                    corpus_notices: None,
                },
            );
            let report = render_audit(&bib, &outcomes);
            assert!(
                report.contains("x | UNCHECKED | doi:10.1/x | Left"),
                "payload {payload} must not be marked OK: {report}"
            );
            assert!(!report.contains("| OK |"), "{payload}: {report}");
        }
    }

    #[test]
    fn parse_library_flags_omits_clean_entries_also_listed_as_unchecked() {
        let flags = parse_library_flags(&json!({
            "items": [],
            "clean": ["doi:10.1/overlap", "doi:10.1/clean"],
            "unchecked": ["doi:10.1/overlap"]
        }));
        assert!(
            !flags.contains_key("10.1/overlap"),
            "DOI listed in both clean and unchecked must fall back externally: {flags:?}"
        );
        assert_eq!(flags.get("10.1/clean"), Some(&Vec::new()));

        let bib = parse_bibtex("@article{x, title={Left}, doi={10.1/overlap}}").unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/overlap".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Left", "doi": "10.1/overlap"}),
                provider: None,
                provider_error: None,
                corpus_notices: flags.get("10.1/overlap").cloned(),
            },
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("| UNCHECKED |"), "{report}");
        assert!(!report.contains("| OK |"), "{report}");
    }

    #[test]
    fn resolved_notices_detects_local_title_marks_and_deduplicates() {
        let dup = PublisherNotice {
            kind: NoticeKind::Retraction,
            doi: Some("10.5555/ret-1".into()),
            date: Some("2025-01-01".into()),
            from_title: false,
            source: "ookcite-corpus".into(),
        };
        let notices = resolved_notices(
            &json!({"title": "RETRACTED: Bad Paper"}),
            None,
            Some(&[dup.clone(), dup]),
        );
        assert_eq!(notices.len(), 2);
        assert!(notices
            .iter()
            .any(|n| n.from_title && n.kind == NoticeKind::Retraction));
        assert!(notices
            .iter()
            .any(|n| !n.from_title && n.doi.as_deref() == Some("10.5555/ret-1")));
    }

    #[test]
    fn validate_isbn_check_digit_accepts_valid_and_rejects_bad_digits() {
        assert_eq!(
            validate_isbn_check_digit("0-8044-2957-X"),
            Ok("080442957X".into())
        );
        assert_eq!(
            validate_isbn_check_digit("978-0-262-03384-8"),
            Ok("9780262033848".into())
        );
        assert!(validate_isbn_check_digit("0-8044-2957-9").is_err());
        assert!(validate_isbn_check_digit("978-0-262-03384-9").is_err());
        assert!(validate_isbn_check_digit("977-0-262-03384-8").is_err());
        assert!(validate_isbn_check_digit("12345").is_err());
    }

    #[test]
    fn local_syntax_issues_and_audit_flag_invalid_isbn_check_digits() {
        let bib = parse_bibtex(
            "@book{badisbn, title={Bad Book}, year={2020}, doi={10.1/book}, isbn={978-0-262-03384-9}}\n\
             @book{goodisbn, title={Good Book}, year={2020}, isbn={978-0-262-03384-8}}\n\
             @article{baddoi, doi={not-a-doi}}",
        )
        .unwrap();
        let issues = local_syntax_issues(&bib);
        assert_eq!(issues.len(), 2, "{issues:?}");
        assert!(
            issues[0].contains("badisbn | INVALID ISBN | `978-0-262-03384-9`")
                && issues[0].contains("[source: isbn-check-digit]"),
            "{issues:?}"
        );
        assert!(
            issues[1].contains("baddoi | BROKEN | malformed DOI `not-a-doi`"),
            "{issues:?}"
        );

        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/book".into(),
            resolved(
                json!({"title": "Bad Book", "date": {"year": 2020}}),
                json!({"crossref": {}}),
            ),
        );
        let report = render_audit(&bib[..1], &outcomes);
        assert!(report.contains("1 MISMATCH."), "{report}");
        assert!(
            report.contains("badisbn | MISMATCH | doi:10.1/book"),
            "{report}"
        );
        assert!(
            report.contains(
                "invalid ISBN `978-0-262-03384-9`: ISBN-13 check digit mismatch \
                 [source: isbn-check-digit]"
            ),
            "{report}"
        );
    }

    #[test]
    fn doi_less_book_with_invalid_isbn_is_flagged_as_mismatch() {
        let bib = parse_bibtex(
            "@book{nodoi_bad, title={Broken ISBN Book}, year={2021}, isbn={978-0-262-03384-9}}\n\
             @book{nodoi_ok, title={Valid ISBN Book}, year={2021}, isbn={978-0-262-03384-8}}",
        )
        .unwrap();
        let report = render_audit(&bib, &HashMap::new());
        assert!(
            report.starts_with("Audited 2 entries, 0 with a DOI.\n1 MISMATCH, 1 NO DOI."),
            "{report}"
        );
        assert!(
            report.contains("nodoi_bad | MISMATCH | Broken ISBN Book"),
            "{report}"
        );
        assert!(
            report.contains(
                "invalid ISBN `978-0-262-03384-9`: ISBN-13 check digit mismatch \
                 [source: isbn-check-digit]"
            ),
            "{report}"
        );
        assert!(
            report.contains("nodoi_ok | NO DOI | Valid ISBN Book"),
            "{report}"
        );
    }

    #[test]
    fn rate_limit_quota_and_empty_provider_are_not_clean() {
        let bib = parse_bibtex("@article{x, title={Left}, doi={10.1/x}}").unwrap();
        let providers = [
            json!({"crossref": {"status": "429", "message": "Too Many Requests"}}),
            json!({"status": "error", "message": "quota exceeded"}),
            json!({}),
            json!({"crossref": {"status": 429, "message": "rate limit"}}),
        ];
        for provider in providers {
            let mut outcomes = HashMap::new();
            outcomes.insert(
                "10.1/x".into(),
                DoiOutcome::Resolved {
                    metadata: json!({"title": "Left", "doi": "10.1/x"}),
                    provider: Some(provider),
                    provider_error: None,
                    corpus_notices: None,
                },
            );
            let report = render_audit(&bib, &outcomes);
            assert!(
                report.contains("| UNCHECKED |") || report.contains("| UPSTREAM |"),
                "{report}"
            );
            assert!(!report.contains("| OK |"), "{report}");
            assert!(!report.lines().nth(1).unwrap().contains("OK"), "{report}");
        }
    }

    #[test]
    fn error_status_beside_bibliographic_fields_is_not_ok() {
        let bib = parse_bibtex("@article{x, title={Left}, doi={10.1/x}}").unwrap();
        let providers = [
            json!({
                "crossref": {
                    "status": "429",
                    "message": "Too Many Requests",
                    "title": ["Left"]
                }
            }),
            json!({
                "crossref": {
                    "status": "error",
                    "message": "quota exceeded",
                    "doi": "10.1/x"
                }
            }),
            json!({"status": "429", "message": "Too Many Requests", "update-to": []}),
            json!({"crossref": {"status": "500", "message": "upstream unavailable"}}),
            json!({
                "crossref": {
                    "status": "failed",
                    "message": [{"message": "Too many requests"}]
                }
            }),
        ];
        for provider in providers {
            let mut outcomes = HashMap::new();
            outcomes.insert(
                "10.1/x".into(),
                DoiOutcome::Resolved {
                    metadata: json!({"title": "Left", "doi": "10.1/x"}),
                    provider: Some(provider),
                    provider_error: None,
                    corpus_notices: None,
                },
            );
            let report = render_audit(&bib, &outcomes);
            assert!(
                report.contains("| UNCHECKED |") || report.contains("| UPSTREAM |"),
                "{report}"
            );
            assert!(!report.contains("| OK |"), "{report}");
            assert!(!report.lines().nth(1).unwrap().contains("OK"), "{report}");
        }
    }

    #[test]
    fn an_error_payload_does_not_mark_library_flags_clean() {
        let flags = parse_library_flags(&json!({
            "status": "429",
            "message": "quota exceeded",
            "clean": ["10.1/bad"],
            "items": []
        }));
        assert!(
            flags.is_empty(),
            "clean on an error payload must not be stored: {flags:?}"
        );
        assert!(!flags.contains_key("10.1/bad"));
    }

    #[test]
    fn an_empty_corpus_list_does_not_hide_a_provider_error() {
        let bib = parse_bibtex("@article{x, title={Left}, doi={10.1/x}}").unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/x".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Left", "doi": "10.1/x"}),
                provider: Some(json!({"crossref": {"title": ["Left"]}})),
                provider_error: Some("quota exceeded".to_string()),
                corpus_notices: Some(Vec::new()),
            },
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("| UNCHECKED |"), "{report}");
        assert!(
            report.contains("retraction unchecked: quota exceeded"),
            "{report}"
        );
        assert!(!report.contains("| OK |"), "{report}");

        let notice = PublisherNotice {
            kind: NoticeKind::Retraction,
            doi: Some("10.5555/ret-1".to_string()),
            date: Some("2024-05-01".to_string()),
            from_title: false,
            source: "ookcite-corpus".to_string(),
        };
        outcomes.insert(
            "10.1/x".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Left", "doi": "10.1/x"}),
                provider: None,
                provider_error: Some("quota exceeded".to_string()),
                corpus_notices: Some(vec![notice]),
            },
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("| RETRACTED |"), "{report}");
        assert!(
            report.contains("retracted by doi:10.5555/ret-1 on 2024-05-01"),
            "{report}"
        );
        assert!(
            !report.contains("retraction unchecked"),
            "a corpus retraction is a completed check: {report}"
        );
    }

    #[test]
    fn an_href_label_is_not_glued_to_the_doi() {
        assert_eq!(
            clean_doi(r"\href{https://doi.org/10.5555/retracted}{paper}").as_deref(),
            Some("10.5555/retracted")
        );
        let bib =
            parse_bibtex(r"@article{k, url={\href{https://doi.org/10.5555/retracted}{paper}}}")
                .unwrap();
        assert_eq!(bib[0].doi.as_deref(), Some("10.5555/retracted"));
    }

    #[test]
    fn unchecked_overlap_is_not_corpus_clean() {
        let flags = parse_library_flags(&json!({
            "items": [],
            "clean": ["10.1/bad"],
            "unchecked": ["10.1/bad"]
        }));
        assert!(
            !flags.contains_key("10.1/bad"),
            "a DOI listed as unchecked must not be stored as clean: {flags:?}"
        );
        let bib = parse_bibtex("@article{x, title={Left}, doi={10.1/bad}}").unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/bad".into(),
            DoiOutcome::Resolved {
                metadata: json!({"title": "Left", "doi": "10.1/bad"}),
                provider: None,
                provider_error: None,
                corpus_notices: flags.get("10.1/bad").cloned(),
            },
        );
        let report = render_audit(&bib, &outcomes);
        assert!(!report.contains("| OK |"), "{report}");
        assert!(report.contains("| UNCHECKED |"), "{report}");
    }

    #[test]
    fn a_retracted_sibling_doi_is_not_dropped() {
        let bib = parse_bibtex(
            "@article{k, title={Left}, year={2020}, doi={10.5555/retracted}, doi={10.1/fixed}}",
        )
        .unwrap();
        assert_eq!(bib[0].doi.as_deref(), Some("10.5555/retracted"));
        assert_eq!(bib[0].alt_dois, vec!["10.1/fixed".to_string()]);
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/fixed".into(),
            resolved(
                json!({"title": "Left", "date": {"year": 2020}}),
                json!({
                    "crossref": {
                        "updated-by": [{"type": "correction", "DOI": "10.1/erratum"}]
                    }
                }),
            ),
        );
        outcomes.insert(
            "10.5555/retracted".into(),
            resolved(
                json!({"title": "Left", "date": {"year": 2020}}),
                json!({
                    "crossref": {
                        "updated-by": [{"type": "retraction", "DOI": "10.5555/notice"}]
                    }
                }),
            ),
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("| RETRACTED |"), "{report}");
        assert!(!report.contains("| OK |"), "{report}");
        assert!(report.contains("1 RETRACTED."), "{report}");
    }

    #[test]
    fn a_retracted_doi_in_the_url_is_kept_beside_the_doi_field() {
        let bib = parse_bibtex(
            "@article{k, title={Left}, year={2020}, doi={10.1/fixed}, \
             url={https://doi.org/10.5555/retracted}}",
        )
        .unwrap();
        assert_eq!(bib[0].doi.as_deref(), Some("10.1/fixed"));
        assert_eq!(bib[0].alt_dois, vec!["10.5555/retracted".to_string()]);
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/fixed".into(),
            resolved(
                json!({"title": "Left", "date": {"year": 2020}}),
                json!({"crossref": {}}),
            ),
        );
        outcomes.insert(
            "10.5555/retracted".into(),
            resolved(
                json!({"title": "Left", "date": {"year": 2020}}),
                json!({
                    "crossref": {
                        "updated-by": [{"type": "retraction", "DOI": "10.5555/notice"}]
                    }
                }),
            ),
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("| RETRACTED |"), "{report}");
        assert!(!report.contains("| OK |"), "{report}");
    }

    #[test]
    fn a_placeholder_doi_does_not_hide_a_doi_in_the_url() {
        let bib = parse_bibtex(
            "@article{k, title={Left}, doi={N/A}, url={https://doi.org/10.5555/retracted}}",
        )
        .unwrap();
        assert_eq!(bib[0].doi.as_deref(), Some("10.5555/retracted"));
        assert!(bib[0].malformed_doi.is_none());
        assert!(bib[0].alt_dois.is_empty());
    }

    #[test]
    fn wrapped_and_www_doi_strings_reduce_to_the_bare_doi() {
        let from_url =
            parse_bibtex(r"@article{k, url={\url{https://www.doi.org/10.1000/182}}}").unwrap();
        assert_eq!(from_url[0].doi.as_deref(), Some("10.1000/182"));
        let from_doi = parse_bibtex("@article{k, doi={doi:https://doi.org/10.1000/182}}").unwrap();
        assert_eq!(from_doi[0].doi.as_deref(), Some("10.1000/182"));
        assert_eq!(
            clean_doi("https://doi.org/10.1000/182?nosfx=y#frag").as_deref(),
            Some("10.1000/182")
        );

        let flags = parse_library_flags(&json!({
            "items": [{
                "id": "https://www.doi.org/10.1/bad",
                "notices": [{"kind": "retraction", "doi": "10.5555/notice"}]
            }],
            "clean": ["10.1/bad"]
        }));
        let notices = flags
            .get("10.1/bad")
            .expect("www id and clean id share a key");
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].kind, NoticeKind::Retraction);
    }

    #[test]
    fn a_string_macro_doi_is_the_defined_doi_and_an_unknown_macro_is_broken() {
        let bib = parse_bibtex(
            "@string{thedoi = {10.5555/retracted}}\n@article{k, title={Left}, doi = thedoi}",
        )
        .unwrap();
        assert_eq!(bib[0].doi.as_deref(), Some("10.5555/retracted"));
        assert!(bib[0].malformed_doi.is_none());

        let unknown = parse_bibtex("@article{k, doi = notdefined}").unwrap();
        assert!(unknown[0].doi.is_none());
        assert_eq!(unknown[0].malformed_doi.as_deref(), Some("notdefined"));
        let report = render_audit(&unknown, &HashMap::new());
        assert!(report.contains("| BROKEN |"), "{report}");
        assert!(!report.contains("| OK |"), "{report}");
    }

    #[test]
    fn a_percent_comment_inside_a_doi_does_not_change_the_lookup_key() {
        let bib = "@article{k, doi={10.5555/retracted% this is a comment\n}}\n";
        let entries = parse_bibtex(bib).unwrap();
        assert_eq!(entries[0].doi.as_deref(), Some("10.5555/retracted"));
        let quoted =
            parse_bibtex("@article{k, doi=\"10.5555/retracted% still a comment\n\"}\n").unwrap();
        assert_eq!(quoted[0].doi.as_deref(), Some("10.5555/retracted"));
        let encoded = parse_bibtex("@article{k, url={https://example.org/a%20b}}").unwrap();
        assert!(encoded[0].doi.is_none());
        let raw = parse_bibtex_raw("@article{k, url={https://example.org/a%20b}}\n").unwrap();
        assert_eq!(
            raw[0]
                .fields
                .iter()
                .find(|(name, _)| name == "url")
                .map(|(_, value)| value.as_str()),
            Some("https://example.org/a%20b")
        );
    }

    #[test]
    fn a_brace_or_equals_in_the_citation_key_is_an_error() {
        let err = parse_bibtex("@article{k title={Left}, doi={10.5555/retracted}}").unwrap_err();
        assert!(err.contains("citation key contains"), "{err}");
    }

    #[test]
    fn a_newline_in_the_key_or_upstream_detail_does_not_forge_a_report_line() {
        let bib = "@article{a\n2. fake | OK | doi:10.1/nope | Clean, title={Left}, doi={10.1/x}}";
        let entries = parse_bibtex(bib).unwrap();
        assert!(!entries[0].key.contains('\n'), "{}", entries[0].key);
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/x".into(),
            DoiOutcome::Upstream("provider down\n2. fake | OK | doi:10.1/nope | Clean".into()),
        );
        let report = render_audit(&entries, &outcomes);
        assert!(report.contains("| UPSTREAM |"), "{report}");
        assert!(
            !report
                .lines()
                .any(|line| line.trim_start().starts_with("2. fake")),
            "{report}"
        );
    }

    #[test]
    fn too_many_fields_or_brace_layers_are_rejected() {
        let mut fields = String::from("@article{k");
        for index in 0..20_000 {
            fields.push_str(&format!(", f{index}={{1}}"));
        }
        fields.push('}');
        let too_many = parse_bibtex(&fields).unwrap_err();
        assert!(too_many.contains("more than 256 fields"), "{too_many}");

        let mut deep = String::from("@article{k, author={");
        deep.push_str(&"{".repeat(20_000));
        deep.push_str("Name");
        deep.push_str(&"}".repeat(20_000));
        deep.push_str("}}");
        let too_deep = parse_bibtex(&deep).unwrap_err();
        assert!(
            too_deep.contains("nested more than 32 braces"),
            "{too_deep}"
        );
    }

    #[test]
    fn disagreeing_records_for_two_dois_are_mismatch_not_ok() {
        let bib = parse_bibtex("@article{k, doi={10.1/a}, doi={10.1/b}}").unwrap();
        let mut outcomes = HashMap::new();
        outcomes.insert(
            "10.1/a".into(),
            resolved(json!({"title": "Alpha"}), json!({"crossref": {}})),
        );
        outcomes.insert(
            "10.1/b".into(),
            resolved(json!({"title": "Beta"}), json!({"crossref": {}})),
        );
        let report = render_audit(&bib, &outcomes);
        assert!(report.contains("| MISMATCH |"), "{report}");
        assert!(!report.contains("| OK |"), "{report}");
        assert!(
            report.contains("distinct DOIs resolved to different records"),
            "{report}"
        );
    }

    #[test]
    fn clean_doi_rejects_traversal_and_unsafe_segments() {
        for rejected in [
            "10.1038/../../works/W1",
            "https://doi.org/10.1038/../../works/W1",
            "10.1038/./works/W1",
            "10.1038//works/W1",
            "10.1038/works/..",
            "10.1038/%2e%2e/works/W1",
            "10.1038/%2E%2E",
            "10.1038/%2e%2e%2fworks/W1",
            "10.1000/foo%2Fbar",
            "10.1000/foo%5cbar",
            "10.1000/foo\x00bar",
            "10.1000/foo%0abar",
            r"10.1000/foo\#frag",
        ] {
            assert_eq!(clean_doi(rejected), None, "must reject {rejected:?}");
        }

        assert_eq!(
            clean_doi("https://doi.org/10.1016/0304-5102(84)85118-4").as_deref(),
            Some("10.1016/0304-5102(84)85118-4")
        );
        assert_eq!(
            clean_doi("10.1088/0965-0393/22/5/055002").as_deref(),
            Some("10.1088/0965-0393/22/5/055002")
        );
        assert_eq!(
            clean_doi("https://dx.doi.org/10.1016/0022-3697(57)90059-8").as_deref(),
            Some("10.1016/0022-3697(57)90059-8")
        );

        let bib = parse_bibtex("@article{k, doi={10.1038/../../works/W1}}").unwrap();
        assert!(bib[0].doi.is_none());
        assert_eq!(
            bib[0].malformed_doi.as_deref(),
            Some("10.1038/../../works/W1")
        );
    }

    fn resolved(metadata: Value, provider: Value) -> DoiOutcome {
        DoiOutcome::Resolved {
            metadata,
            provider: Some(provider),
            provider_error: None,
            corpus_notices: None,
        }
    }

    fn status_counts(report: &str) -> Vec<usize> {
        let line = report.lines().nth(1).unwrap().trim_end_matches('.');
        line.split(", ")
            .map(|part| {
                part.split_whitespace()
                    .next()
                    .unwrap()
                    .parse::<usize>()
                    .unwrap()
            })
            .collect()
    }
}
