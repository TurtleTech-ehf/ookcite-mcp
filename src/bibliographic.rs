//! Compare a resolved DOI record with the bibliographic claim a caller
//! supplied. A DOI that exists can still be a different paper. Numeric
//! fields disagree exactly. Journal names agree after abbreviation
//! expansion. A supplied field the record does not carry is unchecked,
//! and an unchecked field is not an agreement.

use serde_json::Value;

use crate::tool_args::BibliographicClaim;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Match,
    Mismatch,
    Incomplete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Report {
    status: Status,
    lines: Vec<String>,
}

pub fn format_verify_line(doi: &str, meta: &Value, claim: Option<&BibliographicClaim>) -> String {
    let title = meta_str(meta, "title").unwrap_or("?");
    let Some(claim) = claim.filter(|claim| !claim.is_empty()) else {
        return format!("VALID {doi} : {title}");
    };
    let report = compare(meta, claim);
    match report.status {
        Status::Match => format!("VALID {doi} : {title}"),
        Status::Mismatch => join_verdict("MISMATCH", doi, title, &report.lines),
        Status::Incomplete => join_verdict("INCOMPLETE", doi, title, &report.lines),
    }
}

/// Same as [`format_verify_line`] but also folds the authors into the
/// VALID head so a line a caller pastes into a bibliography carries the
/// citation's byline, not only its title. A record with no authors (an
/// authorless stub) renders exactly like [`format_verify_line`].
pub fn format_verify_line_with_authors(
    doi: &str,
    meta: &Value,
    claim: Option<&BibliographicClaim>,
) -> String {
    let base = format_verify_line(doi, meta, claim);
    let authors = format_author_list(meta);
    if authors.is_empty() {
        return base;
    }
    match base.find('\n') {
        Some(head_end) => {
            let (head, tail) = base.split_at(head_end);
            format!("{head} — {authors}{tail}")
        }
        None => format!("{base} — {authors}"),
    }
}

fn format_author_list(meta: &Value) -> String {
    let Some(authors) = meta.get("authors").and_then(Value::as_array) else {
        return String::new();
    };
    let mut names: Vec<String> = Vec::new();
    for author in authors.iter().take(3) {
        if let Some(family) = author
            .get("family")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let given = author
                .get("given")
                .and_then(Value::as_str)
                .map(str::trim)
                .unwrap_or("");
            if given.is_empty() {
                names.push(family.to_string());
            } else {
                names.push(format!("{family}, {given}"));
            }
        } else if let Some(literal) = author
            .get("literal")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .or_else(|| {
                author
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
            })
        {
            names.push(literal.to_string());
        }
    }
    if names.is_empty() {
        return String::new();
    }
    let total = authors.len();
    let joined = names.join(", ");
    if total > names.len() {
        format!("{joined}, et al.")
    } else {
        joined
    }
}

pub fn format_validate_doi(
    requested_doi: &str,
    meta: &Value,
    claim: &BibliographicClaim,
) -> String {
    let title = meta_str(meta, "title").unwrap_or("?");
    let authors = meta["authors"]
        .as_array()
        .map(|authors| {
            authors
                .iter()
                .filter_map(|author| {
                    author["family"]
                        .as_str()
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .or_else(|| {
                            author["literal"]
                                .as_str()
                                .map(str::trim)
                                .filter(|value| !value.is_empty())
                        })
                        .or_else(|| {
                            author["name"]
                                .as_str()
                                .map(str::trim)
                                .filter(|value| !value.is_empty())
                        })
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let year = meta["date"]["year"]
        .as_i64()
        .map(|year| year.to_string())
        .unwrap_or_default();
    let journal = meta_str(meta, "journal").unwrap_or("N/A");
    let volume = meta_str(meta, "volume").unwrap_or("N/A");
    let issue = meta_str(meta, "issue").unwrap_or("N/A");
    let pages = meta_str(meta, "pages").unwrap_or("N/A");
    let doi = meta_str(meta, "doi").unwrap_or(requested_doi);
    let report = if claim.is_empty() {
        None
    } else {
        Some(compare(meta, claim))
    };
    let head = match report.as_ref().map(|report| report.status) {
        None | Some(Status::Match) => "VALID",
        Some(Status::Mismatch) => "MISMATCH",
        Some(Status::Incomplete) => "INCOMPLETE",
    };
    let mut out = format!(
        "{head}\nDOI: {doi}\nTitle: {title}\nAuthors: {authors}\nYear: {year}\nJournal: {journal}\nVolume: {volume}\nIssue: {issue}\nPages: {pages}"
    );
    if let Some(report) = report {
        if report.lines.is_empty() {
            out.push_str("\nClaim: agrees");
        } else {
            for line in report.lines {
                out.push_str("\nClaim: ");
                out.push_str(&line);
            }
        }
    }
    out
}

/// How the resolved record sits against the fields the caller supplied.
/// An empty claim is a match: there was nothing to disagree with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClaimStatus {
    Match,
    Mismatch,
    Incomplete,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimVerdict {
    pub status: ClaimStatus,
    pub lines: Vec<String>,
}

pub fn claim_verdict(meta: &Value, claim: &BibliographicClaim) -> ClaimVerdict {
    if claim.is_empty() {
        return ClaimVerdict {
            status: ClaimStatus::Match,
            lines: Vec::new(),
        };
    }
    let report = compare(meta, claim);
    ClaimVerdict {
        status: match report.status {
            Status::Match => ClaimStatus::Match,
            Status::Mismatch => ClaimStatus::Mismatch,
            Status::Incomplete => ClaimStatus::Incomplete,
        },
        lines: report.lines,
    }
}

fn join_verdict(head: &str, doi: &str, title: &str, lines: &[String]) -> String {
    let mut out = vec![format!("{head} {doi} : {title}")];
    out.extend(lines.iter().cloned());
    out.join("\n")
}

fn compare(meta: &Value, claim: &BibliographicClaim) -> Report {
    let mut lines = Vec::new();
    let mut disagreed = false;
    let mut unchecked = false;

    if let Some(title) = claim.title.as_deref().filter(|s| !s.trim().is_empty()) {
        judge(
            "title",
            title,
            meta_str(meta, "title"),
            title_relation,
            &mut lines,
            &mut disagreed,
            &mut unchecked,
        );
    }
    if let Some(authors) = claim.authors.as_ref().filter(|names| !names.is_empty()) {
        match author_relation(authors, meta) {
            Relation::Agree => {}
            Relation::Disagree(detail) => {
                lines.push(format!("authors: {detail}"));
                disagreed = true;
            }
            Relation::Unchecked(detail) => {
                lines.push(format!("authors: {detail}"));
                unchecked = true;
            }
        }
    }
    if let Some(year) = claim.year {
        let record = meta["date"]["year"]
            .as_i64()
            .or_else(|| meta["year"].as_i64());
        match record {
            Some(record) if record == i64::from(year) => {}
            Some(record) => {
                lines.push(format!("year: claimed {year}, record {record}"));
                disagreed = true;
            }
            None => {
                lines.push(format!("year: claimed {year}, record has none"));
                unchecked = true;
            }
        }
    }
    if let Some(journal) = claim.journal.as_deref().filter(|s| !s.trim().is_empty()) {
        judge(
            "journal",
            journal,
            meta_str(meta, "journal"),
            journal_relation,
            &mut lines,
            &mut disagreed,
            &mut unchecked,
        );
    }
    if let Some(volume) = claim.volume.as_deref().filter(|s| !s.trim().is_empty()) {
        judge(
            "volume",
            volume,
            meta_str(meta, "volume"),
            |claim, record| ident_relation(claim, record, norm_numish),
            &mut lines,
            &mut disagreed,
            &mut unchecked,
        );
    }
    if let Some(issue) = claim.issue.as_deref().filter(|s| !s.trim().is_empty()) {
        judge(
            "issue",
            issue,
            meta_str(meta, "issue"),
            |claim, record| ident_relation(claim, record, norm_numish),
            &mut lines,
            &mut disagreed,
            &mut unchecked,
        );
    }
    if let Some(pages) = claim.pages.as_deref().filter(|s| !s.trim().is_empty()) {
        judge(
            "pages",
            pages,
            meta_str(meta, "pages"),
            pages_relation,
            &mut lines,
            &mut disagreed,
            &mut unchecked,
        );
    }

    let status = if disagreed {
        Status::Mismatch
    } else if unchecked {
        Status::Incomplete
    } else {
        Status::Match
    };
    Report { status, lines }
}

enum Relation {
    Agree,
    Disagree(String),
    Unchecked(String),
}

fn judge(
    field: &str,
    claimed: &str,
    record: Option<&str>,
    relate: impl Fn(&str, &str) -> Relation,
    lines: &mut Vec<String>,
    disagreed: &mut bool,
    unchecked: &mut bool,
) {
    let Some(record) = record.filter(|value| !value.trim().is_empty()) else {
        lines.push(format!("{field}: claimed {claimed}, record has none"));
        *unchecked = true;
        return;
    };
    match relate(claimed, record) {
        Relation::Agree => {}
        Relation::Disagree(detail) => {
            lines.push(format!("{field}: {detail}"));
            *disagreed = true;
        }
        Relation::Unchecked(detail) => {
            lines.push(format!("{field}: {detail}"));
            *unchecked = true;
        }
    }
}

fn ident_relation(claimed: &str, record: &str, norm: impl Fn(&str) -> String) -> Relation {
    if norm(claimed) == norm(record) {
        Relation::Agree
    } else {
        Relation::Disagree(format!("claimed {claimed}, record {record}"))
    }
}

fn meta_str<'a>(meta: &'a Value, key: &str) -> Option<&'a str> {
    meta[key].as_str().filter(|value| !value.is_empty())
}

fn norm_numish(value: &str) -> String {
    let trimmed = value.trim();
    if trimmed.chars().all(|c| c.is_ascii_digit()) {
        let stripped = trimmed.trim_start_matches('0');
        if stripped.is_empty() {
            "0".to_string()
        } else {
            stripped.to_string()
        }
    } else {
        trimmed.to_ascii_lowercase()
    }
}

fn pages_relation(claimed: &str, record: &str) -> Relation {
    let Some(claim) = page_span(claimed) else {
        return ident_relation(claimed, record, |s| s.trim().to_ascii_lowercase());
    };
    let Some(record_span) = page_span(record) else {
        return ident_relation(claimed, record, |s| s.trim().to_ascii_lowercase());
    };
    let agrees = match (claim, record_span) {
        ((start, None), (record_start, Some(end))) => start >= record_start && start <= end,
        ((start, None), (record_start, None)) => start == record_start,
        ((start, Some(end)), (record_start, Some(record_end))) => {
            start == record_start && end == record_end
        }
        ((start, Some(_)), (record_start, None)) => start == record_start,
    };
    if agrees {
        Relation::Agree
    } else {
        Relation::Disagree(format!("claimed {claimed}, record {record}"))
    }
}

fn page_span(value: &str) -> Option<(u32, Option<u32>)> {
    let mut nums = Vec::new();
    let mut current = String::new();
    for ch in value.chars() {
        if ch.is_ascii_digit() {
            current.push(ch);
        } else if !current.is_empty() {
            nums.push(current.parse::<u32>().ok()?);
            current.clear();
        }
    }
    if !current.is_empty() {
        nums.push(current.parse::<u32>().ok()?);
    }
    match nums.as_slice() {
        [start] => Some((*start, None)),
        [start, end, ..] => Some((*start, Some(*end))),
        [] => None,
    }
}

fn author_relation(claimed: &[String], meta: &Value) -> Relation {
    let record = record_families(meta);
    if record.is_empty() {
        return Relation::Unchecked(format!("claimed {}, record has none", claimed.join(", ")));
    }
    let absent: Vec<&str> = claimed
        .iter()
        .filter(|name| !claimed_matches_any_family(name, &record))
        .map(String::as_str)
        .collect();
    if absent.is_empty() {
        Relation::Agree
    } else {
        let shown = record
            .iter()
            .map(|family| family.display.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Relation::Disagree(format!(
            "claimed {} absent from record {shown}",
            absent.join(", ")
        ))
    }
}

struct Family {
    norm: String,
    full_norm: String,
    display: String,
}

fn is_corporate_author_name(name: &str) -> bool {
    let decoded = decode_latex_accents(name);
    let words: Vec<String> = decoded
        .split(|ch: char| !ch.is_alphanumeric() && !is_combining_mark(ch))
        .map(fold_alnum_token)
        .filter(|word| !word.is_empty())
        .collect();
    if words.len() < 2 {
        return false;
    }
    matches!(
        words.last().map(String::as_str),
        Some(
            "collaboration"
                | "consortium"
                | "group"
                | "team"
                | "committee"
                | "organization"
                | "organisation"
                | "institute"
                | "society"
                | "association"
                | "initiative"
                | "project"
                | "network"
                | "panel"
                | "board"
                | "council"
                | "commission"
                | "foundation"
                | "agency"
                | "authority"
                | "center"
                | "centre"
                | "workinggroup"
        )
    )
}

fn claimed_matches_any_family(claimed: &str, record: &[Family]) -> bool {
    let full = norm_token(claimed);
    if is_corporate_author_name(claimed) {
        return !full.is_empty() && record.iter().any(|have| have.full_norm == full);
    }
    let family = family_of(claimed);
    record.iter().any(|have| {
        (!family.is_empty() && (have.norm == family || have.full_norm == family))
            || (!full.is_empty() && have.full_norm == full)
    })
}

fn family_from_author_value(author: &Value) -> Option<Family> {
    let family_field = author["family"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let has_given = author["given"]
        .as_str()
        .map(str::trim)
        .is_some_and(|value| !value.is_empty());
    let (display, corporate) = if let Some(family) = family_field {
        (
            family.to_string(),
            !has_given && is_corporate_author_name(family),
        )
    } else if let Some(literal) = author["literal"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        (literal.to_string(), true)
    } else if let Some(name) = author["name"]
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        (name.to_string(), true)
    } else {
        let raw = author.as_str().map(str::trim).filter(|v| !v.is_empty())?;
        (raw.to_string(), is_corporate_author_name(raw))
    };
    let full_norm = norm_token(&display);
    let norm = if corporate {
        full_norm.clone()
    } else {
        family_of(&display)
    };
    if norm.is_empty() && full_norm.is_empty() {
        None
    } else {
        Some(Family {
            norm,
            full_norm,
            display,
        })
    }
}

fn record_families(meta: &Value) -> Vec<Family> {
    meta["authors"]
        .as_array()
        .map(|authors| {
            authors
                .iter()
                .filter_map(family_from_author_value)
                .collect()
        })
        .unwrap_or_default()
}

fn family_of(name: &str) -> String {
    let decoded = decode_latex_accents(name);
    let trimmed = decoded.trim();
    if let Some((family, _)) = trimmed.split_once(',') {
        return norm_token(family);
    }
    if is_corporate_author_name(trimmed) {
        return norm_token(trimmed);
    }
    trimmed
        .split_whitespace()
        .next_back()
        .map(norm_token)
        .unwrap_or_default()
}

/// Diacritic- and LaTeX-folded surname key for author matching across tools.
pub(crate) fn surname_key(name: &str) -> String {
    family_of(name)
}

/// Diacritic- and LaTeX-folded alphanumeric words for title overlap and
/// duplicate-title comparison.
pub(crate) fn folded_words(text: &str) -> Vec<String> {
    let decoded = decode_latex_accents(text);
    decoded
        .split(|ch: char| !ch.is_alphanumeric() && !is_combining_mark(ch))
        .map(fold_alnum_token)
        .filter(|word| !word.is_empty())
        .collect()
}

/// True when `claimed` matches any author object in `listed` (checking
/// `family`, `literal`, and `name`, with diacritic and LaTeX accent folding).
/// Returns `true` if `claimed` has no sortable tokens or `listed` has none.
pub(crate) fn author_matches_record_list(claimed: &str, listed: &[Value]) -> bool {
    let families: Vec<Family> = listed.iter().filter_map(family_from_author_value).collect();
    if families.is_empty() || (family_of(claimed).is_empty() && norm_token(claimed).is_empty()) {
        return true;
    }
    claimed_matches_any_family(claimed, &families)
}

/// Normalize a surname or bibliographic token for diacritic-insensitive
/// comparison: decodes LaTeX accent escapes and protective braces, strips
/// Unicode combining diacritical marks, folds precomposed Latin diacritics
/// and ligatures/strokes to ASCII lowercase, and preserves non-Latin letters
/// lowercased so Cyrillic/Greek/CJK surnames remain distinct.
fn norm_token(value: &str) -> String {
    let decoded = decode_latex_accents(value);
    fold_alnum_token(&decoded)
}

fn fold_alnum_token(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if is_combining_mark(ch) {
            continue;
        }
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            continue;
        }
        if let Some(folded) = fold_latin_char(ch) {
            out.push_str(folded);
            continue;
        }
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

pub(crate) fn is_combining_mark(ch: char) -> bool {
    matches!(
        ch as u32,
        0x0300..=0x036F
            | 0x1AB0..=0x1AFF
            | 0x1DC0..=0x1DFF
            | 0x20D0..=0x20FF
            | 0xFE20..=0xFE2F
    )
}

/// Nested braced accent arguments stop at this depth. Deeper text is copied
/// with the braces and backslashes removed, so a few kilobytes of `\'{`
/// cannot overflow the stack.
const MAX_LATEX_ACCENT_DEPTH: usize = 8;

/// Decode common BibTeX/LaTeX accent escapes (`\'e`, `\'{e}`, `\c{s}`, `\v c`,
/// `\"{o}`, `{\o}`, `{\l}`, `\'{\i}`) and strip protective braces `{`/`}`
/// while preserving inner text.
pub(crate) fn decode_latex_accents(input: &str) -> String {
    decode_latex_accents_at(input, 0)
}

fn decode_latex_accents_at(input: &str, depth: usize) -> String {
    if !input.contains('\\') && !input.contains('{') && !input.contains('}') {
        return input.to_string();
    }
    let chars: Vec<char> = input.chars().collect();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch == '{' || ch == '}' {
            i += 1;
            continue;
        }
        if ch != '\\' {
            out.push(ch);
            i += 1;
            continue;
        }
        if i + 1 >= chars.len() {
            break;
        }
        let next = chars[i + 1];
        // Symbol accent commands: \', \`, \^, \", \~, \=, \.
        if matches!(next, '\'' | '`' | '^' | '"' | '~' | '=' | '.') {
            i += 2;
            while i < chars.len() && chars[i].is_whitespace() {
                i += 1;
            }
            i = consume_latex_accent_arg(&chars, i, &mut out, depth);
            continue;
        }
        if next.is_ascii_alphabetic() {
            let start = i + 1;
            let mut end = start;
            while end < chars.len() && chars[end].is_ascii_alphabetic() {
                end += 1;
            }
            let cmd: String = chars[start..end].iter().collect();
            // Single-letter accent commands: \c{s}, \v{c}, \u{g}, \H{o}, \d{h}, \b{b}, \r{a}, \k{a}, \t{oo}
            if matches!(
                cmd.as_str(),
                "c" | "v" | "u" | "H" | "d" | "b" | "r" | "k" | "t"
            ) {
                let mut arg_pos = end;
                let had_space = arg_pos < chars.len() && chars[arg_pos].is_whitespace();
                while arg_pos < chars.len() && chars[arg_pos].is_whitespace() {
                    arg_pos += 1;
                }
                if arg_pos < chars.len()
                    && (chars[arg_pos] == '{' || had_space || chars[arg_pos] == '\\')
                {
                    i = consume_latex_accent_arg(&chars, arg_pos, &mut out, depth);
                    continue;
                }
            }
            // Special letter macros
            if let Some(replacement) = latex_letter_macro(&cmd) {
                out.push_str(replacement);
                i = end;
                // A single space terminating a LaTeX macro (\o rensen, \l ukasiewicz) is not a word break.
                if i < chars.len() && chars[i] == ' ' {
                    i += 1;
                }
                continue;
            }
            // Unknown macro: skip the control sequence name, keep following text.
            i = end;
            continue;
        }
        // Escaped punctuation (e.g. \-, \&, \_)
        out.push(next);
        i += 2;
    }
    out
}

fn consume_latex_accent_arg(chars: &[char], mut i: usize, out: &mut String, depth: usize) -> usize {
    if i >= chars.len() {
        return i;
    }
    if chars[i] == '{' {
        i += 1;
        let mut brace_depth = 1usize;
        let start = i;
        while i < chars.len() && brace_depth > 0 {
            if chars[i] == '{' {
                brace_depth += 1;
            } else if chars[i] == '}' {
                brace_depth -= 1;
                if brace_depth == 0 {
                    break;
                }
            }
            i += 1;
        }
        if depth >= MAX_LATEX_ACCENT_DEPTH {
            for ch in &chars[start..i] {
                if *ch != '{' && *ch != '}' && *ch != '\\' {
                    out.push(*ch);
                }
            }
        } else {
            let inner: String = chars[start..i].iter().collect();
            out.push_str(&decode_latex_accents_at(&inner, depth + 1));
        }
        if i < chars.len() && chars[i] == '}' {
            i += 1;
        }
        return i;
    }
    if chars[i] == '\\' && i + 1 < chars.len() {
        let start = i + 1;
        let mut end = start;
        while end < chars.len() && chars[end].is_ascii_alphabetic() {
            end += 1;
        }
        let cmd: String = chars[start..end].iter().collect();
        if let Some(replacement) = latex_letter_macro(&cmd) {
            out.push_str(replacement);
            return end;
        }
    }
    out.push(chars[i]);
    i + 1
}

fn latex_letter_macro(cmd: &str) -> Option<&'static str> {
    match cmd {
        "i" => Some("i"),
        "j" => Some("j"),
        "l" => Some("l"),
        "L" => Some("L"),
        "o" => Some("o"),
        "O" => Some("O"),
        "aa" => Some("a"),
        "AA" => Some("A"),
        "ae" => Some("ae"),
        "AE" => Some("AE"),
        "oe" => Some("oe"),
        "OE" => Some("OE"),
        "ss" => Some("ss"),
        "SS" => Some("SS"),
        "dh" | "dj" => Some("d"),
        "DH" | "DJ" => Some("D"),
        "th" => Some("th"),
        "TH" => Some("TH"),
        "ng" => Some("ng"),
        "NG" => Some("NG"),
        "ij" => Some("ij"),
        "IJ" => Some("IJ"),
        _ => None,
    }
}

/// Map precomposed Latin characters (Latin-1 Supplement, Latin Extended-A,
/// Latin Extended-B, and Latin Extended Additional) to their lowercase ASCII
/// base letters.
fn fold_latin_char(ch: char) -> Option<&'static str> {
    Some(match ch {
        // A
        'À'..='Å'
        | 'à'..='å'
        | 'Ā'..='ą'
        | 'Ǎ'
        | 'ǎ'
        | 'Ǟ'..='ǡ'
        | 'Ǻ'
        | 'ǻ'
        | 'Ȁ'..='ȃ'
        | 'Ȧ'
        | 'ȧ'
        | 'Ⱥ'
        | 'Ḁ'
        | 'ḁ'
        | 'ẚ'
        | 'Ạ'..='ặ' => "a",
        'Æ' | 'æ' | 'Ǣ' | 'ǣ' | 'Ǽ' | 'ǽ' => "ae",
        // B
        'ƀ'..='ƅ' | 'Ḃ'..='ḇ' => "b",
        // C
        'Ç' | 'ç' | 'Ć'..='č' | 'Ƈ' | 'ƈ' | 'Ȼ' | 'ȼ' | 'Ḉ' | 'ḉ' => "c",
        // D
        'Ð' | 'ð' | 'Ď'..='đ' | 'Ɖ'..='ƌ' | 'ȡ' | 'Ḋ'..='ḓ' => "d",
        'Ǆ'..='ǆ' | 'Ǳ'..='ǳ' => "dz",
        // E
        'È'..='Ë'
        | 'è'..='ë'
        | 'Ē'..='ě'
        | 'Ǝ'..='Ɛ'
        | 'Ȅ'..='ȇ'
        | 'Ȩ'
        | 'ȩ'
        | 'Ɇ'
        | 'ɇ'
        | 'Ḕ'..='ḝ'
        | 'Ẹ'..='ệ' => "e",
        // F
        'Ƒ' | 'ƒ' | 'Ḟ' | 'ḟ' => "f",
        'ﬀ' => "ff",
        'ﬁ' => "fi",
        'ﬂ' => "fl",
        'ﬃ' => "ffi",
        'ﬄ' => "ffl",
        'ﬅ' | 'ﬆ' => "st",
        // G
        'Ĝ'..='ģ' | 'Ɠ' | 'Ǥ'..='ǧ' | 'Ǵ' | 'ǵ' | 'Ḡ' | 'ḡ' => "g",
        // H
        'Ĥ'..='ħ' | 'Ȟ' | 'ȟ' | 'Ḣ'..='ḫ' | 'ẖ' => "h",
        // I
        'Ì'..='Ï' | 'ì'..='ï' | 'Ĩ'..='ı' | 'Ɨ' | 'Ǐ' | 'ǐ' | 'Ȉ'..='ȋ' | 'Ḭ'..='ḯ' | 'Ỉ'..='ị' => {
            "i"
        }
        'Ĳ' | 'ĳ' => "ij",
        // J
        'Ĵ' | 'ĵ' | 'ǰ' | 'ȷ' | 'Ɉ' | 'ɉ' => "j",
        // K
        'Ķ'..='ĸ' | 'Ƙ' | 'ƙ' | 'Ǩ' | 'ǩ' | 'Ḱ'..='ḵ' => "k",
        // L
        'Ĺ'..='ł' | 'ƚ' | 'Ƚ' | 'ȴ' | 'Ḷ'..='ḽ' => "l",
        'Ǉ'..='ǉ' => "lj",
        // M
        'Ḿ'..='ṃ' => "m",
        // N
        'Ñ' | 'ñ' | 'Ń'..='ŉ' | 'Ɲ' | 'ƞ' | 'Ǹ' | 'ǹ' | 'ȵ' | 'Ṅ'..='ṋ' => "n",
        'Ŋ' | 'ŋ' => "ng",
        'Ǌ'..='ǌ' => "nj",
        // O
        'Ò'..='Ö'
        | 'Ø'
        | 'ò'..='ö'
        | 'ø'
        | 'Ō'..='ő'
        | 'Ɵ'..='ơ'
        | 'Ǒ'
        | 'ǒ'
        | 'Ǫ'..='ǭ'
        | 'Ǿ'
        | 'ǿ'
        | 'Ȍ'..='ȏ'
        | 'Ȫ'..='ȱ'
        | 'Ṍ'..='ṓ'
        | 'Ọ'..='ợ' => "o",
        'Œ' | 'œ' => "oe",
        // P
        'Ƥ' | 'ƥ' | 'Ṕ'..='ṗ' => "p",
        // R
        'Ŕ'..='ř' | 'Ȑ'..='ȓ' | 'Ɍ' | 'ɍ' | 'Ṙ'..='ṟ' => "r",
        // S
        'Ś'..='š' | 'ſ' | 'Ș' | 'ș' | 'ȿ' | 'Ṡ'..='ṩ' | 'ẛ' => "s",
        'ß' | 'ẞ' => "ss",
        // T
        'Ţ'..='ŧ' | 'ƫ'..='Ʈ' | 'Ț' | 'ț' | 'Ⱦ' | 'ȶ' | 'Ṫ'..='ṱ' | 'ẗ' => "t",
        'Þ' | 'þ' => "th",
        // U
        'Ù'..='Ü'
        | 'ù'..='ü'
        | 'Ũ'..='ų'
        | 'Ư'
        | 'ư'
        | 'Ǔ'..='ǜ'
        | 'Ȕ'..='ȗ'
        | 'Ʉ'
        | 'Ṳ'..='ṻ'
        | 'Ụ'..='ự' => "u",
        // V
        'Ʋ' | 'Ṽ'..='ṿ' => "v",
        // W
        'Ŵ' | 'ŵ' | 'Ẁ'..='ẉ' | 'ẘ' => "w",
        // X
        'Ẋ'..='ẍ' => "x",
        // Y
        'Ý'
        | 'ý'
        | 'ÿ'
        | 'Ŷ'..='Ÿ'
        | 'Ƴ'
        | 'ƴ'
        | 'Ȳ'
        | 'ȳ'
        | 'Ɏ'
        | 'ɏ'
        | 'Ẏ'
        | 'ẏ'
        | 'ẙ'
        | 'Ỳ'..='ỹ' => "y",
        // Z
        'Ź'..='ž' | 'Ƶ' | 'ƶ' | 'Ȥ' | 'ȥ' | 'ɀ' | 'Ẑ'..='ẓ' => "z",
        _ => return None,
    })
}

fn journal_relation(claimed: &str, record: &str) -> Relation {
    let claim_key = journal_key(claimed);
    let record_key = journal_key(record);
    if claim_key == record_key || iso4_equivalent(claimed, record) {
        return Relation::Agree;
    }
    let claim_tokens: Vec<&str> = claim_key.split_whitespace().collect();
    if claim_tokens.len() == 1 {
        let token = claim_tokens[0];
        let known = record_key.split_whitespace().any(|word| word == token);
        if !known && token.len() <= 6 && token.chars().all(|ch| ch.is_ascii_alphabetic()) {
            return Relation::Unchecked(format!(
                "claimed {claimed}, record {record} (abbreviation not compared)"
            ));
        }
    }
    Relation::Disagree(format!("claimed {claimed}, record {record}"))
}

/// ISO 4 abbreviations and the full venue name are the same journal.
///
/// Token order is kept. A short token matches the long word when it is a
/// prefix of length 3 or more, a two-letter prefix, or the single letter
/// `j` for journal. A one-letter section label such as `B` matches only itself.
fn iso4_equivalent(claimed: &str, record: &str) -> bool {
    iso4_align(claimed, record) || iso4_align(record, claimed)
}

fn iso4_align(short: &str, long: &str) -> bool {
    let claim = iso4_tokens(short);
    let record = iso4_tokens(long);
    if claim.is_empty() || claim.len() != record.len() {
        return false;
    }
    claim
        .iter()
        .zip(record.iter())
        .all(|(abbr, full)| iso4_token_match(abbr, full))
}

fn iso4_tokens(value: &str) -> Vec<String> {
    let decoded = decode_latex_accents(value);
    decoded
        .split(|ch: char| !ch.is_alphanumeric() && !is_combining_mark(ch))
        .map(fold_alnum_token)
        .filter(|token| !token.is_empty())
        .filter(|token| !matches!(token.as_str(), "the" | "of" | "and" | "for" | "in" | "on"))
        .collect()
}

fn iso4_token_match(short: &str, long: &str) -> bool {
    if short == long {
        return true;
    }
    if !long.starts_with(short) {
        return false;
    }
    if short.len() >= 2 {
        return true;
    }
    short == "j" && long == "journal"
}

fn journal_key(value: &str) -> String {
    let joined = journal_tokens(value).join(" ");
    match joined.as_str() {
        "pnas" => "proceedings national academy sciences",
        "jacs" => "journal american chem society",
        "jctc" => "journal chem theory computation",
        "jcp" => "journal chem phys",
        "jpc" => "journal phys chem",
        "jpca" => "journal phys chem a",
        "jpcb" => "journal phys chem b",
        "jpcl" => "journal phys chem letters",
        "prl" => "phys review letters",
        "prb" => "phys review b",
        "pra" => "phys review a",
        "pre" => "phys review e",
        other => other,
    }
    .to_string()
}

fn journal_tokens(value: &str) -> Vec<String> {
    let decoded = decode_latex_accents(value);
    let mut tokens = Vec::new();
    for raw in decoded.split(|ch: char| !ch.is_alphanumeric() && !is_combining_mark(ch)) {
        let lower = fold_alnum_token(raw);
        if lower.is_empty() {
            continue;
        }
        let expanded = match lower.as_str() {
            "the" | "of" | "and" | "for" | "in" => continue,
            "j" | "jour" | "jrnl" | "journal" => "journal",
            "phys" | "physical" | "physics" => "phys",
            "chem" | "chemical" | "chemistry" => "chem",
            "rev" | "review" | "reviews" => "review",
            "lett" | "letter" | "letters" => "letters",
            "sci" => "science",
            "proc" => "proceedings",
            "natl" => "national",
            "am" | "amer" => "american",
            "int" | "intl" => "international",
            "comm" | "commun" => "communications",
            "res" => "research",
            "soc" => "society",
            "acad" => "academy",
            "biol" => "biological",
            "med" => "medical",
            "eng" => "engineering",
            "appl" => "applied",
            "theor" => "theoretical",
            "comp" | "comput" => "computation",
            "trans" => "transactions",
            _ => &lower,
        };
        tokens.push(expanded.to_string());
    }
    tokens
}

const MIN_TITLE_TOKENS: usize = 4;
const MIN_TITLE_COVERAGE: f64 = 0.5;

fn title_relation(claimed: &str, record: &str) -> Relation {
    let claim = content_tokens(claimed);
    let record_tokens = content_tokens(record);
    if claim.is_empty() || record_tokens.is_empty() {
        return Relation::Unchecked(format!("claimed {claimed}, record {record}"));
    }
    if claim == record_tokens {
        return Relation::Agree;
    }
    let shared = claim
        .iter()
        .filter(|token| record_tokens.iter().any(|have| have == *token))
        .count();
    if shared == 0 {
        return Relation::Disagree(format!("claimed {claimed}, record {record}"));
    }
    let longer = claim.len().max(record_tokens.len());
    let coverage = shared as f64 / longer as f64;
    let union = claim.len() + record_tokens.len() - shared;
    let jaccard = shared as f64 / union as f64;
    let enough = claim.len() >= MIN_TITLE_TOKENS && record_tokens.len() >= MIN_TITLE_TOKENS;
    let overlapped = is_subsequence(&claim, &record_tokens)
        || is_subsequence(&record_tokens, &claim)
        || jaccard >= 0.25;
    if enough && coverage >= MIN_TITLE_COVERAGE && overlapped {
        Relation::Agree
    } else {
        Relation::Disagree(format!("claimed {claimed}, record {record}"))
    }
}

fn content_tokens(value: &str) -> Vec<String> {
    let decoded = decode_latex_accents(value);
    decoded
        .split(|ch: char| !ch.is_alphanumeric() && !is_combining_mark(ch))
        .map(fold_alnum_token)
        .filter(|token| token.len() > 2)
        .filter(|token| {
            !matches!(
                token.as_str(),
                "the" | "and" | "for" | "with" | "from" | "its"
            )
        })
        .collect()
}

fn is_subsequence(needle: &[String], hay: &[String]) -> bool {
    let mut rest = hay;
    for token in needle {
        match rest.iter().position(|have| have == token) {
            Some(index) => rest = &rest[index + 1..],
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn voth_1993() -> Value {
        json!({
            "doi": "10.1021/j100134a002",
            "title": "Feynman path integral formulation of quantum mechanical transition-state theory",
            "authors": [{"family": "Voth", "given": "Gregory A."}],
            "date": {"year": 1993},
            "journal": "The Journal of Physical Chemistry",
            "volume": "97",
            "issue": "32",
            "pages": "8365-8377"
        })
    }

    fn claim_1989_jpc() -> BibliographicClaim {
        BibliographicClaim {
            title: None,
            year: Some(1989),
            journal: Some("J. Phys. Chem.".into()),
            volume: Some("93".into()),
            issue: None,
            pages: Some("7009".into()),
            authors: Some(vec!["Voth".into(), "Chandler".into(), "Miller".into()]),
        }
    }

    #[test]
    fn existence_only_stays_valid() {
        let line = format_verify_line("10.1021/j100134a002", &voth_1993(), None);
        assert_eq!(
            line,
            "VALID 10.1021/j100134a002 : Feynman path integral formulation of quantum mechanical transition-state theory"
        );
    }

    #[test]
    fn voth_1989_claim_on_the_1993_review_is_a_mismatch() {
        let line = format_verify_line("10.1021/j100134a002", &voth_1993(), Some(&claim_1989_jpc()));
        assert!(line.starts_with("MISMATCH "), "{line}");
        assert!(!line.contains("VALID"), "{line}");
        assert!(line.contains("year: claimed 1989, record 1993"), "{line}");
        assert!(line.contains("volume: claimed 93, record 97"), "{line}");
        assert!(
            line.contains("pages: claimed 7009, record 8365-8377"),
            "{line}"
        );
        assert!(line.contains("Chandler"), "{line}");
        assert!(!line.contains("journal:"), "{line}");
    }

    #[test]
    fn matching_jcp_record_agrees_including_abbreviated_journal_and_first_page() {
        let meta = json!({
            "doi": "10.1063/1.457242",
            "title": "Rigorous formulation of quantum transition state theory and its dynamical corrections",
            "authors": [
                {"family": "Voth"},
                {"family": "Chandler"},
                {"family": "Miller"}
            ],
            "date": {"year": 1989},
            "journal": "The Journal of Chemical Physics",
            "volume": "091",
            "issue": "12",
            "pages": "7749-7760"
        });
        let claim = BibliographicClaim {
            title: Some("Rigorous formulation of quantum transition state theory".into()),
            year: Some(1989),
            journal: Some("J. Chem. Phys.".into()),
            volume: Some("91".into()),
            issue: Some("12".into()),
            pages: Some("7749".into()),
            authors: Some(vec!["Gregory A. Voth".into(), "Chandler, David".into()]),
        };
        let line = format_verify_line("10.1063/1.457242", &meta, Some(&claim));
        assert!(line.starts_with("VALID "), "{line}");
    }

    #[test]
    fn journal_of_physical_chemistry_does_not_agree_with_chemical_physics() {
        let meta = json!({
            "journal": "The Journal of Chemical Physics",
            "date": {"year": 1989},
            "title": "Rigorous formulation of quantum transition state theory and its dynamical corrections",
            "authors": [{"family": "Voth"}]
        });
        let claim = BibliographicClaim {
            journal: Some("J. Phys. Chem.".into()),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1063/1.457242", &meta, Some(&claim));
        assert!(line.starts_with("MISMATCH "), "{line}");
        assert!(line.contains("journal:"), "{line}");
    }

    #[test]
    fn a_missing_volume_is_incomplete_when_nothing_else_disagrees() {
        let meta = json!({
            "title": "Feynman path integral formulation of quantum mechanical transition-state theory",
            "authors": [{"family": "Voth"}],
            "date": {"year": 1993},
            "journal": "The Journal of Physical Chemistry"
        });
        let claim = BibliographicClaim {
            year: Some(1993),
            volume: Some("97".into()),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1021/j100134a002", &meta, Some(&claim));
        assert!(line.starts_with("INCOMPLETE "), "{line}");
        assert!(!line.contains("VALID"), "{line}");
        assert!(
            line.contains("volume: claimed 97, record has none"),
            "{line}"
        );
    }

    #[test]
    fn year_disagreement_wins_over_a_missing_volume() {
        let meta = json!({
            "title": "Feynman path integral formulation of quantum mechanical transition-state theory",
            "date": {"year": 1993},
            "journal": "The Journal of Physical Chemistry",
            "authors": [{"family": "Voth"}]
        });
        let claim = BibliographicClaim {
            year: Some(1989),
            volume: Some("93".into()),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1021/j100134a002", &meta, Some(&claim));
        assert!(line.starts_with("MISMATCH "), "{line}");
        assert!(line.contains("year: claimed 1989, record 1993"), "{line}");
        assert!(line.contains("record has none"), "{line}");
    }

    #[test]
    fn the_1989_z_factor_title_does_not_agree_with_the_1993_review() {
        let claim = BibliographicClaim {
            title: Some(
                "Time correlation function and path integral analysis of quantum rate constants"
                    .into(),
            ),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1021/j100134a002", &voth_1993(), Some(&claim));
        assert!(line.starts_with("MISMATCH "), "{line}");
        assert!(line.contains("title:"), "{line}");
    }

    #[test]
    fn validate_doi_prints_pages_and_a_mismatch_head() {
        let text = format_validate_doi("10.1021/j100134a002", &voth_1993(), &claim_1989_jpc());
        assert!(text.starts_with("MISMATCH\n"), "{text}");
        assert!(text.contains("Pages: 8365-8377"), "{text}");
        assert!(!text.contains("VALID"), "{text}");
    }

    #[test]
    fn iso4_abbreviations_match_the_full_journal_name() {
        let cases = [
            (
                "J. Chem. Inf. Model.",
                "Journal of Chemical Information and Modeling",
            ),
            ("Phys. Rev. Lett.", "Physical Review Letters"),
            ("Comput. Phys. Commun.", "Computer Physics Communications"),
            ("Rev. Mod. Phys.", "Reviews of Modern Physics"),
            ("Softw. Pract. Exp.", "Software: Practice and Experience"),
            ("Sci. Data", "Scientific Data"),
            (
                "Journal of Chemical Information and Modeling",
                "J. Chem. Inf. Model.",
            ),
        ];
        for (abbreviation, record) in cases {
            let meta = json!({
                "title": "A paper about checkpoints",
                "authors": [{"family": "Goswami"}],
                "date": {"year": 2020},
                "journal": record
            });
            let claim = BibliographicClaim {
                journal: Some(abbreviation.into()),
                ..BibliographicClaim::default()
            };
            let line = format_verify_line("10.1/iso4", &meta, Some(&claim));
            assert!(
                line.starts_with("VALID "),
                "{abbreviation} vs {record}: {line}"
            );
        }
    }

    #[test]
    fn author_comparison_folds_diacritics_combining_marks_and_latex_accents() {
        // Repro cases plus Scandinavian/Slavic/Germanic/LaTeX/NFD forms.
        let cases: &[(&str, &str)] = &[
            ("Joldes", "Joldeş"),
            ("Joldes", "Joldeș"),
            ("Joldes", "Joldes\u{0327}"),
            (r"Jolde\c{s}", "Joldeş"),
            (r"Jolde{\c{s}}", "Joldes"),
            (r"Mioara Jolde\c s", "Joldeş"),
            ("Lefevre", "Lefèvre"),
            (r"Lef\`{e}vre", "Lefèvre"),
            (r"Lef{\`e}vre", "Lefevre"),
            ("Pelissier", "Pélissier"),
            (r"P\'{e}lissier", "Pélissier"),
            ("Sorensen", "Sørensen"),
            (r"S{\o}rensen", "Sørensen"),
            ("Lukasiewicz", "Łukasiewicz"),
            (r"{\L}ukasiewicz", "Łukasiewicz"),
            ("Cech", "Čech"),
            (r"\v{C}ech", "Čech"),
            ("Muller", "Müller"),
            (r#"M\"{u}ller"#, "Müller"),
            ("Csanyi", "Csányi"),
            ("Jonsson", "Jónsson"),
            ("Guillen", "Guillén"),
            ("Strass", "Straß"),
            ("Asgeirsson", "Ásgeirsson"),
            ("Gaia Collaboration", "Gaia Collaboration"),
        ];
        for (claimed, record_family) in cases {
            let meta = json!({
                "title": "Diacritic test paper",
                "authors": [{"family": record_family}],
                "date": {"year": 2024}
            });
            let claim = BibliographicClaim {
                authors: Some(vec![(*claimed).to_string()]),
                ..BibliographicClaim::default()
            };
            let line = format_verify_line("10.1/diacritic", &meta, Some(&claim));
            assert!(
                line.starts_with("VALID "),
                "claimed={claimed:?} vs record={record_family:?}: {line}"
            );
        }
    }

    #[test]
    fn author_comparison_still_rejects_distinct_surnames_and_preserves_non_latin() {
        // Distinct surname must still report MISMATCH.
        let meta = json!({
            "title": "Multi-objective optimization",
            "authors": [{"family": "Guillén"}],
            "date": {"year": 2006}
        });
        let claim = BibliographicClaim {
            authors: Some(vec!["Guillen-Gosalbez".into()]),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1016/j.compchemeng.2005.10.015", &meta, Some(&claim));
        assert!(line.starts_with("MISMATCH "), "{line}");

        // Non-Latin surnames stay distinct rather than collapsing to empty string.
        let cyrillic_meta = json!({
            "title": "Cyrillic record",
            "authors": [{"family": "Иванов"}],
            "date": {"year": 2020}
        });
        let match_claim = BibliographicClaim {
            authors: Some(vec!["Иванов".into()]),
            ..BibliographicClaim::default()
        };
        let mismatch_claim = BibliographicClaim {
            authors: Some(vec!["Петров".into()]),
            ..BibliographicClaim::default()
        };
        assert!(
            format_verify_line("10.1/cyr", &cyrillic_meta, Some(&match_claim))
                .starts_with("VALID ")
        );
        assert!(
            format_verify_line("10.1/cyr", &cyrillic_meta, Some(&mismatch_claim))
                .starts_with("MISMATCH ")
        );
    }

    #[test]
    fn title_comparison_folds_diacritics_and_latex_accents() {
        let meta = json!({
            "title": "Schrödinger equation for Lévy processes",
            "authors": [{"family": "Lévy"}],
            "date": {"year": 2020}
        });
        let claim = BibliographicClaim {
            title: Some(r#"Schr\"{o}dinger equation for Levy processes"#.into()),
            authors: Some(vec!["Levy".into()]),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1/title-fold", &meta, Some(&claim));
        assert!(line.starts_with("VALID "), "{line}");
    }

    #[test]
    fn validate_doi_and_verify_line_render_corporate_authors() {
        let meta = json!({
            "doi": "10.1051/0004-6361/202243940",
            "title": "Gaia Data Release 3",
            "authors": [
                {"name": "Gaia Collaboration"},
                {"family": "Vallenari", "given": "A."}
            ],
            "date": {"year": 2023},
            "journal": "Astronomy & Astrophysics"
        });
        let validate = format_validate_doi(
            "10.1051/0004-6361/202243940",
            &meta,
            &BibliographicClaim::default(),
        );
        assert!(
            validate.contains("Authors: Gaia Collaboration, Vallenari"),
            "{validate}"
        );
        let verify = format_verify_line_with_authors("10.1051/0004-6361/202243940", &meta, None);
        assert!(
            verify.contains("Gaia Collaboration, Vallenari, A."),
            "{verify}"
        );

        let same_corp = BibliographicClaim {
            authors: Some(vec!["Gaia Collaboration".into()]),
            ..BibliographicClaim::default()
        };
        assert!(
            format_verify_line("10.1051/0004-6361/202243940", &meta, Some(&same_corp))
                .starts_with("VALID ")
        );
        let other_corp = BibliographicClaim {
            authors: Some(vec!["CMS Collaboration".into()]),
            ..BibliographicClaim::default()
        };
        assert!(
            format_verify_line("10.1051/0004-6361/202243940", &meta, Some(&other_corp))
                .starts_with("MISMATCH ")
        );
    }

    #[test]
    fn a_deeply_nested_latex_accent_returns() {
        let depth = 1500;
        let mut input = String::new();
        for _ in 0..depth {
            input.push_str(r"\'{");
        }
        input.push('e');
        for _ in 0..depth {
            input.push('}');
        }
        let decoded = decode_latex_accents(&input);
        assert!(decoded.contains('e'), "{decoded}");
        assert!(decoded.len() < input.len(), "{decoded}");
    }

    #[test]
    fn a_short_or_trivial_title_does_not_verify_a_different_paper() {
        let zebra = BibliographicClaim {
            title: Some("Zebra".into()),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1021/j100134a002", &voth_1993(), Some(&zebra));
        assert!(line.starts_with("MISMATCH "), "{line}");
        assert!(line.contains("title:"), "{line}");

        let one_word = BibliographicClaim {
            title: Some("Feynman".into()),
            ..BibliographicClaim::default()
        };
        let subsequence = format_verify_line("10.1021/j100134a002", &voth_1993(), Some(&one_word));
        assert!(subsequence.starts_with("MISMATCH "), "{subsequence}");

        let fragment = BibliographicClaim {
            title: Some("Feynman path integral formulation".into()),
            ..BibliographicClaim::default()
        };
        let low_coverage = format_verify_line("10.1021/j100134a002", &voth_1993(), Some(&fragment));
        assert!(low_coverage.starts_with("MISMATCH "), "{low_coverage}");

        let same = json!({
            "title": "Zebra",
            "authors": [{"family": "Ng"}],
            "date": {"year": 2020}
        });
        let same_claim = BibliographicClaim {
            title: Some("Zebra".into()),
            ..BibliographicClaim::default()
        };
        assert!(
            format_verify_line("10.1000/zebra", &same, Some(&same_claim)).starts_with("VALID "),
            "the same one-word title still agrees"
        );
    }

    #[test]
    fn a_journal_section_letter_stays_distinct() {
        let parent = json!({
            "title": "Section test",
            "authors": [{"family": "Ng"}],
            "date": {"year": 2020},
            "journal": "Physical Review"
        });
        let section_a = BibliographicClaim {
            journal: Some("Physical Review A".into()),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1103/pra", &parent, Some(&section_a));
        assert!(line.starts_with("MISMATCH "), "{line}");

        let record_a = json!({
            "title": "Section test",
            "authors": [{"family": "Ng"}],
            "date": {"year": 2020},
            "journal": "Physical Review A"
        });
        for claimed in ["Physical Review A", "Phys. Rev. A", "PRA"] {
            let claim = BibliographicClaim {
                journal: Some(claimed.into()),
                ..BibliographicClaim::default()
            };
            let line = format_verify_line("10.1103/pra", &record_a, Some(&claim));
            assert!(line.starts_with("VALID "), "{claimed}: {line}");
        }
        let jpca = json!({
            "title": "Section test",
            "authors": [{"family": "Ng"}],
            "date": {"year": 2020},
            "journal": "The Journal of Physical Chemistry"
        });
        let claim_a = BibliographicClaim {
            journal: Some("Journal of Physical Chemistry A".into()),
            ..BibliographicClaim::default()
        };
        let line = format_verify_line("10.1021/jpca", &jpca, Some(&claim_a));
        assert!(line.starts_with("MISMATCH "), "{line}");
    }
}
