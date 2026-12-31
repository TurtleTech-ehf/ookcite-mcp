//! Whether a citation names the record a search found for it.
//!
//! A search has a first row for any text. For a reference nobody wrote, that
//! row is a real work with a real DOI, so the words of the citation and of
//! the record are compared before the record goes into a bibliography.

use std::collections::HashSet;

use serde_json::Value;

use crate::bib_export::clean_text;
use crate::bibliographic::{decode_latex_accents, folded_words, is_combining_mark};
use crate::http_error::one_line;
use crate::resolve_helpers::{
    excerpt, metadata_doi, resolve_payload_metadata, resolver_answer_agrees_with_ranking,
};

/// Rows of the ranking that are compared with the citation.
const COMPARED_ROWS: usize = 5;

/// A title with fewer words than this belongs to several works.
const TELLING_TITLE_WORDS: usize = 4;

/// Longest title an answer repeats for a record it did not take.
const DESCRIBED_TITLE_CHARS: usize = 120;

/// Words without a subject. They are left out on both sides.
const STOPWORDS: &[&str] = &[
    "and", "das", "dei", "del", "della", "den", "der", "des", "die", "for", "from", "into", "its",
    "las", "les", "los", "the", "und", "une", "via", "von", "with", "zum", "zur",
];

/// Words of a reference that are not about the work: labels, months, and
/// the places publishers sit in. They count only when the title has them.
const FURNITURE: &[&str] = &[
    "accessed",
    "amsterdam",
    "apr",
    "april",
    "arxiv",
    "aug",
    "august",
    "available",
    "berlin",
    "boston",
    "cambridge",
    "chapter",
    "chicago",
    "com",
    "conference",
    "dec",
    "december",
    "doi",
    "edited",
    "edition",
    "editor",
    "editors",
    "eds",
    "feb",
    "february",
    "heidelberg",
    "http",
    "https",
    "isbn",
    "issn",
    "issue",
    "jan",
    "january",
    "journal",
    "jul",
    "july",
    "jun",
    "june",
    "london",
    "mar",
    "march",
    "may",
    "nov",
    "november",
    "number",
    "oct",
    "october",
    "online",
    "org",
    "oxford",
    "page",
    "pages",
    "paris",
    "pmcid",
    "pmid",
    "preprint",
    "press",
    "princeton",
    "proceedings",
    "publisher",
    "publishers",
    "retrieved",
    "sep",
    "sept",
    "september",
    "singapore",
    "tokyo",
    "translated",
    "university",
    "url",
    "vol",
    "volume",
    "www",
    "york",
];

/// Family names that are ordinary words when they are written small.
const ORDINARY_WORDS: &[&str] = &[
    "an", "as", "at", "be", "by", "can", "day", "do", "he", "in", "is", "it", "law", "low", "man",
    "may", "my", "new", "no", "of", "old", "on", "or", "ray", "red", "sea", "see", "so", "sun",
    "to", "up", "us", "war", "way", "we",
];

/// Where a record keeps the name of the journal, book or series it is in.
const VENUE_FIELDS: &[&str] = &["journal", "booktitle", "container_title", "series", "event"];

/// What a free-text citation led to.
#[derive(Debug, Clone, PartialEq)]
pub enum TextMatch {
    /// The record the citation names.
    Named(Value),
    /// The closest record. The citation is for something else, or says too
    /// little to tell.
    Closest(Value),
    Missing,
}

pub(crate) fn field_validation_disagreements(payload: &Value) -> Vec<String> {
    payload["field_validation"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|entry| {
            entry["outcome"]
                .as_str()
                .is_some_and(|outcome| outcome.eq_ignore_ascii_case("disagree"))
        })
        .filter_map(|entry| entry["field"].as_str())
        .map(str::trim)
        .filter(|field| !field.is_empty())
        .map(str::to_string)
        .collect()
}

pub(crate) fn service_refused_verification(payload: &Value) -> bool {
    if payload.is_null() {
        return false;
    }
    if let Some(status) = payload["verification"]["status"].as_str() {
        if !status.eq_ignore_ascii_case("verified") {
            return true;
        }
    } else if let Some(match_type) = payload["match_type"].as_str() {
        if match_type.eq_ignore_ascii_case("candidate_list")
            || match_type.eq_ignore_ascii_case("partial_candidate_list")
            || match_type.eq_ignore_ascii_case("unresolved")
        {
            return true;
        }
    }
    !field_validation_disagreements(payload).is_empty()
}

/// Compare the resolver's answer and the rows of the ranking with the
/// citation. `payload` is the body of `/api/v1/resolve`, or null when that
/// call failed; `ranking` holds the rows of `/api/v1/reverse`.
pub fn choose(citation: &str, payload: &Value, ranking: &[Value]) -> TextMatch {
    let citation = Citation::read(citation);
    let answer = resolve_payload_metadata(payload);
    let agrees = answer
        .as_ref()
        .is_none_or(|answer| resolver_answer_agrees_with_ranking(answer, ranking));
    let rows = ranking
        .iter()
        .take(COMPARED_ROWS)
        .filter_map(|row| row.get("metadata"));
    let candidates = payload["candidates"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.get("metadata"));

    let mut records: Vec<&Value> = Vec::new();
    if agrees {
        records.extend(answer.as_ref());
    }
    records.extend(rows.chain(candidates));
    if !agrees {
        records.extend(answer.as_ref());
    }

    let best = citation.best(&records);
    if service_refused_verification(payload) {
        return match best.or_else(|| records.first().copied()) {
            Some(closest) => TextMatch::Closest(closest.clone()),
            None => TextMatch::Missing,
        };
    }
    if let Some(answer) = answer.as_ref().filter(|_| citation.trusts(payload)) {
        // The service matches a title to the letter and can still answer
        // with another work that has the same one.
        let own = citation.compare(answer);
        let better = best.filter(|other| {
            let other = citation.compare(other);
            (other.author == Agreement::Yes && own.author != Agreement::Yes)
                || (!agrees && other.closeness() > own.closeness())
        });
        let selected = better.unwrap_or(answer);
        if citation.has_conflicting_identifier(selected) {
            return TextMatch::Closest(selected.clone());
        }
        return TextMatch::Named(selected.clone());
    }
    match (best, records.first()) {
        (Some(best), _) if !citation.has_conflicting_identifier(best) => {
            TextMatch::Named(best.clone())
        }
        (Some(best), _) => TextMatch::Closest(best.clone()),
        (None, Some(closest)) => TextMatch::Closest((*closest).clone()),
        (None, None) => TextMatch::Missing,
    }
}

/// The resolver's own answer, when the service vouches for it or the
/// citation names it.
pub fn taken_answer(citation: &str, payload: &Value) -> Option<Value> {
    if service_refused_verification(payload) {
        return None;
    }
    let citation = Citation::read(citation);
    resolve_payload_metadata(payload).filter(|answer| {
        !citation.has_conflicting_identifier(answer)
            && (citation.trusts(payload) || citation.names(answer))
    })
}

/// What to look at in a record that was taken: the points in which the
/// citation says something else.
pub fn doubt(citation: &str, record: &Value) -> Option<String> {
    let citation = Citation::read(citation);
    if citation.is_only_an_identifier_of(record) {
        return None;
    }
    let found = citation.compare(record);
    let mut points = Vec::new();
    if found.author == Agreement::No && !found.foreign.is_empty() {
        if let Some(name) = first_author(record) {
            points.push(format!(
                "its first author, {}, is not in the citation",
                one_line(&name.display)
            ));
        }
    }
    if let (Agreement::No, Some(year)) = (found.year, record_year(record)) {
        points.push(format!("it is from {year}"));
    }
    // In a citation with capitals a small word belongs to the title. A title
    // with words the record lacks can be the title of another work.
    let subject: Vec<&str> = found
        .foreign
        .iter()
        .filter(|word| citation.capitals && !word.capital)
        .map(|word| word.raw.as_str())
        .collect();
    if subject.len() >= 2 {
        let shown = subject.iter().take(4).copied().collect::<Vec<_>>();
        points.push(format!("it says nothing of \"{}\"", shown.join(" ")));
    }
    if points.is_empty() {
        return None;
    }
    // The title does not open the line: a title can start with the word that
    // marks a failed call.
    Some(format!(
        "matched {}: {}",
        describe(record),
        points.join("; ")
    ))
}

/// The line for a citation whose closest record was not taken.
pub fn not_named(citation: &str, closest: &Value) -> String {
    let next = match metadata_doi(closest) {
        Some(_) => ". If that is the work, pass its DOI.",
        None => "",
    };
    format!(
        "No confident match for: {}. Closest record: {}{next}",
        excerpt(&one_line(citation)),
        describe(closest)
    )
}

/// A record in one line: title, first author, year, and DOI.
pub fn describe(record: &Value) -> String {
    let title = one_line(&text_of(record, "title"));
    let mut line = match title.char_indices().nth(DESCRIBED_TITLE_CHARS) {
        Some((end, _)) => format!("{}...", title[..end].trim_end()),
        None if title.is_empty() => "a record without a title".to_string(),
        None => title,
    };
    let source: Vec<String> = first_author(record)
        .map(|name| one_line(&name.display))
        .into_iter()
        .chain(record_year(record).map(|year| year.to_string()))
        .collect();
    if !source.is_empty() {
        line.push_str(&format!(" ({})", source.join(", ")));
    }
    if let Some(doi) = metadata_doi(record) {
        line.push_str(&format!(" doi:{}", one_line(&doi)));
    }
    line
}

fn text_of(record: &Value, field: &str) -> String {
    // The markup reader braces a software name for BibTeX.
    clean_text(record[field].as_str().unwrap_or("")).replace(['{', '}'], "")
}

fn record_year(record: &Value) -> Option<i64> {
    record["date"]["year"].as_i64()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Agreement {
    Yes,
    No,
    /// One side does not say.
    Unknown,
}

struct Word {
    raw: String,
    /// Lower case, without accents.
    text: String,
    /// Not written small. True for a script without case.
    capital: bool,
}

fn split_words(text: &str) -> Vec<Word> {
    decode_latex_accents(text)
        .split(|ch: char| !ch.is_alphanumeric() && !is_combining_mark(ch))
        .filter_map(|raw| {
            let text = folded_words(raw).pop()?;
            Some(Word {
                raw: raw.to_string(),
                text,
                capital: !raw.starts_with(char::is_lowercase),
            })
        })
        .collect()
}

/// One form for the singular and the plural of a word.
fn stem(word: &str) -> &str {
    match word.strip_suffix('s') {
        Some(singular) if singular.len() > 3 && !singular.ends_with('s') => singular,
        _ => word,
    }
}

/// A word that can tell one work from another.
fn is_telling(word: &str) -> bool {
    word.len() > 2 && !word.bytes().all(|byte| byte.is_ascii_digit()) && !STOPWORDS.contains(&word)
}

/// A word that every reference can have.
fn is_label(word: &str) -> bool {
    !is_telling(word) || FURNITURE.contains(&word)
}

fn has_ideographs(text: &str) -> bool {
    text.chars().any(|ch| ch >= '\u{2e80}')
}

/// The number of words a run of letters stands for. A script without spaces
/// writes a whole title as one run.
fn word_count(word: &str) -> usize {
    let ideographs = word.chars().filter(|ch| *ch >= '\u{2e80}').count();
    (ideographs / 2).max(1)
}

/// The four-digit years in a citation. A run next to a decimal point is part
/// of a DOI or an arXiv number.
fn years(text: &str) -> Vec<i64> {
    let chars: Vec<char> = text.chars().collect();
    let digit_at = |index: Option<usize>| {
        index
            .and_then(|index| chars.get(index))
            .is_some_and(char::is_ascii_digit)
    };
    let dot_at = |index: Option<usize>| index.and_then(|index| chars.get(index)) == Some(&'.');
    let mut found = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let end = start
            + chars[start..]
                .iter()
                .take_while(|ch| ch.is_ascii_digit())
                .count();
        if end == start {
            start += 1;
            continue;
        }
        let after_point = dot_at(start.checked_sub(1)) && digit_at(start.checked_sub(2));
        let before_point = dot_at(Some(end)) && digit_at(Some(end + 1));
        if end - start == 4 && !after_point && !before_point {
            let year = chars[start..end].iter().collect::<String>().parse::<i64>();
            found.extend(year.ok().filter(|year| (1500..=2100).contains(year)));
        }
        start = end;
    }
    found
}

/// `short` is `long` with letters left out, as in `Natl` for `National` and
/// `Lett` for `Letters`.
fn abbreviates(short: &str, long: &str) -> bool {
    if short.len() < 3 || short.chars().next() != long.chars().next() {
        return false;
    }
    let mut rest = long.chars();
    short.chars().all(|ch| rest.any(|other| other == ch))
}

fn initials(text: &str) -> String {
    folded_words(text)
        .iter()
        .filter(|word| {
            !STOPWORDS.contains(&word.as_str())
                && !matches!(word.as_str(), "a" | "an" | "de" | "in" | "la" | "of" | "on")
        })
        .filter_map(|word| word.chars().next())
        .collect()
}

/// `Mueller` is how some catalogues write `Müller`.
fn name_key(name: &str) -> String {
    name.replace("ae", "a")
        .replace("oe", "o")
        .replace("ue", "u")
}

struct Name {
    display: String,
    family: String,
    given: String,
    /// A collaboration or an institution, which citations abbreviate freely.
    group: bool,
}

fn name_of(person: &Value) -> Option<Name> {
    let text = |value: &Value| {
        value
            .as_str()
            .map(clean_text)
            .filter(|text| !text.trim().is_empty())
    };
    if let Some(family) = text(&person["family"]) {
        return Some(Name {
            display: family.clone(),
            family,
            given: text(&person["given"]).unwrap_or_default(),
            group: false,
        });
    }
    if let Some(literal) = text(&person["literal"]) {
        return Some(Name {
            display: literal.clone(),
            family: literal,
            given: String::new(),
            group: true,
        });
    }
    let whole = text(&person["name"]).or_else(|| text(person))?;
    let (given, family) = match whole.split_once(',') {
        Some((family, given)) => (given, family),
        None => whole.rsplit_once(' ').unwrap_or(("", &whole)),
    };
    Some(Name {
        display: whole.clone(),
        family: family.trim().to_string(),
        given: given.trim().to_string(),
        group: false,
    })
}

fn people<'a>(record: &'a Value, field: &str) -> impl Iterator<Item = Name> + 'a {
    record[field]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(name_of)
}

fn first_author(record: &Value) -> Option<Name> {
    name_of(record["authors"].as_array()?.first()?)
}

struct Citation {
    lower: String,
    words: Vec<Word>,
    stems: HashSet<String>,
    years: Vec<i64>,
    /// The citation is written with capitals, so a small word is no name.
    capitals: bool,
}

impl Citation {
    fn read(citation: &str) -> Self {
        let words = split_words(citation);
        Self {
            lower: citation.to_lowercase(),
            stems: words
                .iter()
                .map(|word| stem(&word.text).to_string())
                .collect(),
            years: years(citation),
            capitals: citation.chars().any(char::is_uppercase),
            words,
        }
    }

    /// Nothing but numbers and labels, as in an ISBN or an arXiv number.
    fn is_identifier(&self) -> bool {
        self.words.iter().all(|word| is_label(&word.text))
    }

    /// The service checked its answer against the citation, or the citation
    /// has no words to check it with.
    fn trusts(&self, payload: &Value) -> bool {
        let says = |value: &Value, wanted: &str| {
            value
                .as_str()
                .is_some_and(|text| text.eq_ignore_ascii_case(wanted))
        };
        says(&payload["verification"]["status"], "verified")
            || says(&payload["match_type"], "exact")
            || self.is_identifier()
    }

    /// The DOI or arXiv number of the record, when the citation gives it.
    fn doi_of(&self, record: &Value) -> Option<String> {
        let doi = metadata_doi(record)?;
        let arxiv = doi.strip_prefix("10.48550/arxiv.");
        let id = arxiv.unwrap_or(&doi);
        self.lower
            .match_indices(id)
            .any(|(at, _)| {
                let before = self.lower[..at].chars().next_back();
                let after = self.lower[at + id.len()..].chars().next();
                !before.is_some_and(char::is_alphanumeric)
                    && (!after.is_some_and(char::is_alphanumeric)
                        || (arxiv.is_some() && after == Some('v')))
            })
            .then(|| id.to_string())
    }

    fn has_identifier_of(&self, record: &Value) -> bool {
        if self.doi_of(record).is_some() {
            return true;
        }
        let compact: String = self
            .lower
            .chars()
            .filter(|ch| *ch != '-' && !ch.is_whitespace())
            .collect();
        record["isbn"].as_str().is_some_and(|isbn| {
            let isbn = isbn.replace('-', "").to_lowercase();
            isbn.len() >= 10 && compact.contains(&isbn)
        })
    }

    fn explicit_doi_or_arxiv(&self) -> bool {
        let has_doi = self.lower.match_indices("10.").any(|(at, _)| {
            let before = self.lower[..at].chars().next_back();
            if before.is_some_and(char::is_alphanumeric) {
                return false;
            }
            let rest = &self.lower[at + 3..];
            let registrant_len = rest.bytes().take_while(u8::is_ascii_digit).count();
            registrant_len >= 4
                && rest.as_bytes().get(registrant_len) == Some(&b'/')
                && rest
                    .as_bytes()
                    .get(registrant_len + 1)
                    .is_some_and(|b| !b.is_ascii_whitespace())
        });
        if has_doi {
            return true;
        }
        self.lower.match_indices("arxiv:").any(|(at, _)| {
            let before = self.lower[..at].chars().next_back();
            if before.is_some_and(char::is_alphanumeric) {
                return false;
            }
            let rest = self.lower[at + 6..].trim_start();
            let prefix_len = rest.bytes().take_while(u8::is_ascii_digit).count();
            prefix_len == 4
                && rest.as_bytes().get(4) == Some(&b'.')
                && rest[5..].bytes().take_while(u8::is_ascii_digit).count() >= 4
        })
    }

    fn has_conflicting_identifier(&self, record: &Value) -> bool {
        self.explicit_doi_or_arxiv() && self.doi_of(record).is_none()
    }

    fn is_only_an_identifier_of(&self, record: &Value) -> bool {
        self.is_identifier()
            || self.doi_of(record).is_some_and(|id| {
                folded_words(&self.lower.replace(&id, " "))
                    .iter()
                    .all(|word| is_label(word))
            })
    }

    fn has(&self, word: &str) -> bool {
        self.stems.contains(stem(word))
    }

    fn has_name(&self, name: &str) -> bool {
        let key = name_key(name);
        self.words.iter().any(|word| {
            name_key(&word.text) == key
                && (word.capital || !self.capitals || !ORDINARY_WORDS.contains(&name))
        })
    }

    fn author(&self, record: &Value) -> Agreement {
        let Some(name) = first_author(record) else {
            return Agreement::Unknown;
        };
        if name.group {
            let (share, _) = self.share_of(&name.family);
            return if share >= 0.5 || self.has(&initials(&name.family)) {
                Agreement::Yes
            } else {
                Agreement::Unknown
            };
        }
        let parts = folded_words(&name.family);
        let Some(longest) = parts.iter().map(|part| part.chars().count()).max() else {
            return Agreement::Unknown;
        };
        let found = parts
            .iter()
            .filter(|part| {
                let length = part.chars().count();
                length == longest || (length > 3 && !STOPWORDS.contains(&part.as_str()))
            })
            .any(|part| self.has_name(part));
        // A script without spaces writes both names as one word.
        let joined = has_ideographs(&name.family)
            && folded_words(&format!("{}{}", name.family, name.given))
                .iter()
                .any(|whole| self.has(whole));
        if found || joined {
            Agreement::Yes
        } else {
            Agreement::No
        }
    }

    fn year(&self, record: &Value) -> Agreement {
        let Some(year) = record_year(record) else {
            return Agreement::Unknown;
        };
        if self.years.contains(&year) {
            Agreement::Yes
        } else if self.years.is_empty() || self.years.iter().any(|cited| cited.abs_diff(year) <= 1)
        {
            // An article can appear online in one year and in print in the next.
            Agreement::Unknown
        } else {
            Agreement::No
        }
    }

    /// Whether the first page is in the citation, and is a number that does
    /// not turn up there by chance.
    fn page(&self, record: &Value) -> bool {
        let Some(page) = folded_words(record["pages"].as_str().unwrap_or(""))
            .into_iter()
            .next()
        else {
            return false;
        };
        let is_year = page
            .parse::<i64>()
            .is_ok_and(|page| self.years.contains(&page));
        if is_year || !self.has(&page) {
            return false;
        }
        match page.bytes().filter(u8::is_ascii_digit).count() {
            0 | 1 => false,
            2 => record["volume"]
                .as_str()
                .is_some_and(|volume| folded_words(volume).iter().any(|word| self.has(word))),
            _ => true,
        }
    }

    /// The share of the words of `text` that the citation has, and their number.
    fn share_of(&self, text: &str) -> (f64, usize) {
        let mut words = folded_words(text);
        if words.iter().any(|word| is_telling(word)) {
            words.retain(|word| is_telling(word));
        }
        let stems: HashSet<&str> = words.iter().map(|word| stem(word)).collect();
        if stems.is_empty() {
            return (0.0, 0);
        }
        let found = stems
            .iter()
            .filter(|word| self.stems.contains(**word))
            .count();
        (
            found as f64 / stems.len() as f64,
            stems.iter().map(|word| word_count(word)).sum(),
        )
    }

    fn compare(&self, record: &Value) -> Comparison<'_> {
        let title = text_of(record, "title");
        // Citations drop the subtitle.
        let main_title = title
            .split_once(':')
            .map(|(main, _)| self.share_of(main))
            .filter(|(share, words)| *share >= 1.0 && *words >= 3);
        let (title_share, title_words) = main_title.unwrap_or_else(|| self.share_of(&title));

        let known = KnownWords::of(record, &title);
        let mut shared = 0;
        let mut foreign = Vec::new();
        let mut seen = HashSet::new();
        for word in self.words.iter().filter(|word| is_telling(&word.text)) {
            if !seen.insert(stem(&word.text)) {
                continue;
            }
            if known.in_title(&word.text) {
                shared += 1;
            } else if FURNITURE.contains(&word.text.as_str()) {
                continue;
            } else if known.elsewhere(&word.text) {
                shared += 1;
            } else if !word.text.bytes().any(|byte| byte.is_ascii_digit()) {
                foreign.push(word);
            }
        }
        Comparison {
            title: title_share,
            title_words,
            shared,
            foreign,
            author: self.author(record),
            year: self.year(record),
            page: self.page(record),
        }
    }

    fn names(&self, record: &Value) -> bool {
        self.has_identifier_of(record) || self.compare(record).is_the_work()
    }

    /// The record among `records` that the citation names, the closest one
    /// when it could be several, and the first of two equals.
    fn best<'a>(&self, records: &[&'a Value]) -> Option<&'a Value> {
        let mut best: Option<(&Value, f64)> = None;
        for record in records {
            let found = self.compare(record);
            let identified = self.has_identifier_of(record);
            if !identified && !found.is_the_work() {
                continue;
            }
            // Two records can carry one DOI, so the words still decide.
            let closeness = found.closeness() + if identified { 10.0 } else { 0.0 };
            if best.is_none_or(|(_, highest)| closeness > highest) {
                best = Some((record, closeness));
            }
        }
        best.map(|(record, _)| record)
    }
}

/// The words of a record.
struct KnownWords {
    title: HashSet<String>,
    other: HashSet<String>,
    venue: Vec<String>,
    venue_initials: Vec<String>,
}

impl KnownWords {
    fn of(record: &Value, title: &str) -> Self {
        let stems = |text: &str| -> Vec<String> {
            folded_words(text)
                .iter()
                .map(|word| stem(word).to_string())
                .collect()
        };
        let mut other: HashSet<String> = HashSet::new();
        for field in ["publisher", "institution", "doi"] {
            other.extend(stems(&text_of(record, field)));
        }
        for name in people(record, "authors").chain(people(record, "editors")) {
            other.extend(stems(&name.display));
            other.extend(stems(&name.family));
            other.extend(stems(&name.given));
            other.extend(stems(&format!("{}{}", name.family, name.given)));
            other.insert(initials(&name.given));
            if name.group {
                other.insert(initials(&name.family));
            }
        }
        let venues: Vec<String> = VENUE_FIELDS
            .iter()
            .map(|field| text_of(record, field))
            .filter(|venue| !venue.is_empty())
            .collect();
        Self {
            title: stems(title).into_iter().collect(),
            other,
            venue: venues.iter().flat_map(|venue| stems(venue)).collect(),
            venue_initials: venues.iter().map(|venue| initials(venue)).collect(),
        }
    }

    fn in_title(&self, word: &str) -> bool {
        self.title.contains(stem(word))
    }

    fn elsewhere(&self, word: &str) -> bool {
        let root = stem(word);
        self.other.contains(root)
            || self
                .venue
                .iter()
                .any(|part| part == root || abbreviates(root, part) || abbreviates(part, root))
            || self
                .venue_initials
                .iter()
                .any(|letters| letters.starts_with(word))
    }
}

struct Comparison<'a> {
    /// Share of the record's title that is in the citation.
    title: f64,
    title_words: usize,
    /// Words of the citation that are in the record.
    shared: usize,
    /// Words of the citation that are not.
    foreign: Vec<&'a Word>,
    author: Agreement,
    year: Agreement,
    page: bool,
}

impl Comparison<'_> {
    fn shared_part(&self) -> f64 {
        let words = self.shared + self.foreign.len();
        if words == 0 {
            0.0
        } else {
            self.shared as f64 / words as f64
        }
    }

    /// The title is the main evidence. Without most of it, the first author
    /// and the year have to agree and the citation may hold hardly a word
    /// that the record does not have.
    fn is_the_work(&self) -> bool {
        let known = self.shared_part();
        let dated = self.year == Agreement::Yes;
        let undisputed = self.year != Agreement::No;
        let has_title = self.title >= 0.8;
        let long_title = self.title_words >= TELLING_TITLE_WORDS;
        match self.author {
            Agreement::Yes => {
                let title = has_title && (long_title || dated || known >= 0.5);
                let place = self.page
                    || (self.shared >= 2
                        && (self.foreign.len() <= 1
                            || known >= 0.8
                            || (self.title >= 0.5 && known >= 0.66)));
                title || (dated && place) || (undisputed && self.title >= 0.4 && known >= 0.8)
            }
            Agreement::No => {
                (has_title && known >= 0.6 && (long_title || undisputed))
                    || (undisputed && self.title >= 0.5 && known >= 0.9)
            }
            Agreement::Unknown => {
                (has_title && known >= 0.6 && (long_title || undisputed))
                    || (undisputed && self.title >= 0.5 && known >= 0.5 && self.foreign.len() <= 2)
            }
        }
    }

    /// Orders the records a citation could name. The author comes first: two
    /// works can share a title. The year tells two versions of one apart.
    fn closeness(&self) -> f64 {
        let author = match self.author {
            Agreement::Yes => 1.0,
            _ => 0.0,
        };
        let year = match self.year {
            Agreement::Yes => 0.5,
            Agreement::Unknown => 0.0,
            Agreement::No => -0.5,
        };
        self.title + self.shared_part() + author + year
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn record(title: &str, authors: &[(&str, &str)], year: i64, journal: &str, doi: &str) -> Value {
        json!({
            "title": title,
            "authors": authors
                .iter()
                .map(|(family, given)| json!({"family": family, "given": given}))
                .collect::<Vec<_>>(),
            "date": {"year": year},
            "journal": journal,
            "doi": doi,
        })
    }

    fn vaswani() -> Value {
        record(
            "Attention Is All You Need",
            &[("Vaswani", "Ashish"), ("Shazeer", "Noam")],
            2017,
            "arXiv",
            "10.48550/arxiv.1706.03762",
        )
    }

    fn bishop() -> Value {
        record(
            "Attention Is All You Need",
            &[("Bishop", "J. Mark"), ("Seiberth", "Gabriel")],
            2017,
            "Driving Intelligence: The Green Book",
            "10.48550/arxiv.1706.03762",
        )
    }

    fn names(citation: &str, record: &Value) -> bool {
        Citation::read(citation).names(record)
    }

    #[test]
    fn an_invented_reference_names_none_of_the_records_the_service_offers() {
        let poetry = "Smith A, Jones B. The secret life of neural networks in modern poetry. Journal of Machine Learning Research 2021;45:1-20.";
        let turtles = "Garcia M, Lee K. Deep learning methods for protein structure prediction in extremophile turtles. Bioinformatics 2020;36:1234-1245.";
        let nameless = |title: &str, year: i64| json!({"title": title, "date": {"year": year}, "doi": "10.1000/nameless"});
        for (citation, offered) in [
            (
                poetry,
                record(
                    "William Petty and the Ambitions of Political Arithmetick",
                    &[("McCormick", "Ted")],
                    2009,
                    "",
                    "10.1093/acprof:oso/9780199547890.001.0001",
                ),
            ),
            (poetry, nameless("Neural Networks", 2021)),
            (
                poetry,
                nameless("Journal of Machine Learning Research", 2021),
            ),
            (
                poetry,
                record("Neural networks", &[("Smith", "Kate")], 1995, "", "10.1/s"),
            ),
            (
                turtles,
                record(
                    "Protein structure search to support the development of protein structure prediction methods",
                    &[("Ayoub", "Ronald"), ("Lee", "Yugyung")],
                    2020,
                    "bioRxiv",
                    "10.1101/2020.06.03.131821",
                ),
            ),
            (
                turtles,
                record(
                    "BIPSPI: a method for the prediction of partner-specific protein\u{2013}protein interfaces",
                    &[("Sanchez-Garcia", "Ruben")],
                    2019,
                    "Bioinformatics",
                    "10.1093/bioinformatics/bty647",
                ),
            ),
            (
                turtles,
                record(
                    "Predicting microbiomes through a deep latent space",
                    &[("García-Jiménez", "Beatriz")],
                    2021,
                    "Bioinformatics",
                    "10.1093/bioinformatics/btaa971",
                ),
            ),
            (turtles, nameless("Protein structure prediction", 2020)),
            (
                turtles,
                nameless("Deep learning methods for protein structure prediction", 2020),
            ),
            (
                "Garcia M, Lee K. Deep learning for turtles. Bioinformatics 2020;36:12-20.",
                record(
                    "Protein folding on a lattice",
                    &[("Garcia", "Maria")],
                    2020,
                    "Bioinformatics",
                    "10.1093/bioinformatics/x",
                ),
            ),
        ] {
            assert!(!names(citation, &offered), "{citation}\n{offered}");
        }
    }

    #[test]
    fn a_reference_names_its_record_in_the_forms_people_write_it() {
        let maiman = {
            let mut record = record(
                "Stimulated Optical Radiation in Ruby",
                &[("Maiman", "T. H.")],
                1960,
                "Nature",
                "10.1038/187493a0",
            );
            record["volume"] = json!("187");
            record["pages"] = json!("493-494");
            record
        };
        let kucsko = record(
            "Nanometre-scale thermometry in a living cell",
            &[("Kucsko", "G."), ("Maurer", "P. C.")],
            2013,
            "Nature",
            "10.1038/nature12373",
        );
        let goswami = record(
            "Efficient Implementation of Gaussian Process Regression Accelerated Saddle Point Searches",
            &[("Goswami", "Rohit")],
            2025,
            "Journal of Chemical Theory and Computation",
            "10.1021/acs.jctc.5c00866",
        );
        let einstein = {
            let mut record = record(
                "Zur Elektrodynamik bewegter Körper",
                &[("Einstein", "A.")],
                1905,
                "Annalen der Physik",
                "10.1002/andp.19053221004",
            );
            record["volume"] = json!("322");
            record["pages"] = json!("891-921");
            record
        };
        let watson = record(
            "Molecular Structure of Nucleic Acids: A Structure for Deoxyribose Nucleic Acid",
            &[("WATSON", "J. D."), ("CRICK", "F. H. C.")],
            1953,
            "Nature",
            "10.1038/171737a0",
        );
        let lecun = record(
            "Deep learning",
            &[
                ("LeCun", "Yann"),
                ("Bengio", "Yoshua"),
                ("Hinton", "Geoffrey"),
            ],
            2015,
            "Nature",
            "10.1038/nature14539",
        );
        let muller = record(
            "Self-interstitial atoms in a copper lattice",
            &[("Müller", "K.")],
            1988,
            "Zeitschrift für Physik",
            "10.1007/bf01312881",
        );
        let pnas = record(
            "Quantum chemistry structures and properties of 134 kilo molecules",
            &[("Ramakrishnan", "Raghunathan")],
            2014,
            "Proceedings of the National Academy of Sciences of the United States of America",
            "10.1073/pnas.1",
        );
        for (citation, meant) in [
            ("Maiman 1960 Nature 187 493", &maiman),
            ("Maiman 1960 ruby", &maiman),
            ("maiman, ruby laser, optical radiation 1960", &maiman),
            (
                "Kucsko et al. Nanoscale thermometry in living cells. Nature 500, 54 (2013)",
                &kucsko,
            ),
            ("Goswami JCTC 2025", &goswami),
            (
                "Einstein A. On the electrodynamics of moving bodies. Annalen der Physik 1905;17:891",
                &einstein,
            ),
            (
                "Watson JD, Crick FHC. Molecular structure of nucleic acids. Nature. 1953;171(4356):737-738.",
                &watson,
            ),
            (
                "LeCun, Y., Bengio, Y., & Hinton, G. (2015). Deep learning. Nature, 521(7553), 436-444.",
                &lecun,
            ),
            ("Attention is all you need", &vaswani()),
            ("Attention is all you need. NeurIPS 2017", &vaswani()),
            (
                "Vaswani et al., Attention is all you need, arXiv:1706.03762",
                &vaswani(),
            ),
            (
                "K. Mueller, Self-interstitial atoms in a copper lattice, Z. Phys. (1988)",
                &muller,
            ),
            (
                r#"M{\"u}ller, Self-interstitial atoms in copper, 1988"#,
                &muller,
            ),
            ("Ramakrishnan Proc. Natl. Acad. Sci. 2014", &pnas),
            ("Ramakrishnan PNAS 2014", &pnas),
        ] {
            assert!(names(citation, meant), "{citation}\n{meant}");
        }
    }

    #[test]
    fn a_family_name_and_a_year_alone_identify_no_work() {
        let one_of_many = record(
            "Plant growth under blue light",
            &[("Smith", "Ann")],
            2020,
            "Botany",
            "10.1/smith",
        );
        assert!(!names("Smith 2020", &one_of_many));
        assert!(!names("Smith 2020 quantum dots", &one_of_many));
        assert!(names("Smith 2020 plant growth", &one_of_many));
    }

    #[test]
    fn a_title_in_a_script_without_spaces_is_compared_as_a_title() {
        let book = json!({
            "title": "量子コンピュータの基礎",
            "authors": [{"family": "山田", "given": "太郎"}],
            "date": {"year": 2020},
            "journal": "日本物理学会誌",
        });
        assert!(names(
            "山田太郎「量子コンピュータの基礎」日本物理学会誌 (2020)",
            &book
        ));
        assert!(!names(
            "佐藤花子「亀の移動生態」日本物理学会誌 (2020)",
            &book
        ));
    }

    #[test]
    fn a_verified_answer_by_another_author_loses_to_the_cited_one() {
        let citation = "Vaswani et al. Attention is all you need. NeurIPS 2017";
        let payload = json!({
            "match_type": "exact",
            "verification": {"status": "verified", "confidence": 1.0},
            "paper": bishop(),
            "candidates": [{"score": 10000.0, "metadata": bishop()}],
        });
        let ranking = [json!({"score": 10000.0, "metadata": vaswani()})];
        assert_eq!(
            choose(citation, &payload, &ranking),
            TextMatch::Named(vaswani())
        );
        // The DOI alone does not say which of its two records is meant.
        assert_eq!(
            choose(
                "Vaswani et al. Attention is all you need. arXiv:1706.03762",
                &payload,
                &ranking
            ),
            TextMatch::Named(vaswani())
        );
        // Without the cited record the service's answer stays, with a word
        // about what does not fit.
        assert_eq!(choose(citation, &payload, &[]), TextMatch::Named(bishop()));
        assert_eq!(
            doubt(citation, &bishop()).as_deref(),
            Some("matched Attention Is All You Need (Bishop, 2017) doi:10.48550/arxiv.1706.03762: its first author, Bishop, is not in the citation")
        );
        assert_eq!(doubt(citation, &vaswani()), None);
        assert_eq!(
            doubt("https://doi.org/10.48550/arXiv.1706.03762", &bishop()),
            None
        );
    }

    #[test]
    fn a_verified_answer_needs_no_words_in_common() {
        let answer = json!({"title": "EVOLUTION IN MENDELIAN POPULATIONS", "doi": "10.1093/genetics/16.2.97"});
        let payload =
            json!({"verification": {"status": "verified"}, "candidates": [{"metadata": answer}]});
        assert_eq!(
            choose("Wright 1931 genetics shifting balance", &payload, &[]),
            TextMatch::Named(answer)
        );
    }

    #[test]
    fn an_isbn_takes_the_answer_of_the_service() {
        let book = record(
            "Domain-driven Design",
            &[("Evans", "Eric")],
            2004,
            "",
            "10.1/ddd",
        );
        let payload = json!({"match_type": "identifier", "paper": book});
        for isbn in ["978-0-321-12521-7", "ISBN 0321125215"] {
            assert_eq!(
                choose(isbn, &payload, &[]),
                TextMatch::Named(book.clone()),
                "{isbn}"
            );
            assert_eq!(doubt(isbn, &book), None, "{isbn}");
        }
    }

    #[test]
    fn the_year_of_the_citation_picks_the_version() {
        let version = |year: i64, doi: &str| {
            record(
                "Fast crystallisation of sheared colloidal suspensions",
                &[("Smith", "Jo")],
                year,
                "",
                doi,
            )
        };
        let ranking = [
            json!({"score": 90.0, "metadata": version(2017, "10.1/preprint")}),
            json!({"score": 88.0, "metadata": version(2018, "10.1/article")}),
        ];
        let chosen = choose(
            "Fast crystallisation of sheared colloidal suspensions smith 2018",
            &Value::Null,
            &ranking,
        );
        assert_eq!(chosen, TextMatch::Named(version(2018, "10.1/article")));
    }

    #[test]
    fn a_live_answer_the_local_ranking_lacks_is_still_compared() {
        let live = record(
            "Readable names for crystal defects",
            &[("Okafor", "Ngozi")],
            2026,
            "Acta Materialia",
            "10.1/live",
        );
        let other = record("Crystal", &[("Berg", "A.")], 1990, "", "10.1/other");
        let payload = json!({"verification": {"status": "ambiguous"}, "paper": live});
        let ranking = [json!({"score": 12.0, "metadata": other})];
        assert_eq!(
            choose(
                "Okafor N. Readable names for crystal defects. Acta Mater. 2026",
                &payload,
                &ranking
            ),
            TextMatch::Closest(live)
        );
    }

    #[test]
    fn ambiguous_service_decision_is_never_promoted_even_when_title_matches() {
        let cases = [
            (
                "Evaluating Reasoning Under Shifting Distributions",
                record(
                    "Evaluating Reasoning Under Shifting Distributions in Benchmarks",
                    &[("Chen", "Lin")],
                    2024,
                    "EMNLP",
                    "10.18653/v1/2024.emnlp-main.840",
                ),
            ),
            (
                "Citation Graph Extraction for Scholarly Documents",
                record(
                    "Citation Graph Extraction for Scholarly Documents",
                    &[("Patel", "R.")],
                    2021,
                    "JCDL",
                    "10.1109/jcdl52503.2021.00029",
                ),
            ),
            (
                "Open Benchmarks for Scientific Literature Synthesis",
                record(
                    "Open Benchmarks for Scientific Literature Synthesis",
                    &[("Keller", "M.")],
                    2020,
                    "Zenodo",
                    "10.5281/zenodo.4242134",
                ),
            ),
            (
                "Exact Title Matching Intended Preprint",
                record(
                    "Exact Title Matching Intended Preprint",
                    &[("Singh", "A.")],
                    2023,
                    "arXiv",
                    "10.48550/arXiv.2310.04678",
                ),
            ),
        ];
        for (title, candidate) in cases {
            let payload = json!({
                "query_type": "text",
                "match_type": "candidate_list",
                "verification": {"status": "ambiguous", "confidence": 0.630},
                "candidates": [{"score": 0.630, "metadata": candidate}],
            });
            assert_eq!(
                choose(title, &payload, &[]),
                TextMatch::Closest(candidate.clone())
            );
            assert_eq!(taken_answer(title, &payload), None);
        }
    }

    #[test]
    fn unrecognized_decision_field_disagreement_and_conflicting_doi_refuse_acceptance() {
        let candidate = record(
            "Adaptive Sampling for Molecular Dynamics",
            &[("Garcia", "M.")],
            2021,
            "JCP",
            "10.1109/bibm52615.2021.9669779",
        );
        let unknown_status = json!({
            "match_type": "candidate_list",
            "verification": {"status": "needs_review"},
            "paper": candidate,
        });
        assert_eq!(
            choose(
                "Adaptive Sampling for Molecular Dynamics",
                &unknown_status,
                &[]
            ),
            TextMatch::Closest(candidate.clone())
        );
        assert_eq!(
            taken_answer("Adaptive Sampling for Molecular Dynamics", &unknown_status),
            None
        );

        let disagreed = json!({
            "match_type": "exact",
            "verification": {"status": "verified", "confidence": 0.91},
            "paper": candidate,
            "field_validation": [
                {"field": "author", "outcome": "disagree"},
                {"field": "year", "outcome": "disagree"}
            ],
        });
        assert_eq!(
            choose("Adaptive Sampling for Molecular Dynamics", &disagreed, &[]),
            TextMatch::Closest(candidate.clone())
        );
        assert_eq!(
            taken_answer("Adaptive Sampling for Molecular Dynamics", &disagreed),
            None
        );

        let verified = json!({
            "match_type": "exact",
            "verification": {"status": "verified", "confidence": 1.0},
            "paper": candidate,
        });
        assert_eq!(
            choose(
                "Adaptive Sampling for Molecular Dynamics 10.48550/arxiv.2612.23488",
                &verified,
                &[]
            ),
            TextMatch::Closest(candidate.clone())
        );
        assert_eq!(
            taken_answer(
                "Adaptive Sampling for Molecular Dynamics 10.48550/arxiv.2612.23488",
                &verified
            ),
            None
        );
    }

    #[test]
    fn a_citation_without_a_match_is_told_the_closest_record() {
        let petty = record(
            "William Petty\nand the Ambitions of <i>Political</i> Arithmetick",
            &[("McCormick", "Ted")],
            2009,
            "",
            "10.1093/petty",
        );
        let citation =
            "Smith A, Jones B. The secret life of neural\nnetworks in modern poetry. 2021";
        let TextMatch::Closest(closest) = choose(
            citation,
            &Value::Null,
            &[json!({"score": 179.0, "metadata": petty})],
        ) else {
            panic!("an unrelated record was taken");
        };
        assert_eq!(
            not_named(citation, &closest),
            "No confident match for: Smith A, Jones B. The secret life of neural networks in mode. \
             Closest record: William Petty and the Ambitions of Political Arithmetick (McCormick, 2009) doi:10.1093/petty. \
             If that is the work, pass its DOI."
        );
        assert_eq!(choose(citation, &Value::Null, &[]), TextMatch::Missing);
    }

    #[test]
    fn a_record_that_was_taken_says_what_the_citation_puts_differently() {
        let record = record(
            "Deep learning for protein structure prediction",
            &[("Lee", "Kim")],
            2012,
            "Bioinformatics",
            "10.1/lee",
        );
        assert_eq!(
            doubt(
                "Lee K. Deep learning for protein structure prediction in extremophile turtles. Bioinformatics 2020",
                &record
            )
            .as_deref(),
            Some("matched Deep learning for protein structure prediction (Lee, 2012) doi:10.1/lee: it is from 2012; it says nothing of \"extremophile turtles\"")
        );
        assert_eq!(doubt("10.1/lee", &record), None);
        assert_eq!(
            doubt("Deep learning for protein structure prediction", &record),
            None
        );
    }

    #[test]
    fn numbers_of_a_doi_or_an_arxiv_id_are_no_years() {
        assert_eq!(years("arXiv:1706.03762 (2017)"), [2017]);
        assert_eq!(years("doi 10.1905/abc, 1905;17:891"), [1905]);
        assert_eq!(years("12345 678 3000 1999a"), [1999]);
    }
}
