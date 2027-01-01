//! Publication BibTeX rendered in this process.
//!
//! The OokCite API's `/export.bib` drops book titles, mis-types records, and
//! reprints a DOI as a URL. Export builds the `.bib` here from Crossref or
//! DataCite fields, then from any caller override stored on the entry.

use std::collections::HashSet;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BibOptions {
    /// `true` writes `@misc` plus `howpublished` instead of `@software`.
    pub software_as_misc: bool,
    /// Where an article number goes.
    pub eid_as: EidPlacement,
    /// Fill empty fields of an imported source entry from the provider.
    /// A field the source already has is left as written. Default off.
    pub enrich: bool,
}

/// elsarticle-num and other classic styles never print `eid`, so an article
/// with only an article number would show no locator at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum EidPlacement {
    /// Emit `eid`.
    #[default]
    Eid,
    /// Emit the article number as `pages` when the record has no page range.
    Pages,
    /// Emit the article number in `note` when the record has no page range.
    Note,
}

impl EidPlacement {
    pub fn parse(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "pages" | "page" => Self::Pages,
            "note" => Self::Note,
            _ => Self::Eid,
        }
    }

    /// The field that carries an article number. Any other field is unchanged.
    fn place(self, (name, value): (String, String)) -> (String, String) {
        match self {
            Self::Pages if name == "eid" => ("pages".into(), value),
            Self::Note if name == "eid" => ("note".into(), format!("Article {value}")),
            _ => (name, value),
        }
    }
}

impl BibOptions {
    pub fn from_software_entry(value: &str) -> Self {
        let misc = matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "misc" | "howpublished"
        );
        Self {
            software_as_misc: misc,
            ..Self::default()
        }
    }

    pub fn from_args(software_entry: &str, eid_as: &str) -> Self {
        Self {
            eid_as: EidPlacement::parse(eid_as),
            ..Self::from_software_entry(software_entry)
        }
    }
}

/// Which kind of Zenodo record a software entry is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ZenodoRecord {
    /// A concept DOI that resolves to every version.
    Concept,
    /// One version of a concept.
    Version,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Person {
    family: String,
    given: String,
    prefix: String,
    suffix: String,
    literal: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Work {
    source_type: String,
    entry_override: Option<String>,
    title: String,
    authors: Vec<Person>,
    editors: Vec<Person>,
    /// The record names editors and no author, and `authors` repeats them.
    edited: bool,
    year: Option<i32>,
    journal: Option<String>,
    booktitle: Option<String>,
    chapter: Option<String>,
    volume: Option<String>,
    issue: Option<String>,
    report_number: Option<String>,
    pages: Option<String>,
    eid: Option<String>,
    publisher: Option<String>,
    institution: Option<String>,
    doi: String,
    url: Option<String>,
    /// Caller `eprint`, kept verbatim. Not a provider column.
    eprint: Option<String>,
    version: Option<String>,
    note: Option<String>,
    howpublished: Option<String>,
    citation_key: Option<String>,
    zenodo: Option<ZenodoRecord>,
    note_locked: bool,
    howpublished_locked: bool,
    /// Caller-set field names. Their values are written as stored.
    caller_fields: HashSet<String>,
    /// Locked string fields this renderer does not have a column for.
    extra: Vec<(String, String)>,
}

impl Work {
    fn empty() -> Self {
        Self {
            source_type: String::new(),
            entry_override: None,
            title: String::new(),
            authors: Vec::new(),
            editors: Vec::new(),
            edited: false,
            year: None,
            journal: None,
            booktitle: None,
            chapter: None,
            volume: None,
            issue: None,
            report_number: None,
            pages: None,
            eid: None,
            publisher: None,
            institution: None,
            doi: String::new(),
            url: None,
            eprint: None,
            version: None,
            note: None,
            howpublished: None,
            citation_key: None,
            zenodo: None,
            note_locked: false,
            howpublished_locked: false,
            caller_fields: HashSet::new(),
            extra: Vec::new(),
        }
    }
}

pub fn render_stored_entries(
    entries: &[Value],
) -> Result<String, crate::bib_source::CitationKeyExhausted> {
    let pairs: Vec<(Value, Option<Value>)> =
        entries.iter().cloned().map(|entry| (entry, None)).collect();
    render_pairs(&pairs, &BibOptions::default())
}

/// One RIS record from the publisher-merged metadata already in hand.
///
/// Uses a small, well-known subset of RIS tags: TY (type), TI (title),
/// AU (author, Family, Given), PY (year), JO (journal / container),
/// VL (volume), IS (issue), SP/EP (page range), DO (doi), UR (url),
/// PB (publisher), AB (abstract). `ER  -` closes the record, as RIS
/// requires. A reader (Zotero, EndNote, Papers) parses a single record
/// from this text as it would from an export file.
pub fn render_single_ris(doi: &str, meta: &Value) -> String {
    let mut out = String::new();
    let ris_type = ris_type_tag(meta);
    push_ris_tag(&mut out, "TY", ris_type);
    if let Some(title) = text(meta, "title") {
        push_ris_tag(&mut out, "TI", &title);
    }
    for author in people_under(meta, ["authors", "author"]) {
        push_ris_tag(&mut out, "AU", &ris_name(&author));
    }
    if let Some(year) = stored_year(meta) {
        push_ris_tag(&mut out, "PY", &year.to_string());
    }
    if let Some(journal) = text(meta, "journal") {
        push_ris_tag(&mut out, "JO", &journal);
    } else if let Some(booktitle) = text(meta, "booktitle") {
        push_ris_tag(&mut out, "T2", &booktitle);
    }
    if let Some(volume) = text(meta, "volume") {
        push_ris_tag(&mut out, "VL", &volume);
    }
    if let Some(issue) = text(meta, "issue") {
        push_ris_tag(&mut out, "IS", &issue);
    }
    if let Some(pages) = text(meta, "pages") {
        let (start, end) = split_page_range(&pages);
        push_ris_tag(&mut out, "SP", &start);
        if let Some(end) = end {
            push_ris_tag(&mut out, "EP", &end);
        }
    }
    if let Some(publisher) = text(meta, "publisher") {
        push_ris_tag(&mut out, "PB", &publisher);
    }
    let printed_doi = text(meta, "doi").unwrap_or_else(|| doi.to_string());
    push_ris_tag(&mut out, "DO", &bare_doi(&printed_doi));
    if let Some(url) = text(meta, "url") {
        push_ris_tag(&mut out, "UR", &url);
    }
    if let Some(abstract_text) = text(meta, "abstract") {
        push_ris_tag(&mut out, "AB", &abstract_text);
    }
    out.push_str("ER  - \n");
    out
}

/// `Last, First, Suffix`, with a particle in front of the last name.
fn ris_name(person: &Person) -> String {
    let mut name = person.family.clone();
    if !person.prefix.is_empty() {
        name = format!("{} {name}", person.prefix);
    }
    if !person.given.is_empty() || !person.suffix.is_empty() {
        name.push_str(", ");
        name.push_str(&person.given);
    }
    if !person.suffix.is_empty() {
        name.push_str(", ");
        name.push_str(&person.suffix);
    }
    name
}

fn ris_type_tag(meta: &Value) -> &'static str {
    let entry = stored_type(meta).to_ascii_lowercase();
    match entry.as_str() {
        "" => "GEN",
        "preprint" | "posted-content" => "UNPD",
        "standard" => "STAND",
        "dataset" => "DATA",
        "webpage" | "online" => "ELEC",
        other => match map_type(other, false) {
            "article" => "JOUR",
            "inproceedings" => "CPAPER",
            "proceedings" => "CONF",
            "book" => "BOOK",
            "incollection" | "inbook" => "CHAP",
            "techreport" => "RPRT",
            "phdthesis" | "mastersthesis" => "THES",
            "software" => "COMP",
            "unpublished" => "UNPD",
            "patent" => "PAT",
            _ => "GEN",
        },
    }
}

/// The entry type of a record. The server writes a type that it does not know
/// as `{"Other": name}`.
fn stored_type(meta: &Value) -> String {
    text(meta, "entry_type")
        .or_else(|| text(meta.get("entry_type")?, "Other"))
        .unwrap_or_default()
}

fn push_ris_tag(out: &mut String, tag: &str, value: &str) {
    for line in value.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        out.push_str(&format!("{tag}  - {line}\n"));
    }
}

fn split_page_range(pages: &str) -> (String, Option<String>) {
    let separators = ['-', '\u{2013}', '\u{2014}', '/'];
    let normalised = pages.replace("--", "-");
    for sep in separators {
        if let Some((start, end)) = normalised.split_once(sep) {
            let start = start.trim();
            let end = end.trim();
            if !start.is_empty() && !end.is_empty() {
                return (start.to_string(), Some(end.to_string()));
            }
        }
    }
    (normalised.trim().to_string(), None)
}

pub fn render_pairs(
    pairs: &[(Value, Option<Value>)],
    options: &BibOptions,
) -> Result<String, crate::bib_source::CitationKeyExhausted> {
    let mut used = HashSet::new();
    let mut out = String::new();
    let mut works = Vec::new();
    for (stored, provider) in pairs {
        if let Some(mut source) = crate::bib_source::source_from_meta(stored) {
            flush_works(&mut works, options, &mut used, &mut out)?;
            separate_entries(&mut out);
            // The import snapshot is the first copy. A version on the
            // current record is the release export should print.
            overlay_record_on_source(&mut source, stored);
            if options.enrich {
                if let Some(provider) = provider {
                    // Every known DOI has to name the provider record: the
                    // source `doi`, a DOI written in the source `url`, the DOI
                    // stored on the current metadata, and a DOI resolver URL
                    // in `metadata.url`. One disagreement keeps the import
                    // unchanged.
                    if !item_has_a_different_doi(&source, stored, provider) {
                        let locked = user_fields(stored);
                        let open = |(name, _): &(String, String)| !clear_blocks(&locked, name);
                        let additions = additions_from_provider(provider, &source)
                            .into_iter()
                            .filter(open)
                            .map(|field| options.eid_as.place(field))
                            .filter(open)
                            .collect::<Vec<_>>();
                        crate::bib_source::fill_empty(&mut source, &additions);
                    }
                }
            }
            out.push_str(&crate::bib_source::render_entry(&source, &mut used)?);
            continue;
        }
        works.push(assemble(stored, provider.as_ref()));
    }
    flush_works(&mut works, options, &mut used, &mut out)?;
    Ok(out)
}

fn separate_entries(out: &mut String) {
    if !out.is_empty() && !out.ends_with("\n\n") {
        out.push('\n');
    }
}

fn flush_works(
    works: &mut Vec<Work>,
    options: &BibOptions,
    used: &mut HashSet<String>,
    out: &mut String,
) -> Result<(), crate::bib_source::CitationKeyExhausted> {
    if works.is_empty() {
        return Ok(());
    }
    separate_entries(out);
    for work in works.drain(..) {
        out.push_str(&render_work_entry(&work, options, used)?);
        out.push('\n');
    }
    Ok(())
}

/// Stored metadata with empty fields filled from the provider.
/// A present title or author list is kept, the same rule as
/// [`merge_corpus_first`].
pub fn merge_provider_metadata(stored: &Value, provider: &Value) -> Value {
    merge_corpus_first(stored, provider)
}

/// Corpus fields win. A provider value is copied only into a field the
/// corpus left empty, so a disagreeing title or author list cannot
/// replace the OokCite row on a hit. Bibliography export uses this too.
pub fn merge_corpus_first(stored: &Value, provider: &Value) -> Value {
    project_assembled(stored, assemble(stored, Some(provider)))
}

fn project_assembled(stored: &Value, work: Work) -> Value {
    let mut meta = stored.as_object().cloned().unwrap_or_default();
    let put = |meta: &mut serde_json::Map<String, Value>, key: &str, value: Option<String>| {
        if let Some(value) = value.filter(|text| !text.is_empty()) {
            meta.insert(key.to_string(), Value::String(value));
        }
    };
    if !work.title.is_empty() {
        meta.insert("title".into(), Value::String(work.title));
    }
    if !work.authors.is_empty() {
        let authors = work.authors.iter().map(person_json).collect();
        meta.insert("authors".into(), Value::Array(authors));
    }
    let entry_type = work
        .entry_override
        .clone()
        .filter(|value| !value.is_empty())
        .unwrap_or(work.source_type);
    if !entry_type.is_empty() {
        meta.insert("entry_type".into(), Value::String(entry_type));
    }
    put(&mut meta, "journal", work.journal);
    put(&mut meta, "booktitle", work.booktitle);
    put(&mut meta, "chapter", work.chapter);
    put(&mut meta, "volume", work.volume);
    put(&mut meta, "issue", work.issue);
    put(&mut meta, "pages", work.pages);
    put(&mut meta, "eid", work.eid);
    put(&mut meta, "publisher", work.publisher);
    put(&mut meta, "institution", work.institution);
    put(&mut meta, "number", work.report_number);
    put(&mut meta, "version", work.version);
    put(&mut meta, "note", work.note);
    put(&mut meta, "howpublished", work.howpublished);
    put(&mut meta, "url", work.url);
    if !work.doi.is_empty() {
        meta.insert("doi".into(), Value::String(work.doi));
    }
    if let Some(year) = work.year {
        let mut date = meta
            .get("date")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();
        date.insert("year".into(), serde_json::json!(year));
        meta.insert("date".into(), Value::Object(date));
    }
    Value::Object(meta)
}

fn person_json(person: &Person) -> Value {
    if person.literal {
        return serde_json::json!({ "family": person.family, "literal": true });
    }
    let mut out = serde_json::Map::new();
    for (name, value) in [
        ("family", &person.family),
        ("given", &person.given),
        ("prefix", &person.prefix),
        ("suffix", &person.suffix),
    ] {
        if !value.is_empty() {
            out.insert(name.into(), Value::String(value.clone()));
        }
    }
    Value::Object(out)
}

/// One collection entry plus an optional provider payload
/// (`{"crossref": ..., "datacite": ..., "zenodo": ...}`).
/// A present OokCite title and byline stay. Empty fields still take the
/// provider value. Export and corpus hits share this merge.
fn assemble(stored: &Value, provider: Option<&Value>) -> Work {
    let stored_work = work_from_stored(stored);
    let Some(record) = provider else {
        return stored_work;
    };
    let Some(mut work) = work_from_provider_record(record) else {
        return stored_work;
    };
    // A provider for a different DOI is a different work. Filling one
    // record from the other mixes two papers into a single entry. A record
    // without a DOI field can still name one in its address.
    let named = text(stored, "doi").or_else(|| text(stored, "url"));
    if named.is_some_and(|named| distinct_dois(&named, &work.doi)) {
        return stored_work;
    }
    let locked = user_fields(stored);
    // A present title stays, including on bibliography export. An empty
    // title still takes the provider title later in this function.
    if locked.contains("title") || !stored_work.title.is_empty() {
        work.title = stored_work.title.clone();
    }
    // A longer provider list must not replace stored people, and a list the
    // caller cleared stays empty.
    let is_locked = |names: [&str; 2]| names.iter().any(|name| locked.contains(*name));
    if is_locked(["editor", "editors"]) || !stored_work.editors.is_empty() {
        work.editors.clone_from(&stored_work.editors);
        if work.edited && !stored_work.editors.is_empty() {
            work.authors.clone_from(&stored_work.editors);
        }
    }
    if is_locked(["authors", "author"]) || !stored_work.authors.is_empty() {
        work.authors.clone_from(&stored_work.authors);
        work.edited = false;
    }
    if locked.contains("entry_type") {
        work.entry_override = stored_work
            .entry_override
            .clone()
            .or(Some(stored_work.source_type.clone()));
    }
    if stored_work.citation_key.is_some() {
        work.citation_key = stored_work.citation_key.clone();
    }
    copy_locked(&mut work, &stored_work, &locked);
    work.caller_fields.clone_from(&locked);
    work.extra.clone_from(&stored_work.extra);
    if stored_work.eprint.is_some() {
        work.eprint.clone_from(&stored_work.eprint);
    }
    if work.doi.is_empty() {
        work.doi = stored_work.doi;
    }
    if work.year.is_none() {
        work.year = stored_work.year;
    }
    if work.title.is_empty() {
        work.title = stored_work.title;
    }
    work
}

fn copy_locked(work: &mut Work, stored: &Work, locked: &HashSet<String>) {
    // A value on the current record wins. A lock still applies when the
    // record has no value, which is how a cleared field stays cleared.
    // `url` is the exception: a stored DOI URL must not hide a provider
    // landing page, so it wins only when it is locked or is not the DOI.
    let take = |locked_field: bool, current: &mut Option<String>, replacement: &Option<String>| {
        let replacement = replacement.clone().filter(|value| !value.trim().is_empty());
        if locked_field || replacement.is_some() {
            *current = replacement;
        }
    };
    take(
        locked.contains("journal"),
        &mut work.journal,
        &stored.journal,
    );
    take(
        locked.contains("booktitle"),
        &mut work.booktitle,
        &stored.booktitle,
    );
    take(
        locked.contains("chapter"),
        &mut work.chapter,
        &stored.chapter,
    );
    take(locked.contains("volume"), &mut work.volume, &stored.volume);
    take(locked.contains("issue"), &mut work.issue, &stored.issue);
    take(locked.contains("pages"), &mut work.pages, &stored.pages);
    take(locked.contains("eid"), &mut work.eid, &stored.eid);
    take(
        locked.contains("publisher"),
        &mut work.publisher,
        &stored.publisher,
    );
    take(
        locked.contains("institution"),
        &mut work.institution,
        &stored.institution,
    );
    if locked.contains("doi") || !stored.doi.is_empty() {
        work.doi = stored.doi.clone();
    }
    let stored_url = stored.url.clone().filter(|value| !value.trim().is_empty());
    if locked.contains("url") {
        work.url = stored_url;
    } else if let Some(url) = stored_url.filter(|url| !url_repeats_doi(url, &stored.doi)) {
        work.url = Some(url);
    }
    take(
        locked.contains("version"),
        &mut work.version,
        &stored.version,
    );
    take(locked.contains("note"), &mut work.note, &stored.note);
    take(
        locked.contains("howpublished"),
        &mut work.howpublished,
        &stored.howpublished,
    );
    work.note_locked = locked.contains("note");
    work.howpublished_locked = locked.contains("howpublished");
    work.caller_fields.clone_from(locked);
    work.extra.clone_from(&stored.extra);
    take(
        locked.contains("number"),
        &mut work.report_number,
        &stored.report_number,
    );
    if locked.contains("year") || stored.year.is_some() {
        work.year = stored.year;
    }
}

/// Copy a user-edited `version` onto the imported snapshot.
///
/// `apply` lists `version` in `user_fields` when the snapshot has that field
/// or a later edit set it. A resolver version on a record the source never
/// locked is not a user edit, and a missing record version must not delete
/// the one the source already has.
fn overlay_record_on_source(source: &mut crate::bib_source::BibSource, meta: &Value) {
    if !user_fields(meta).contains("version") {
        return;
    }
    if let Some(version) = text(meta, "version") {
        source.set_field("version", version);
    }
}

fn extra_locked(meta: &Value, locked: &HashSet<String>) -> Vec<(String, String)> {
    const RENDERED: &[&str] = &[
        "title",
        "authors",
        "author",
        "editor",
        "editors",
        "journal",
        "booktitle",
        "chapter",
        "volume",
        "issue",
        "pages",
        "eid",
        "publisher",
        "institution",
        "doi",
        "url",
        "eprint",
        "version",
        "note",
        "howpublished",
        "number",
        "citation_key",
        "cite_key",
        "entry_type",
        "year",
        "date",
        "user_fields",
        "bib_source",
    ];
    let Some(obj) = meta.as_object() else {
        return Vec::new();
    };
    let mut names: Vec<&String> = obj
        .keys()
        .filter(|name| locked.contains(name.as_str()))
        .collect();
    names.sort();
    let mut extra = Vec::new();
    for name in names {
        if !crate::bib_source::is_field_name(name)
            || RENDERED
                .iter()
                .any(|owned| name.eq_ignore_ascii_case(owned))
        {
            continue;
        }
        if let Some(value) = obj.get(name).and_then(Value::as_str) {
            let value = value.trim();
            if !value.is_empty() {
                extra.push((name.to_ascii_lowercase(), value.to_string()));
            }
        }
    }
    extra
}

/// Provider values that may fill a field the imported source left empty.
///
/// The entry type of the source decides which of them it can take. A book has
/// an author or an editor, a part of a volume has the editors of the volume
/// too, and an article number goes only where there are no pages.
fn additions_from_provider(
    record: &Value,
    source: &crate::bib_source::BibSource,
) -> Vec<(String, String)> {
    let Some(work) = work_from_provider_record(record) else {
        return Vec::new();
    };
    let kind = source.entry_type.trim().to_ascii_lowercase();
    let part = matches!(
        kind.as_str(),
        "incollection" | "inproceedings" | "conference"
    );
    let volume = matches!(
        kind.as_str(),
        "book" | "inbook" | "proceedings" | "collection"
    );
    let has = |name: &str| {
        source
            .field(name)
            .is_some_and(|value| !value.trim().is_empty())
    };
    let mut out = Vec::new();
    let mut push = |name: &str, value: Option<String>| {
        let value = value.unwrap_or_default();
        let value = plain_value(name, crate::bib_source::text_value(value.trim()));
        if !value.is_empty() {
            out.push((name.to_string(), value));
        }
    };
    let text = |value: &Option<String>| {
        let value = value.as_deref()?;
        Some(escape_bib_text(&clean_text(value)))
    };

    push("title", Some(display_title(&work.title)));
    // Without an author, `authors` repeats the editors.
    let only_editors = work.edited && (part || volume);
    let taken = |other: &str| volume && has(other);
    if !only_editors && !taken("editor") {
        push("author", format_people(&work.authors));
    }
    let of_the_volume = part && work.editors != work.authors;
    if of_the_volume || (only_editors && !taken("author")) {
        push("editor", format_people(&work.editors));
    }
    push("year", work.year.map(|year| year.to_string()));
    push("journal", text(&work.journal));
    push("booktitle", work.booktitle.as_deref().map(display_title));
    if matches!(kind.as_str(), "incollection" | "inbook") {
        push("chapter", work.chapter.clone());
    }
    push("volume", work.volume.clone());
    push("number", work.report_number.clone().or(work.issue.clone()));
    let is_eid = |pages: &str| source.field("eid").map(str::trim) == Some(pages.trim());
    match work.pages.as_deref() {
        Some(pages) if !is_eid(pages) => push("pages", Some(normalize_pages(pages))),
        None if !has("pages") && !has("eid") => push("eid", work.eid.clone()),
        _ => {}
    }
    push("publisher", text(&work.publisher));
    if map_type(&kind, false) == "techreport" {
        push("institution", text(&work.institution));
    }
    push("version", work.version.clone());
    push("doi", Some(work.doi.clone()));
    let url = work.url.filter(|url| !url_repeats_doi(url, &work.doi));
    push("url", url);
    out
}

/// A cleared field is listed in `user_fields` and absent from the source.
/// Enrichment must not put the resolver value back.
fn clear_blocks(locked: &HashSet<String>, field: &str) -> bool {
    let names: &[&str] = match field {
        "number" => &["number", "issue"],
        "author" => &["author", "authors"],
        "editor" => &["editor", "editors"],
        "year" => &["year", "date"],
        other => return locked.contains(other),
    };
    names.iter().any(|name| locked.contains(*name))
}

fn user_fields(meta: &Value) -> HashSet<String> {
    meta.get("user_fields")
        .and_then(Value::as_array)
        .map(|fields| {
            fields
                .iter()
                .filter_map(Value::as_str)
                .map(|field| field.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

fn work_from_provider_record(record: &Value) -> Option<Work> {
    // An empty object is an answer without a record.
    let filled = |name: &str| {
        record
            .get(name)
            .filter(|value| value.as_object().is_some_and(|fields| !fields.is_empty()))
    };
    let mut work = match filled("crossref") {
        Some(message) => work_from_crossref(message),
        None => work_from_datacite(filled("datacite")?),
    };
    if let Some(zenodo) = filled("zenodo") {
        apply_zenodo_payload(&mut work, zenodo);
    }
    Some(work)
}

fn work_from_crossref(message: &Value) -> Work {
    let mut work = Work::empty();
    work.source_type = text(message, "type").unwrap_or_default();
    work.title = first_string(message.get("title")).unwrap_or_default();
    work.authors = people(message.get("author"));
    work.editors = people(message.get("editor"));
    if work.authors.is_empty() && !work.editors.is_empty() {
        work.authors = work.editors.clone();
        work.edited = true;
    }
    work.year =
        crossref_year(message).or_else(|| year_in_doi(&text(message, "DOI").unwrap_or_default()));
    let containers = string_list(message.get("container-title"));
    let event = message
        .get("event")
        .and_then(|event| text(event, "name").or_else(|| text(event, "acronym")));
    let kind = map_type(&work.source_type, false);
    match kind {
        "inproceedings" | "incollection" => {
            work.booktitle = choose_booktitle(&containers, kind).or(event);
        }
        "article" => {
            work.journal = containers.first().cloned();
        }
        _ => {}
    }
    work.publisher = text(message, "publisher");
    work.volume = text(message, "volume");
    work.issue = text(message, "issue");
    work.pages = text(message, "page");
    work.eid = text(message, "article-number");
    // PeerJ and MethodsX repeat the article number in `page`. Keep it once, as pages.
    if work.pages.is_some() && work.pages == work.eid {
        work.eid = None;
    }
    work.doi = text(message, "DOI")
        .map(|doi| bare_doi(&doi).to_ascii_lowercase())
        .unwrap_or_default();
    let landing = message
        .pointer("/resource/primary/URL")
        .and_then(Value::as_str)
        .map(str::to_string);
    let url = text(message, "URL");
    work.url = landing.or(url);
    if kind == "techreport" {
        if let Some(number) = rfc_number(&work.doi) {
            work.report_number = Some(number);
            work.institution = Some("IETF".into());
        } else {
            work.institution = work.publisher.clone();
        }
    }
    if work.source_type == "book-chapter" && work.chapter.is_none() {
        work.chapter = chapter_from_doi(&work.doi);
    }
    if work.source_type == "standard" {
        if let Some(body) = message.get("standards-body") {
            let name = text(body, "name").unwrap_or_default();
            let org = if name.contains("IEEE Computer Society") {
                "IEEE Computer Society".to_string()
            } else {
                name
            };
            if !org.is_empty() {
                work.authors = vec![Person {
                    family: org,
                    given: String::new(),
                    literal: true,
                    ..Default::default()
                }];
            }
        }
        if work.year.is_none() {
            work.year = year_in_doi(&work.doi);
        }
    }
    if work.source_type == "preprint" || work.source_type == "posted-content" {
        work.howpublished = arxiv_label(&work.doi);
    }
    soften_people(&mut work.authors);
    soften_people(&mut work.editors);
    work
}

fn work_from_datacite(attrs: &Value) -> Work {
    let mut work = Work::empty();
    let general = attrs
        .pointer("/types/resourceTypeGeneral")
        .and_then(Value::as_str)
        .unwrap_or("");
    work.source_type = match general.to_ascii_lowercase().as_str() {
        "software" => "software".into(),
        "preprint" => "preprint".into(),
        "journalarticle" => "journal-article".into(),
        "conferencepaper" => "proceedings-article".into(),
        "bookchapter" => "book-chapter".into(),
        "report" => "report".into(),
        other => other.to_string(),
    };
    work.title = attrs
        .get("titles")
        .and_then(Value::as_array)
        .and_then(|titles| titles.first())
        .and_then(|title| text(title, "title"))
        .unwrap_or_default();
    work.authors = datacite_people(attrs.get("creators"));
    work.year = attrs
        .get("publicationYear")
        .and_then(crate::bib_source::year_value);
    work.publisher = text(attrs, "publisher");
    work.doi = text(attrs, "doi")
        .map(|doi| bare_doi(&doi).to_ascii_lowercase())
        .unwrap_or_default();
    if work.source_type == "preprint" {
        work.howpublished = arxiv_label(&work.doi);
    }
    label_zenodo_relations(&mut work, attrs);
    work
}

fn label_zenodo_relations(work: &mut Work, attrs: &Value) {
    if !is_zenodo_doi(&work.doi) {
        return;
    }
    let mut version_of = None;
    let mut has_version = false;
    if let Some(rels) = attrs.get("relatedIdentifiers").and_then(Value::as_array) {
        for rel in rels {
            match rel.get("relationType").and_then(Value::as_str) {
                Some("IsVersionOf") => {
                    version_of = text(rel, "relatedIdentifier");
                }
                Some("HasVersion") => has_version = true,
                _ => {}
            }
        }
    }
    let version = text(attrs, "version");
    if let Some(concept) = version_of {
        work.version = version;
        work.zenodo = Some(ZenodoRecord::Version);
        work.note = Some(format!("Zenodo version DOI; concept {concept}"));
    } else if has_version {
        work.version = None;
        work.zenodo = Some(ZenodoRecord::Concept);
        work.note = Some(match version {
            Some(latest) => format!("Zenodo concept DOI; latest version {latest}"),
            None => "Zenodo concept DOI".into(),
        });
    }
}

fn apply_zenodo_payload(work: &mut Work, zenodo: &Value) {
    let concept = text(zenodo, "conceptdoi").unwrap_or_default();
    let version_doi = text(zenodo, "doi").unwrap_or_default();
    let version = text(zenodo, "version").or_else(|| {
        zenodo
            .pointer("/metadata/version")
            .and_then(Value::as_str)
            .map(str::to_string)
    });
    let requested = work.doi.to_ascii_lowercase();
    if !concept.is_empty()
        && requested == concept.to_ascii_lowercase()
        && !concept.eq_ignore_ascii_case(&version_doi)
    {
        work.doi = concept.to_ascii_lowercase();
        work.version = None;
        work.zenodo = Some(ZenodoRecord::Concept);
        work.note = Some(match &version {
            Some(latest) => format!("Zenodo concept DOI; latest version {latest}"),
            None => "Zenodo concept DOI".into(),
        });
    } else if !version_doi.is_empty() && requested == version_doi.to_ascii_lowercase() {
        work.doi = version_doi.to_ascii_lowercase();
        work.version = version.clone();
        work.zenodo = Some(ZenodoRecord::Version);
        work.note = Some(if concept.is_empty() {
            "Zenodo version DOI".into()
        } else {
            format!(
                "Zenodo version DOI; concept {}",
                concept.to_ascii_lowercase()
            )
        });
    }
}

/// True when the source `doi`, a DOI in the source `url`, the stored
/// metadata DOI, or a resolver URL in `metadata.url` names a different work
/// from the provider record.
fn item_has_a_different_doi(
    source: &crate::bib_source::BibSource,
    stored: &Value,
    provider: &Value,
) -> bool {
    let provider_doi = work_from_provider_record(provider)
        .map(|work| work.doi)
        .unwrap_or_default();
    known_item_dois(source, stored)
        .iter()
        .any(|doi| distinct_dois(doi, &provider_doi))
}

fn known_item_dois(source: &crate::bib_source::BibSource, stored: &Value) -> Vec<String> {
    let mut dois = Vec::new();
    if let Some(doi) = source.field("doi") {
        dois.push(doi.to_string());
    }
    if let Some(url) = source.field("url") {
        dois.push(url.to_string());
    }
    if let Some(doi) = crate::collection_entries::entry_doi(stored) {
        dois.push(doi);
    }
    if let Some(url) = metadata_url(stored) {
        dois.push(url);
    }
    dois
}

fn metadata_url(stored: &Value) -> Option<String> {
    stored
        .pointer("/metadata/url")
        .and_then(Value::as_str)
        .or_else(|| stored.get("url").and_then(Value::as_str))
        .map(str::trim)
        .filter(|url| !url.is_empty())
        .map(str::to_string)
}

/// Both sides name a DOI and they are not the same work.
///
/// Comparison goes through [`canonical_doi`], so `doi:`, `https://doi.org/`,
/// `http://dx.doi.org/`, and a scheme-less `doi.org/` host are the same DOI.
/// A resolver URL whose path does not decode to a DOI is a conflict: an
/// invalid `%` escape, or a slash that is still encoded after one decode,
/// must not count as the provider record.
fn distinct_dois(stored: &str, provider: &str) -> bool {
    match (canonical_doi(stored), canonical_doi(provider)) {
        (Some(stored), Some(provider)) => stored != provider,
        (None, Some(_)) if resolver_path_start(stored.trim()).is_some() => true,
        _ => false,
    }
}

/// Bare DOI, lower-cased, with a resolver prefix removed.
///
/// `clean_doi` already accepts `doi:` and `http(s)://(dx.)doi.org/`. A value
/// whose text starts at `doi.org/` or `dx.doi.org/` is the same DOI. The path
/// of a resolver URL is percent-decoded once before that comparison.
pub(crate) fn canonical_doi(raw: &str) -> Option<String> {
    let prepared = decode_resolver_path(raw.trim())?;
    crate::bib_audit::clean_doi(&prepared).or_else(|| scheme_free_doi(&prepared))
}

/// `raw` without the `doi:` or the resolver address in front of the DOI.
///
/// [`canonical_doi`] is for comparisons. This one is for the DOI in print and
/// in a request, so its characters stay as they are. An address whose path
/// does not decode is returned unchanged.
pub(crate) fn bare_doi(raw: &str) -> String {
    let raw = raw.trim();
    let Some(text) = decode_resolver_path(raw) else {
        return raw.to_string();
    };
    let bare = crate::bib_audit::strip_doi_prefixes(&text.to_ascii_lowercase()).len();
    if bare == text.len() {
        return text;
    }
    let doi = text[text.len() - bare..].trim();
    doi.strip_suffix('/').unwrap_or(doi).to_string()
}

/// Copy of `raw` with a resolver URL's path percent-decoded exactly once.
///
/// A value that is not an address at `doi.org` is returned unchanged.
/// `%252F` stays `%2F`. An invalid or truncated `%` escape returns [`None`].
fn decode_resolver_path(raw: &str) -> Option<String> {
    let Some(path_at) = resolver_path_start(raw) else {
        return Some(raw.to_string());
    };
    let path_and_more = &raw[path_at..];
    let path_len = path_and_more
        .find(['?', '#'])
        .unwrap_or(path_and_more.len());
    let decoded = strict_percent_decode(&path_and_more[..path_len])?;
    Some(format!("{}{decoded}", &raw[..path_at]))
}

fn resolver_path_start(raw: &str) -> Option<usize> {
    let lower = raw.to_ascii_lowercase();
    const PREFIXES: [&str; 9] = [
        "https://dx.doi.org/",
        "http://dx.doi.org/",
        "https://www.doi.org/",
        "http://www.doi.org/",
        "https://doi.org/",
        "http://doi.org/",
        "dx.doi.org/",
        "www.doi.org/",
        "doi.org/",
    ];
    PREFIXES
        .iter()
        .find_map(|prefix| lower.starts_with(prefix).then_some(prefix.len()))
}

fn strict_percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'%' {
            out.push(bytes[index]);
            index += 1;
            continue;
        }
        let hi = hex_value(*bytes.get(index + 1)?)?;
        let lo = hex_value(*bytes.get(index + 2)?)?;
        out.push(hi * 16 + lo);
        index += 3;
    }
    String::from_utf8(out).ok()
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn scheme_free_doi(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    const PREFIXES: [&str; 4] = ["dx.doi.org/doi/", "doi.org/doi/", "dx.doi.org/", "doi.org/"];
    PREFIXES.iter().find_map(|prefix| {
        lower
            .strip_prefix(prefix)
            .and_then(crate::bib_audit::clean_doi)
    })
}

fn work_from_stored(meta: &Value) -> Work {
    let mut work = Work::empty();
    work.source_type = stored_type(meta);
    if user_fields(meta).contains("entry_type") && !work.source_type.is_empty() {
        work.entry_override = Some(work.source_type.clone());
    }
    work.title = text(meta, "title").unwrap_or_default();
    work.authors = people_under(meta, ["authors", "author"]);
    work.editors = people_under(meta, ["editor", "editors"]);
    work.year = stored_year(meta);
    work.journal = text(meta, "journal");
    work.booktitle = text(meta, "booktitle");
    work.chapter = text(meta, "chapter");
    work.volume = text(meta, "volume");
    work.issue = text(meta, "issue");
    work.report_number = text(meta, "number");
    work.pages = text(meta, "pages");
    work.eid = text(meta, "eid");
    work.publisher = text(meta, "publisher");
    work.institution = text(meta, "institution");
    work.doi = text(meta, "doi")
        .map(|doi| bare_doi(&doi).to_ascii_lowercase())
        .unwrap_or_default();
    work.url = text(meta, "url");
    work.version = text(meta, "version");
    work.note = text(meta, "note");
    work.howpublished = text(meta, "howpublished");
    work.citation_key = text(meta, "citation_key").or_else(|| text(meta, "cite_key"));
    let locked = user_fields(meta);
    work.note_locked = locked.contains("note");
    work.howpublished_locked = locked.contains("howpublished");
    work.caller_fields = locked.clone();
    work.extra = extra_locked(meta, &locked);
    if locked.contains("eprint") {
        work.eprint = text(meta, "eprint");
    }
    let kind = map_type(&work.source_type, false);
    if work.booktitle.is_none() && matches!(kind, "inproceedings" | "incollection" | "inbook") {
        work.booktitle = work.journal.take();
    }
    work
}

/// The year to print. `date.year` comes before `year`, and a number before a
/// year that is stored as text. A number too large for a year is no year.
fn stored_year(meta: &Value) -> Option<i32> {
    let number = |path: &str| {
        meta.pointer(path)
            .and_then(Value::as_i64)
            .and_then(|year| i32::try_from(year).ok())
    };
    number("/date/year")
        .or_else(|| number("/year"))
        .or_else(|| crate::bib_source::server_year(meta))
}

fn choose_booktitle(containers: &[String], kind: &str) -> Option<String> {
    if containers.is_empty() {
        return None;
    }
    if kind == "incollection" {
        let specific: Vec<&String> = containers
            .iter()
            .filter(|title| !is_series(title))
            .collect();
        if specific.len() == 1 {
            return Some(specific[0].clone());
        }
        if !specific.is_empty() {
            return specific.last().cloned().cloned();
        }
    }
    containers.first().cloned()
}

fn is_series(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    lower.contains("series") || lower.contains("lecture notes")
}

#[cfg(test)]
fn render_works(works: &[Work], options: &BibOptions) -> String {
    let mut used = HashSet::new();
    let mut out = String::new();
    for work in works {
        out.push_str(&render_work_entry(work, options, &mut used).expect("citation keys"));
        out.push('\n');
    }
    out
}

fn render_work_entry(
    work: &Work,
    options: &BibOptions,
    used: &mut HashSet<String>,
) -> Result<String, crate::bib_source::CitationKeyExhausted> {
    let custom = work
        .citation_key
        .as_deref()
        .map(crate::bib_source::safe_key)
        .filter(|key| !key.is_empty());
    let key = custom.unwrap_or_else(|| generated_key(work));
    let key = if key.is_empty() { "ref".into() } else { key };
    let key = crate::bib_source::dedup_key(key, used)?;
    Ok(render_entry(work, &key, options))
}

fn render_entry(work: &Work, key: &str, options: &BibOptions) -> String {
    let bib_type = if let Some(override_type) = work.entry_override.as_deref() {
        map_type(override_type, options.software_as_misc)
    } else {
        map_type(&work.source_type, options.software_as_misc)
    };
    let software_misc = options.software_as_misc
        && bib_type == "misc"
        && map_type(&work.source_type, false) == "software";
    let mut fields = Vec::new();
    if !work.title.is_empty() {
        let title = if work.caller_fields.contains("title") {
            crate::bib_source::prepare_field_value(&work.title)
        } else {
            display_title(&work.title)
        };
        push_raw(&mut fields, "title", &title);
    }
    // A volume that names no author prints its editors as editors.
    let by_editors = work.edited
        && matches!(
            bib_type,
            "book" | "inbook" | "proceedings" | "incollection" | "inproceedings"
        );
    if let Some(author) = format_people(&work.authors).filter(|_| !by_editors) {
        fields.push(format!("  author = {{{author}}}"));
    }
    if let Some(year) = work.year {
        fields.push(format!("  year = {{{year}}}"));
    }
    let proceedings = matches!(bib_type, "inproceedings" | "incollection" | "inbook");
    if proceedings || work.caller_fields.contains("booktitle") {
        if let Some(booktitle) = &work.booktitle {
            let text = if work.caller_fields.contains("booktitle") {
                crate::bib_source::prepare_field_value(booktitle)
            } else {
                display_title(booktitle)
            };
            push_raw(&mut fields, "booktitle", &text);
        }
    }
    if !proceedings || work.caller_fields.contains("journal") {
        if let Some(journal) = &work.journal {
            push_caller_or_text(&mut fields, "journal", journal, &work.caller_fields);
        }
    }
    if bib_type == "incollection" || bib_type == "inbook" {
        if let Some(chapter) = &work.chapter {
            push_plain(&mut fields, "chapter", chapter);
        }
    }
    if let Some(volume) = &work.volume {
        push_plain(&mut fields, "volume", volume);
    }
    let number = if bib_type == "techreport" {
        work.report_number.clone().or_else(|| work.issue.clone())
    } else {
        work.issue.clone().or_else(|| work.report_number.clone())
    };
    if let Some(number) = number {
        push_plain(
            &mut fields,
            "number",
            &crate::bib_source::unicode_dashes_to_tex(&number),
        );
    }
    let mut pages = work.pages.clone();
    let mut eid = work.eid.clone();
    let mut eid_note = None;
    if pages.is_none() && eid.is_some() {
        match options.eid_as {
            EidPlacement::Eid => {}
            EidPlacement::Pages => pages = eid.take(),
            EidPlacement::Note => eid_note = eid.take().map(|number| format!("Article {number}")),
        }
    } else if options.eid_as != EidPlacement::Eid {
        // The page range already locates the article; a style that ignores
        // `eid` gains nothing from a second locator.
        eid = None;
    }
    if let Some(pages) = &pages {
        let rendered = if work.caller_fields.contains("pages") {
            crate::bib_source::unicode_dashes_to_tex(pages.trim())
        } else {
            normalize_pages(pages)
        };
        push_plain(&mut fields, "pages", &rendered);
    }
    if let Some(eid) = &eid {
        push_plain(&mut fields, "eid", eid);
    }
    let mut howpublished = work.howpublished.clone();
    let mut note = work.note.clone();
    let mut publisher = work.publisher.clone();
    if software_misc {
        if !work.howpublished_locked {
            howpublished = Some(publisher.take().unwrap_or_else(|| "Software".into()));
        }
        if !work.note_locked {
            note = software_note(work, howpublished.as_deref());
        }
    }
    if let Some(publisher) = &publisher {
        // The publisher of a thesis is the school.
        let thesis = matches!(bib_type, "phdthesis" | "mastersthesis");
        let has_school = work.extra.iter().any(|(name, _)| name == "school");
        let name = if thesis && !has_school {
            "school"
        } else {
            "publisher"
        };
        let value = caller_or_text("publisher", publisher, &work.caller_fields);
        push_raw(&mut fields, name, &value);
    }
    if bib_type == "techreport" || work.caller_fields.contains("institution") {
        if let Some(institution) = &work.institution {
            push_caller_or_text(&mut fields, "institution", institution, &work.caller_fields);
        }
    }
    if let Some(version) = &work.version {
        push_plain(&mut fields, "version", version);
    }
    if bib_type == "misc" || work.caller_fields.contains("howpublished") {
        if let Some(howpublished) = howpublished {
            push_caller_or_text(
                &mut fields,
                "howpublished",
                &howpublished,
                &work.caller_fields,
            );
        }
    }
    let note = match (note, eid_note) {
        (Some(note), Some(extra)) => Some(format!("{note}, {extra}")),
        (note, extra) => note.or(extra),
    };
    if let Some(note) = &note {
        push_caller_or_text(&mut fields, "note", note, &work.caller_fields);
    }
    for (name, value) in &work.extra {
        push_raw(
            &mut fields,
            name,
            &crate::bib_source::prepare_field_value(value),
        );
    }
    if by_editors || work.editors != work.authors || bib_type == "techreport" {
        if let Some(editor) = format_people(&work.editors) {
            fields.push(format!("  editor = {{{editor}}}"));
        }
    }
    if let Some(eprint) = work.eprint.as_deref() {
        push_plain(&mut fields, "eprint", eprint);
    }
    if !work.doi.is_empty() {
        push_plain(&mut fields, "doi", &work.doi);
    }
    if let Some(url) = work
        .url
        .as_deref()
        .filter(|url| !url_repeats_doi(url, &work.doi))
    {
        push_plain(&mut fields, "url", url);
    }
    format!("@{bib_type}{{{key},\n{}\n}}\n", fields.join(",\n"))
}

/// `note` of a software record written as `@misc`: what it is and which
/// version, without the archive name already given in `howpublished`.
fn software_note(work: &Work, howpublished: Option<&str>) -> Option<String> {
    let label = if howpublished.is_some_and(|text| text.eq_ignore_ascii_case("software")) {
        None
    } else {
        Some("Software")
    };
    let detail = match (&work.zenodo, &work.version) {
        (Some(ZenodoRecord::Concept), _) => Some("all versions".to_string()),
        (_, Some(version)) => Some(format!("version {}", version.trim_start_matches('v'))),
        _ => None,
    };
    match (label, detail) {
        (Some(label), Some(detail)) => Some(format!("{label}, {detail}")),
        (Some(label), None) => Some(label.to_string()),
        (None, Some(detail)) => Some(detail),
        (None, None) => None,
    }
}

/// A field whose value is already BibTeX (a protected title).
fn push_raw(fields: &mut Vec<String>, name: &str, value: &str) {
    let value = crate::bib_source::balance_braces(value.trim(), false);
    if value.is_empty() {
        return;
    }
    fields.push(format!("  {name} = {{{value}}}"));
}

fn push_caller_or_text(
    fields: &mut Vec<String>,
    name: &str,
    value: &str,
    locked: &HashSet<String>,
) {
    push_raw(fields, name, &caller_or_text(name, value, locked));
}

/// `value` as the caller wrote it in the field `name`, or a provider's text
/// without its markup.
fn caller_or_text(name: &str, value: &str, locked: &HashSet<String>) -> String {
    if locked.contains(name) {
        crate::bib_source::prepare_field_value(value)
    } else {
        escape_bib_text(&clean_text(value))
    }
}

/// A field with plain text or with an address.
fn push_plain(fields: &mut Vec<String>, name: &str, value: &str) {
    let value = plain_value(name, crate::bib_source::text_value(value));
    fields.extend(crate::bib_source::format_field_line(name, &value, " = "));
}

/// `value` with nothing in it that TeX would obey. No address has a command,
/// so the start of one is percent-encoded there.
fn plain_value(name: &str, value: &str) -> String {
    if !matches!(name, "doi" | "url" | "eprint") {
        return crate::bib_source::print_active_commands(value);
    }
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        match (ch, chars.peek()) {
            ('\\', Some(next)) if next.is_ascii_alphabetic() => out.push_str("%5C"),
            ('^', Some('^')) => out.push_str("%5E"),
            _ => out.push(ch),
        }
    }
    out
}

fn format_people(people: &[Person]) -> Option<String> {
    let names: Vec<String> = people
        .iter()
        .filter_map(|person| {
            let family = clean_name(&person.family);
            if family.is_empty() {
                return None;
            }
            if person.literal {
                return Some(format!("{{{family}}}"));
            }
            Some(crate::bib_names::format_parts(
                &clean_name(&person.prefix),
                &family,
                &clean_name(&person.suffix),
                &tex_initial_letters(&format_initials(&clean_name(&person.given))),
            ))
        })
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(names.join(" and "))
    }
}

/// BibTeX abbreviates a given name by its first byte, which splits a UTF-8
/// letter ("Ádám" becomes an invalid byte and a dot). An accented capital
/// that starts a given-name part is written as a braced TeX accent instead.
fn tex_initial_letters(given: &str) -> String {
    let mut out = String::new();
    let mut at_start = true;
    for ch in given.chars() {
        if at_start {
            if let Some(tex) = tex_accent(ch) {
                out.push_str(tex);
                at_start = false;
                continue;
            }
        }
        out.push(ch);
        at_start = ch.is_whitespace() || ch == '-' || ch == '.';
    }
    out
}

fn tex_accent(ch: char) -> Option<&'static str> {
    Some(match ch {
        'Á' => "{\\'A}",
        'À' => "{\\`A}",
        'Â' => "{\\^A}",
        'Ä' => "{\\\"A}",
        'Å' => "{\\AA}",
        'Æ' => "{\\AE}",
        'Ç' => "{\\c{C}}",
        'Č' => "{\\v{C}}",
        'É' => "{\\'E}",
        'È' => "{\\`E}",
        'Ê' => "{\\^E}",
        'Ë' => "{\\\"E}",
        'Í' => "{\\'I}",
        'Î' => "{\\^I}",
        'Ł' => "{\\L}",
        'Ñ' => "{\\~N}",
        'Ó' => "{\\'O}",
        'Ô' => "{\\^O}",
        'Ö' => "{\\\"O}",
        'Ø' => "{\\O}",
        'Ř' => "{\\v{R}}",
        'Š' => "{\\v{S}}",
        'Ś' => "{\\'S}",
        'Ú' => "{\\'U}",
        'Ü' => "{\\\"U}",
        'Ý' => "{\\'Y}",
        'Ž' => "{\\v{Z}}",
        _ => return None,
    })
}

/// A name with entities decoded, Unicode hyphens as `-`, BibTeX specials
/// escaped and every brace matched.
fn clean_name(value: &str) -> String {
    let name = normalize_spacing(&normalize_dashes(&decode_entities(value.trim())));
    crate::bib_source::balance_braces(&escape_bib_text(&name), false)
}

fn generated_key(work: &Work) -> String {
    let family = work
        .authors
        .first()
        .map(|person| fold_ascii(&person.family).to_ascii_lowercase())
        .filter(|family| !family.is_empty())
        .unwrap_or_else(|| "unknown".into());
    let words = title_key_words(&work.title);
    let mut key = family;
    key.push_str(&words);
    if let Some(year) = work.year {
        key.push_str(&year.to_string());
    }
    if key.is_empty() {
        "ref".into()
    } else {
        key
    }
}

fn title_key_words(title: &str) -> String {
    const STOP: &[&str] = &[
        "a", "an", "the", "of", "and", "for", "in", "on", "to", "with", "via", "from", "by", "or",
        "at", "as", "its",
    ];
    let mut out = String::new();
    let mut count = 0;
    for raw in title.split_whitespace() {
        if count == 3 {
            break;
        }
        let folded = fold_ascii(raw).to_ascii_lowercase();
        if folded.is_empty() || STOP.contains(&folded.as_str()) {
            continue;
        }
        let mut chars = folded.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
            count += 1;
        }
    }
    out
}

fn map_type(raw: &str, software_as_misc: bool) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "journal-article" | "journalarticle" | "article" | "article-journal" => "article",
        "proceedings-article"
        | "inproceedings"
        | "conference"
        | "conferencepaper"
        | "paper-conference" => "inproceedings",
        "proceedings" | "conferenceproceeding" => "proceedings",
        "book-chapter" | "bookchapter" | "book-section" | "book-part" | "reference-entry"
        | "incollection" | "chapter" => "incollection",
        "inbook" => "inbook",
        "book" | "monograph" | "book-monograph" | "edited-book" | "reference-book" | "book-set"
        | "book-series" => "book",
        "report" | "report-technical" | "report-component" | "report-series" | "techreport" => {
            "techreport"
        }
        "preprint" | "posted-content" => "misc",
        "software" | "softwaresourcecode" => {
            if software_as_misc {
                "misc"
            } else {
                "software"
            }
        }
        "phdthesis" | "thesis" | "dissertation" => "phdthesis",
        "mastersthesis" => "mastersthesis",
        "manual" => "manual",
        "booklet" => "booklet",
        "unpublished" => "unpublished",
        "patent" => "patent",
        "" => "article",
        "standard" | "misc" | "online" | "webpage" | "dataset" | "text" => "misc",
        _ => "misc",
    }
}

fn display_title(raw: &str) -> String {
    let cleaned = crate::bib_source::balance_braces(&clean_text(raw), false);
    if is_shouting(&cleaned) {
        // Every word has a capital now, so a capital does not make a name.
        return protect_case(&escape_bib_text(&title_case(&cleaned)), true);
    }
    let title = escape_bib_text(&cleaned);
    protect_case(&title, is_title_cased(&title))
}

fn is_shouting(value: &str) -> bool {
    let mut upper = false;
    for ch in value.chars() {
        if ch.is_lowercase() {
            return false;
        }
        if ch.is_uppercase() {
            upper = true;
        }
    }
    upper
}

fn title_case(title: &str) -> String {
    const SMALL: &[&str] = &[
        "a", "an", "the", "of", "and", "for", "in", "on", "to", "with", "via", "from", "by", "or",
        "at", "as", "vs",
    ];
    let words: Vec<&str> = title.split_whitespace().collect();
    let last = words.len().saturating_sub(1);
    words
        .iter()
        .enumerate()
        .map(|(index, word)| {
            let letters: String = word
                .chars()
                .filter(|ch| ch.is_alphabetic())
                .flat_map(|ch| ch.to_lowercase())
                .collect();
            let small = index != 0 && index != last && SMALL.contains(&letters.as_str());
            recase_word(word, !small)
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// One word of a title in capitals. Its first part gets a capital, and a short
/// form such as `NMR` or `COVID` in `COVID-19` keeps its own spelling.
fn recase_word(word: &str, capitalize: bool) -> String {
    let mut out = String::new();
    let mut part = String::new();
    let mut capital = capitalize;
    let mut finish = |part: &mut String, out: &mut String| {
        if out.ends_with('\\') {
            // The name of a command.
            out.push_str(part);
        } else if let Some(form) = short_form(part).filter(|_| capitalize) {
            out.push_str(&form);
        } else {
            // "21ST" has no capital.
            let mut first = capital && !part.starts_with(|ch: char| ch.is_ascii_digit());
            for ch in part.chars() {
                if first && ch.is_alphabetic() {
                    out.extend(ch.to_uppercase());
                    first = false;
                } else {
                    out.extend(ch.to_lowercase());
                }
            }
        }
        capital = capital && !part.chars().any(char::is_alphabetic);
        part.clear();
    };
    for ch in word.chars() {
        let in_a_part =
            ch.is_alphanumeric() || matches!(ch, '\'' | '\u{2019}' | '\u{300}'..='\u{36f}');
        if in_a_part {
            part.push(ch);
        } else {
            finish(&mut part, &mut out);
            out.push(ch);
        }
    }
    finish(&mut part, &mut out);
    out
}

/// Short forms and element symbols that the shape of a word does not show.
const SHORT_FORMS: &[&str] = &[
    "ACM", "AFM", "AI", "API", "ATP", "COVID", "CoV", "CPU", "DNA", "EEG", "EPR", "EU", "FTIR",
    "GGA", "GPU", "HIV", "IEEE", "IR", "ISO", "LDA", "MRI", "mRNA", "NASA", "pH", "RNA", "SARS",
    "SIAM", "UK", "USA", "UV", "Br", "Cl", "Cr", "Gd", "Hf", "Hg", "Kr", "Mg", "Mn", "Nb", "Nd",
    "Pb", "Pd", "Pt", "Rb", "Rh", "Sb", "Sn", "Sr", "Zn", "Zr",
];

/// The spelling of `part` when it is a short form, and nothing for a word.
///
/// A short form is listed, has a digit, is a Roman numeral, or has no vowel.
fn short_form(part: &str) -> Option<String> {
    const WORDS: &[&str] = &["DR", "JR", "LTD", "MR", "MRS", "MT", "NTH", "ST", "VS"];
    let letters: String = part.chars().filter(|ch| ch.is_alphabetic()).collect();
    let digits = part.chars().filter(char::is_ascii_digit).count();
    let counts = matches!(letters.as_str(), "ST" | "ND" | "RD" | "TH") && digits > 0;
    let decade = letters == "S" && digits == 4;
    if letters.is_empty() || counts || decade || WORDS.contains(&letters.as_str()) {
        return None;
    }
    if let Some(form) = SHORT_FORMS
        .iter()
        .find(|form| form.eq_ignore_ascii_case(&letters))
    {
        return Some(part.replace(&letters, form));
    }
    let numeral = letters.chars().all(|ch| matches!(ch, 'I' | 'V' | 'X'));
    let has_no_vowel = letters
        .chars()
        .all(|ch| ch.is_ascii_uppercase() && !matches!(ch, 'A' | 'E' | 'I' | 'O' | 'U' | 'Y'));
    let single = letters.chars().count() == 1;
    (digits > 0 || numeral || has_no_vowel || single).then(|| part.to_string())
}

/// Brace what a sentence-casing style must not lowercase.
///
/// Acronyms, internal capitals, and names stay braced. In a sentence-case
/// title any other capitalised word after the first is a name, so it is
/// braced too. In a title-case title those capitals are only title casing,
/// so only known names are braced and the style can lowercase the rest; that
/// keeps every reference in one case. Brace groups, formulas and commands that
/// are already in the title are copied unchanged.
fn protect_case(title: &str, title_cased: bool) -> String {
    let mut out = String::new();
    let mut word = String::new();
    let mut first_word = true;
    let chars: Vec<char> = title.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch == '{' {
            flush_word(&mut word, &mut out, &mut first_word, title_cased);
            let mut depth = 0;
            while index < chars.len() {
                let inner = chars[index];
                out.push(inner);
                index += 1;
                if inner == '{' {
                    depth += 1;
                } else if inner == '}' {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
            }
            first_word = false;
            continue;
        }
        if let Some(end) = crate::bib_source::formula_or_command_end(&chars, index) {
            flush_word(&mut word, &mut out, &mut first_word, title_cased);
            let copied = &chars[index..end];
            out.extend(copied);
            first_word = first_word && !copied.iter().any(|ch| ch.is_alphanumeric());
            index = end;
            continue;
        }
        if ch.is_alphanumeric() || ch == '\'' || ch == '-' {
            word.push(ch);
        } else {
            flush_word(&mut word, &mut out, &mut first_word, title_cased);
            out.push(ch);
            // A sentence-casing style keeps the capital after a colon.
            if ch == ':' {
                first_word = true;
            }
        }
        index += 1;
    }
    flush_word(&mut word, &mut out, &mut first_word, title_cased);
    out
}

fn flush_word(word: &mut String, out: &mut String, first_word: &mut bool, title_cased: bool) {
    if word.is_empty() {
        return;
    }
    let lower = word.to_lowercase();
    if let Some(proper) = LOWERCASE_NAMES
        .iter()
        .find(|(plain, _)| *plain == lower && word.as_str() == lower)
        .map(|(_, proper)| *proper)
    {
        out.push('{');
        out.push_str(proper);
        out.push('}');
    } else if needs_brace(word, *first_word, title_cased) {
        out.push('{');
        out.push_str(word);
        out.push('}');
    } else {
        out.push_str(word);
    }
    *first_word = false;
    word.clear();
}

/// Names a publisher sometimes prints in lowercase inside a title.
const LOWERCASE_NAMES: &[(&str, &str)] = &[
    ("python", "Python"),
    ("gaussian", "Gaussian"),
    ("bayesian", "Bayesian"),
    ("hessian", "Hessian"),
    ("newtonian", "Newtonian"),
];

/// Capitalised words that stay capitalised in a title-case title.
const NAMES: &[&str] = &[
    "Arrhenius",
    "Bayesian",
    "Boltzmann",
    "Born",
    "Brownian",
    "Carlo",
    "Cartesian",
    "Cholesky",
    "Dirac",
    "Euler",
    "Ewald",
    "Eyring",
    "Fock",
    "Fortran",
    "Fourier",
    "Gaussian",
    "Hamiltonian",
    "Hartree",
    "Hessian",
    "Hubbard",
    "Ising",
    "Jones",
    "Julia",
    "Kohn",
    "Kramers",
    "Krylov",
    "Lagrangian",
    "Lanczos",
    "Langevin",
    "Laplace",
    "Lennard",
    "Markov",
    "Monte",
    "Newton",
    "Oppenheimer",
    "Poisson",
    "Python",
    "Raman",
    "Rust",
    "Schrödinger",
    "Sham",
    "Verlet",
    "Wannier",
];

/// Most longer words after the first start with a capital.
fn is_title_cased(title: &str) -> bool {
    let mut capital = 0;
    let mut total = 0;
    let mut depth = 0i32;
    let mut word = String::new();
    let mut words = Vec::new();
    for ch in title.chars() {
        match ch {
            '{' => depth += 1,
            '}' => depth -= 1,
            _ => {}
        }
        if ch.is_alphabetic() || ch == '-' || ch == '\'' {
            word.push(ch);
        } else {
            if !word.is_empty() {
                words.push((std::mem::take(&mut word), depth > 0 || ch == '}'));
            }
        }
    }
    if !word.is_empty() {
        words.push((word, false));
    }
    for (word, _) in words.iter().skip(1) {
        let letters = word.chars().filter(|ch| ch.is_alphabetic()).count();
        if letters < 4 {
            continue;
        }
        total += 1;
        if word.chars().next().is_some_and(char::is_uppercase) {
            capital += 1;
        }
    }
    total >= 2 && capital * 10 >= total * 6
}

fn needs_brace(word: &str, first: bool, title_cased: bool) -> bool {
    let letters: Vec<char> = word.chars().filter(|ch| ch.is_alphabetic()).collect();
    if letters.is_empty() {
        return false;
    }
    let uppers = letters.iter().filter(|ch| ch.is_uppercase()).count();
    let has_digit = word.chars().any(|ch| ch.is_ascii_digit());
    // In a title-case title "Energy-Weighted" is two capitalised words, not a name.
    let parts: Vec<&str> = if title_cased {
        word.split('-').collect()
    } else {
        vec![word]
    };
    let internal_upper = parts.iter().any(|part| {
        part.chars()
            .skip_while(|ch| !ch.is_alphabetic())
            .skip(1)
            .any(|ch| ch.is_uppercase())
    });
    let part_uppers = parts
        .iter()
        .any(|part| part.chars().filter(|ch| ch.is_uppercase()).count() >= 2);
    if part_uppers || internal_upper || (has_digit && uppers >= 1) {
        return true;
    }
    if first || !letters.first().is_some_and(|ch| ch.is_uppercase()) {
        return false;
    }
    if !title_cased {
        return true;
    }
    parts.iter().any(|part| NAMES.contains(part))
}

fn escape_bib_text(value: &str) -> String {
    // Same rules as the source renderer: `\_` outside `\url` / `\href` and
    // outside math, and those commands copied unchanged. The text is not the
    // caller's, so a command that does more than set text is printed.
    crate::bib_source::escape_latex_specials(&crate::bib_source::print_active_commands(value))
}

/// Plain text of a provider string: HTML entities decoded, JATS, HTML and
/// MathML markup removed, whitespace collapsed, and dashes in TeX form.
///
/// Software names set in `<tt>`, `<monospace>`, `<code>`, or `<sc>`/`<scp>`
/// are braced so their case survives. A small-caps run that continues a
/// capital (`P<scp>ACKMOL</scp>`) is joined to it.
pub(crate) fn clean_text(value: &str) -> String {
    let decoded = decode_entities(value);
    let without_tags = strip_tags(&decoded);
    normalize_spacing(&normalize_dashes(&without_tags))
}

fn strip_tags(value: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = value.chars().collect();
    let mut index = 0;
    let mut name_tags: Vec<bool> = Vec::new();
    let mut run = String::new();
    while index < chars.len() {
        let Some((tag, after)) = tag_at(&chars, index) else {
            if name_tags.last().copied().unwrap_or(false) {
                run.push(chars[index]);
            } else {
                out.push(chars[index]);
            }
            index += 1;
            continue;
        };
        index = after;
        let closing = tag.starts_with('/');
        let name = tag_name(tag.trim_start_matches('/'))
            .rsplit(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_name = matches!(name.as_str(), "tt" | "monospace" | "code" | "sc" | "scp");
        if tag.ends_with('/') || tag.starts_with(['!', '?']) {
            continue;
        }
        if !closing {
            name_tags.push(is_name);
            continue;
        }
        let was_name = name_tags.pop().unwrap_or(false);
        if !was_name || name_tags.last().copied().unwrap_or(false) {
            continue;
        }
        let text = std::mem::take(&mut run).trim().to_string();
        if text.is_empty() {
            continue;
        }
        let trimmed_len = out.trim_end().len();
        let mut before = out[..trimmed_len].chars().rev();
        let last = before.next();
        let alone = !before.next().is_some_and(char::is_alphanumeric);
        let capital = last.filter(|ch| alone && name.starts_with("sc") && ch.is_uppercase());
        if let Some(capital) = capital {
            out.truncate(trimmed_len - capital.len_utf8());
            out.push('{');
            out.push(capital);
            out.push_str(&text.to_uppercase());
            out.push('}');
        } else {
            out.push('{');
            out.push_str(&text);
            out.push('}');
        }
    }
    out.push_str(&run);
    out
}

/// The text inside the tag that starts at `index`, and the index after it.
///
/// A `<` in a formula is text. A tag has a name, after the name nothing but
/// attributes, and no second `<` before its `>`. The last rule also ends
/// each search at the next `<`, so a text full of them takes linear time.
fn tag_at(chars: &[char], index: usize) -> Option<(String, usize)> {
    if chars[index] != '<' {
        return None;
    }
    let inner = &chars[index + 1..];
    let end = inner.iter().position(|ch| matches!(ch, '<' | '>'))?;
    if inner[end] == '<' {
        return None;
    }
    let tag: String = inner[..end].iter().collect();
    let tag = tag.trim();
    let named = tag.strip_prefix('/').unwrap_or(tag);
    let name = tag_name(named);
    let attributes = named[name.len()..].trim_end_matches('/').trim();
    let is_tag = tag.starts_with(['!', '?'])
        || name.starts_with(|ch: char| ch.is_ascii_alphabetic())
            && (attributes.is_empty() || attributes.contains('='));
    is_tag.then(|| (tag.to_string(), index + end + 2))
}

/// The name at the start of `tag`, with its namespace.
fn tag_name(tag: &str) -> &str {
    let end = tag
        .find(|ch: char| !(ch.is_ascii_alphanumeric() || matches!(ch, ':' | '-' | '_' | '.')))
        .unwrap_or(tag.len());
    &tag[..end]
}

fn decode_entities(value: &str) -> String {
    let mut out = String::new();
    let mut rest = value;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let tail = &rest[start..];
        let end = tail[1..]
            .find(|ch: char| ch == ';' || ch.is_whitespace() || ch == '&')
            .map(|offset| offset + 1);
        let decoded = match end {
            Some(end) if tail[end..].starts_with(';') => {
                entity(&tail[1..end]).map(|ch| (ch, end + 1))
            }
            _ => None,
        };
        match decoded {
            Some((ch, used)) => {
                out.push_str(&ch);
                rest = &tail[used..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<String> {
    let named = match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "ndash" => "–",
        "mdash" => "—",
        "rsquo" => "’",
        "lsquo" => "‘",
        _ => "",
    };
    if !named.is_empty() {
        return Some(named.to_string());
    }
    let code = name.strip_prefix('#')?;
    let number = if let Some(hex) = code.strip_prefix('x').or_else(|| code.strip_prefix('X')) {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        code.parse().ok()?
    };
    char::from_u32(number).map(String::from)
}

/// TeX dashes: an em dash is `---`, an en dash or a spaced hyphen between
/// words is `--`, and Unicode hyphens are `-`.
fn normalize_dashes(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '—' | '―' => out.push_str("---"),
            '–' => out.push_str("--"),
            '‐' | '‑' | '‒' => out.push('-'),
            _ => out.push(ch),
        }
    }
    out.replace(" - ", " -- ")
}

/// One space between words, none before closing punctuation, none after an opening bracket.
fn normalize_spacing(value: &str) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out = String::new();
    for ch in collapsed.chars() {
        if matches!(ch, ':' | ';' | ',' | '.' | ')' | '?' | '!') && out.ends_with(' ') {
            out.pop();
        }
        if ch == ' ' && (out.ends_with('(') || out.ends_with('[')) {
            continue;
        }
        out.push(ch);
    }
    out
}

fn normalize_pages(pages: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = pages.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index] == '-' {
            while index < chars.len() && chars[index] == '-' {
                index += 1;
            }
            out.push_str("--");
        } else {
            out.push(chars[index]);
            index += 1;
        }
    }
    out
}

/// Whether `url` is only another way to write `doi`.
fn url_repeats_doi(url: &str, doi: &str) -> bool {
    // Zenodo shows the record of a DOI under these addresses.
    const ZENODO: [&str; 3] = [
        "https://zenodo.org/doi/",
        "http://zenodo.org/doi/",
        "zenodo.org/doi/",
    ];
    if doi.trim().is_empty() {
        return false;
    }
    let url = url.trim();
    let lower = url.to_ascii_lowercase();
    let address = match ZENODO.iter().find(|prefix| lower.starts_with(**prefix)) {
        Some(prefix) => format!("doi.org/{}", &url[prefix.len()..]),
        None => url.to_string(),
    };
    match (canonical_doi(&address), canonical_doi(doi)) {
        (Some(named), Some(doi)) => named == doi,
        _ => bare_doi(&address).eq_ignore_ascii_case(&bare_doi(doi)),
    }
}

/// People under the first of two spellings that the record has. An empty list
/// is an answer too.
fn people_under(meta: &Value, names: [&str; 2]) -> Vec<Person> {
    people(
        names
            .iter()
            .filter_map(|name| meta.get(*name))
            .find(|list| !list.is_null()),
    )
}

fn people(value: Option<&Value>) -> Vec<Person> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter().filter_map(person_from_json).collect()
}

fn person_from_json(value: &Value) -> Option<Person> {
    if value.get("literal").and_then(Value::as_bool) == Some(true) {
        let name = text(value, "family")
            .or_else(|| text(value, "name"))
            .unwrap_or_default();
        let name = unwrap_braces(&name).unwrap_or(name);
        if name.is_empty() {
            return None;
        }
        return Some(Person {
            family: name,
            given: String::new(),
            literal: true,
            ..Default::default()
        });
    }
    if let Some(family) = text(value, "family") {
        if let Some(inner) = unwrap_braces(&family) {
            return Some(Person {
                family: inner,
                given: String::new(),
                literal: true,
                ..Default::default()
            });
        }
        return Some(Person {
            family,
            given: text(value, "given").unwrap_or_default(),
            prefix: text(value, "prefix")
                .or_else(|| text(value, "particle"))
                .or_else(|| text(value, "von"))
                .filter(|prefix| !is_honorific(prefix))
                .unwrap_or_default(),
            suffix: text(value, "suffix")
                .or_else(|| text(value, "jr"))
                .unwrap_or_default(),
            literal: false,
        });
    }
    // Crossref writes an organisation author as a bare `name`.
    if let Some(name) = text(value, "name") {
        let name = unwrap_braces(&name).unwrap_or(name);
        return Some(Person {
            family: name,
            given: String::new(),
            literal: true,
            ..Default::default()
        });
    }
    None
}

/// "Dr." and "Prof. Dr." stand in front of a name and are no part of it.
fn is_honorific(prefix: &str) -> bool {
    prefix
        .split(|ch: char| ch.is_whitespace() || ch == '.' || ch == '-')
        .filter(|word| !word.is_empty())
        .all(|word| {
            matches!(
                word.to_ascii_lowercase().as_str(),
                "dr" | "dipl" | "ing" | "mr" | "mrs" | "ms" | "prof" | "professor" | "rev" | "sir"
            )
        })
}

fn datacite_people(value: Option<&Value>) -> Vec<Person> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter_map(|creator| {
            let name_type = text(creator, "nameType").unwrap_or_default();
            if name_type.eq_ignore_ascii_case("organizational") {
                let name = text(creator, "name").or_else(|| text(creator, "familyName"))?;
                return Some(Person {
                    family: name,
                    given: String::new(),
                    literal: true,
                    ..Default::default()
                });
            }
            let given = text(creator, "givenName").unwrap_or_default();
            let family = text(creator, "familyName").unwrap_or_default();
            let display = text(creator, "name").unwrap_or_default();
            if given.is_empty() && (family.is_empty() || family == display) && !display.is_empty() {
                if looks_like_login(&display) {
                    return None;
                }
                return person_from_display(&display);
            }
            // Somebody with a given name is a person.
            if given.is_empty() && (looks_like_login(&family) || looks_like_login(&display)) {
                return None;
            }
            if family.is_empty() {
                return person_from_display(&display);
            }
            Some(Person {
                family,
                given,
                literal: false,
                ..Default::default()
            })
        })
        .collect()
}

fn person_from_display(name: &str) -> Option<Person> {
    let name = name.trim();
    if name.is_empty() || looks_like_login(name) {
        return None;
    }
    if let Some(inner) = unwrap_braces(name) {
        return Some(Person {
            family: inner,
            given: String::new(),
            literal: true,
            ..Default::default()
        });
    }
    if let Some((family, given)) = name.split_once(',') {
        let family = family.trim();
        let given = given.trim();
        if family.is_empty() {
            return None;
        }
        return Some(Person {
            family: family.to_string(),
            given: given.to_string(),
            literal: false,
            ..Default::default()
        });
    }
    if let Some((given, family)) = name.rsplit_once(char::is_whitespace) {
        return Some(Person {
            family: family.trim().to_string(),
            given: given.trim().to_string(),
            literal: false,
            ..Default::default()
        });
    }
    Some(Person {
        family: name.to_string(),
        given: String::new(),
        literal: false,
        ..Default::default()
    })
}

/// An account name in the place of a person: one word with a digit or an
/// underscore, or without any capital. `García-López` and `Al-Kindi` are names.
fn looks_like_login(name: &str) -> bool {
    let name = name.trim();
    if name.is_empty() || name.contains(' ') || name.contains(',') {
        return false;
    }
    if name.chars().any(|ch| ch.is_ascii_digit() || ch == '_') {
        return true;
    }
    name.chars().all(|ch| !ch.is_uppercase()) && name.chars().any(|ch| ch.is_lowercase())
}

fn soften_people(people: &mut [Person]) {
    for person in people.iter_mut() {
        if person.literal {
            continue;
        }
        person.family = soften_shouting(&person.family);
        if !are_bare_initials(&person.given) {
            person.given = soften_shouting(&person.given);
        }
    }
}

/// "JP" or "KC": initials without full stops.
fn are_bare_initials(given: &str) -> bool {
    given.len() <= 3
        && given
            .chars()
            .all(|ch| ch.is_ascii_uppercase() && !matches!(ch, 'A' | 'E' | 'I' | 'O' | 'U' | 'Y'))
}

fn soften_shouting(value: &str) -> String {
    let letters: Vec<char> = value.chars().filter(|ch| ch.is_alphabetic()).collect();
    if letters.len() < 2 || letters.iter().any(|ch| ch.is_lowercase()) || is_initials(value) {
        return value.to_string();
    }
    recase_name(value)
}

/// A name in capitals, with the first letter of each part kept as one.
fn recase_name(value: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for ch in value.chars() {
        if ch.is_alphabetic() {
            if inside {
                out.extend(ch.to_lowercase());
            } else {
                out.push(ch);
            }
            inside = true;
        } else {
            out.push(ch);
            // A combining accent belongs to the letter in front of it.
            let ends_the_part = ch.is_whitespace()
                || matches!(ch, '-' | '\u{2010}' | '\u{2011}' | '\'' | '\u{2019}' | '.');
            inside = inside && !ends_the_part;
        }
    }
    out
}

/// "S.R.", "S. R.", "K.w." and "J" are initials only.
fn is_initials(value: &str) -> bool {
    let runs: Vec<&str> = value
        .split(|ch: char| ch == '.' || ch.is_whitespace() || ch == '-')
        .filter(|run| !run.is_empty())
        .collect();
    !runs.is_empty() && runs.iter().all(|run| run.chars().count() == 1)
}

/// Initials as "S. R.": upper case, each followed by a full stop and a space.
fn format_initials(value: &str) -> String {
    if !is_initials(value) || !value.contains('.') {
        return value.to_string();
    }
    let mut out = Vec::new();
    let mut hyphen_next = false;
    let mut current = String::new();
    for ch in value.chars() {
        if ch.is_alphabetic() {
            if hyphen_next {
                current.push('-');
                hyphen_next = false;
            } else if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            current.extend(ch.to_uppercase());
            current.push('.');
        } else if ch == '-' {
            hyphen_next = true;
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out.join(" ")
}

fn unwrap_braces(value: &str) -> Option<String> {
    let trimmed = value.trim().trim_end_matches(',').trim();
    if trimmed.starts_with('{') && trimmed.ends_with('}') && trimmed.len() > 2 {
        Some(trimmed[1..trimmed.len() - 1].trim().to_string())
    } else {
        None
    }
}

fn text(value: &Value, key: &str) -> Option<String> {
    value
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn first_string(value: Option<&Value>) -> Option<String> {
    value
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .or_else(|| {
            value
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn crossref_year(message: &Value) -> Option<i32> {
    for key in ["issued", "published-print", "published-online", "published"] {
        if let Some(year) = message.get(key).and_then(year_from_date_parts) {
            return Some(year);
        }
    }
    None
}

fn year_from_date_parts(value: &Value) -> Option<i32> {
    let year = value
        .get("date-parts")
        .and_then(Value::as_array)?
        .first()?
        .as_array()?
        .first()?;
    let year = year.as_i64()?;
    if (1000..3000).contains(&year) {
        Some(year as i32)
    } else {
        None
    }
}

fn year_in_doi(doi: &str) -> Option<i32> {
    let chars: Vec<char> = doi.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        if chars[index].is_ascii_digit() {
            let start = index;
            while index < chars.len() && chars[index].is_ascii_digit() {
                index += 1;
            }
            if index - start == 4 {
                let token: String = chars[start..index].iter().collect();
                if let Ok(year) = token.parse::<i32>() {
                    if (1900..2100).contains(&year) {
                        return Some(year);
                    }
                }
            }
        } else {
            index += 1;
        }
    }
    None
}

fn rfc_number(doi: &str) -> Option<String> {
    let lower = doi.to_ascii_lowercase();
    let rest = lower.split("rfc").nth(1)?;
    let digits: String = rest
        .chars()
        .skip_while(|ch| !ch.is_ascii_digit())
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    if digits.is_empty() {
        None
    } else {
        Some(digits)
    }
}

fn chapter_from_doi(doi: &str) -> Option<String> {
    let (_, tail) = doi.rsplit_once('_')?;
    if !tail.is_empty() && tail.chars().all(|ch| ch.is_ascii_digit()) {
        Some(tail.trim_start_matches('0').to_string())
            .filter(|chapter| !chapter.is_empty())
            .or(Some("0".into()))
    } else {
        None
    }
}

fn arxiv_label(doi: &str) -> Option<String> {
    let lower = doi.to_ascii_lowercase();
    let id = lower
        .split("arxiv.")
        .nth(1)
        .or_else(|| lower.split("arxiv/").nth(1))?;
    let id = id.trim_matches(|ch: char| ch == '/' || ch.is_whitespace());
    if id.is_empty() {
        None
    } else {
        Some(format!("arXiv:{id}"))
    }
}

fn is_zenodo_doi(doi: &str) -> bool {
    doi.to_ascii_lowercase().starts_with("10.5281/zenodo.")
}

fn fold_ascii(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            'à' | 'á' | 'â' | 'ä' | 'ã' | 'å' | 'ā' => out.push('a'),
            'À' | 'Á' | 'Â' | 'Ä' | 'Ã' | 'Å' | 'Ā' => out.push('A'),
            'ç' | 'ć' | 'č' => out.push('c'),
            'Ç' | 'Ć' | 'Č' => out.push('C'),
            'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ě' => out.push('e'),
            'È' | 'É' | 'Ê' | 'Ë' | 'Ē' | 'Ě' => out.push('E'),
            'ì' | 'í' | 'î' | 'ï' | 'ī' => out.push('i'),
            'Ì' | 'Í' | 'Î' | 'Ï' | 'Ī' => out.push('I'),
            'ñ' | 'ń' | 'ň' => out.push('n'),
            'Ñ' | 'Ń' | 'Ň' => out.push('N'),
            'ò' | 'ó' | 'ô' | 'ö' | 'õ' | 'ø' | 'ō' => out.push('o'),
            'Ò' | 'Ó' | 'Ô' | 'Ö' | 'Õ' | 'Ø' | 'Ō' => out.push('O'),
            'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' => out.push('u'),
            'Ù' | 'Ú' | 'Û' | 'Ü' | 'Ū' | 'Ů' => out.push('U'),
            'ý' | 'ÿ' => out.push('y'),
            'Ý' => out.push('Y'),
            'ł' => out.push('l'),
            'Ł' => out.push('L'),
            'š' | 'ś' => out.push('s'),
            'Š' | 'Ś' => out.push('S'),
            'ž' | 'ź' | 'ż' => out.push('z'),
            'Ž' | 'Ź' | 'Ż' => out.push('Z'),
            'ř' => out.push('r'),
            'Ř' => out.push('R'),
            'ß' => out.push_str("ss"),
            'æ' => out.push_str("ae"),
            'Æ' => out.push_str("AE"),
            'œ' => out.push_str("oe"),
            'ð' | 'þ' => out.push('d'),
            other if other.is_ascii_alphanumeric() => out.push(other),
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::HashMap;

    fn bib_of(provider: Value) -> String {
        let stored = json!({"doi": provider.pointer("/crossref/DOI").and_then(|v| v.as_str()).or_else(|| provider.pointer("/datacite/doi").and_then(|v| v.as_str())).unwrap_or("")});
        let work = assemble(&stored, Some(&provider));
        render_works(&[work], &BibOptions::default())
    }

    #[test]
    fn stored_inbook_moves_its_container_into_booktitle() {
        let bib = render_stored_entries(&[json!({
            "entry_type": "inbook",
            "title": "Introduction to the kinetic Monte Carlo method",
            "authors": [{"family": "Voter", "given": "Arthur F."}],
            "year": 2007,
            "journal": "Radiation Effects in Solids",
            "pages": "1-23",
            "publisher": "Springer Netherlands",
            "citation_key": "voterIntroductionKineticMonte2007"
        })])
        .expect("citation keys");
        assert!(
            bib.contains("@inbook{voterIntroductionKineticMonte2007,"),
            "{bib}"
        );
        assert!(
            bib.contains("booktitle = {Radiation Effects in Solids}"),
            "{bib}"
        );
        assert!(!bib.contains("\n  journal = "), "{bib}");
        assert!(bib.contains("pages = {1--23}"), "{bib}");
    }

    #[test]
    fn proceedings_use_container_title_as_booktitle() {
        let bib = bib_of(json!({
            "crossref": {
                "type": "proceedings-article",
                "title": ["How to read floating point numbers accurately"],
                "container-title": ["Proceedings of the ACM SIGPLAN 1990 conference on Programming language design and implementation  - PLDI '90"],
                "event": {"name": "the ACM SIGPLAN 1990 conference", "acronym": "PLDI '90"},
                "publisher": "ACM Press",
                "page": "92-101",
                "DOI": "10.1145/93542.93557",
                "URL": "https://doi.org/10.1145/93542.93557",
                "author": [{"given": "William D.", "family": "Clinger"}],
                "issued": {"date-parts": [[1990]]}
            }
        }));
        assert!(bib.starts_with("@inproceedings{"), "{bib}");
        assert!(bib.contains("booktitle = {"), "{bib}");
        assert!(bib.contains("PLDI"), "{bib}");
        assert!(!bib.contains("\n  journal = "), "{bib}");
        assert!(bib.contains("publisher = {ACM Press}"), "{bib}");
        assert!(!bib.contains("url = {https://doi.org/"), "{bib}");
        assert!(bib.contains("clingerHowReadFloating1990"), "{bib}");
    }

    #[test]
    fn event_name_fills_booktitle_when_container_title_is_absent() {
        let bib = bib_of(json!({
            "crossref": {
                "type": "proceedings-article",
                "title": ["A talk"],
                "event": {"name": "Python in Science Conference"},
                "publisher": "SciPy",
                "DOI": "10.1/scipy",
                "author": [{"family": "Beckstein", "given": "Oliver"}],
                "issued": {"date-parts": [[2021]]}
            }
        }));
        assert!(
            bib.contains("booktitle = {{Python} in {Science} {Conference}}")
                || bib.contains("Python"),
            "{bib}"
        );
        assert!(bib.contains("booktitle = "), "{bib}");
        assert!(!bib.contains("booktitle = {SciPy}"), "{bib}");
    }

    #[test]
    fn journal_article_is_not_a_techreport_and_keeps_the_issue() {
        let bib = bib_of(json!({
            "crossref": {
                "type": "journal-article",
                "title": ["A climbing image nudged elastic band method for finding saddle points and minimum energy paths"],
                "container-title": ["The Journal of Chemical Physics"],
                "publisher": "AIP Publishing",
                "volume": "113",
                "issue": "22",
                "page": "9901-9904",
                "DOI": "10.1063/1.1329672",
                "URL": "https://doi.org/10.1063/1.1329672",
                "author": [
                    {"given": "Graeme", "family": "Henkelman"},
                    {"given": "Blas P.", "family": "Uberuaga"},
                    {"given": "Hannes", "family": "Jónsson"}
                ],
                "issued": {"date-parts": [[2000]]}
            }
        }));
        assert!(bib.starts_with("@article{"), "{bib}");
        assert!(bib.contains("number = {22}"), "{bib}");
        assert!(bib.contains("pages = {9901--9904}"), "{bib}");
        assert!(bib.contains("Jónsson") || bib.contains("Jonsson"), "{bib}");
    }

    #[test]
    fn an_article_number_keeps_the_stored_byline() {
        let stored = json!({
            "doi": "10.5555/synth.article-number",
            "entry_type": "techreport",
            "title": "Synthetic quartz note with Hessian mode labels",
            "authors": [{"family": "Pell", "given": "Ada"}],
            "journal": "Synthetic Journal",
            "pages": "qz707"
        });
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Synthetic quartz note with Hessian mode labels"],
                "container-title": ["Synthetic Journal"],
                "volume": "707",
                "article-number": "qz707",
                "DOI": "10.5555/synth.article-number",
                "URL": "https://doi.org/10.5555/synth.article-number",
                "author": [
                    {"given": "Ada", "family": "Pell"},
                    {"given": "Mira", "family": "Quinn"},
                    {"given": "Nóra", "family": "Løvstad"}
                ],
                "issued": {"date-parts": [[2026]]},
                "resource": {"primary": {"URL": "https://example.org/articles/10.5555/synth.article-number/full"}}
            }
        });
        let bib = render_works(
            &[assemble(&stored, Some(&provider))],
            &BibOptions::default(),
        );
        assert!(bib.starts_with("@article{"), "{bib}");
        assert!(bib.contains("Pell"), "{bib}");
        assert!(!bib.contains("Quinn"), "{bib}");
        assert!(
            !bib.contains("Løvstad") && !bib.contains("Lovstad"),
            "{bib}"
        );
        assert!(bib.contains("eid = {qz707}"), "{bib}");
        assert!(!bib.contains("qz707--qz707"), "{bib}");
        assert!(!bib.contains("number = {qz707}"), "{bib}");
        assert!(bib.contains("{Hessian}"), "{bib}");
        assert!(
            bib.contains("url = {https://example.org/articles/10.5555/synth.article-number/full}"),
            "{bib}"
        );
        assert!(!bib.contains("url = {https://doi.org/"), "{bib}");
        assert!(bib.contains("pellSyntheticQuartzNote2026"), "{bib}");
    }

    #[test]
    fn a_corpus_hit_keeps_its_title_and_authors_when_crossref_disagrees() {
        let stored = json!({
            "doi": "10.5555/corpus.merge.1",
            "title": "Curated OokCite Manuscript Title Alpha",
            "authors": [{"family": "Keeper", "given": "K."}],
            "date": {"year": 2024}
        });
        let provider = json!({
            "crossref": {
                "DOI": "10.5555/corpus.merge.1",
                "type": "journal-article",
                "title": ["Completely Different Crossref Paper Gamma"],
                "author": [
                    {"family": "Keeper", "given": "K."},
                    {"family": "Extra", "given": "E."}
                ],
                "container-title": ["Fixtures Weekly"],
                "issued": {"date-parts": [[2024]]}
            }
        });
        let corpus = merge_corpus_first(&stored, &provider);
        assert_eq!(corpus["title"], "Curated OokCite Manuscript Title Alpha");
        assert_eq!(corpus["authors"].as_array().unwrap().len(), 1);
        assert_eq!(corpus["authors"][0]["family"], "Keeper");
        // Export uses the same merge: a present title and byline stay.
        let exported = merge_provider_metadata(&stored, &provider);
        assert_eq!(exported["title"], "Curated OokCite Manuscript Title Alpha");
        assert_eq!(exported["authors"].as_array().unwrap().len(), 1);
        assert_eq!(exported["authors"][0]["family"], "Keeper");

        let empty = json!({"doi": "10.5555/corpus.merge.1", "title": "", "authors": []});
        let filled = merge_corpus_first(&empty, &provider);
        assert_eq!(filled["title"], "Completely Different Crossref Paper Gamma");
        assert_eq!(filled["authors"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn a_present_ookcite_title_and_author_list_survive_bibliography_merge() {
        let stored = json!({
            "doi": "10.5555/corpus.keep.1",
            "title": "Curated OokCite Manuscript Title Alpha",
            "authors": [{"family": "Keeper", "given": "K."}],
            "date": {"year": 2024}
        });
        let provider = json!({
            "crossref": {
                "DOI": "10.5555/corpus.keep.1",
                "type": "journal-article",
                "title": ["Completely Different Crossref Paper Gamma"],
                "author": [
                    {"family": "Keeper", "given": "K."},
                    {"family": "Extra", "given": "E."}
                ],
                "container-title": ["Fixtures Weekly"],
                "issued": {"date-parts": [[2024]]}
            }
        });
        let exported = merge_provider_metadata(&stored, &provider);
        assert_eq!(
            exported["title"], "Curated OokCite Manuscript Title Alpha",
            "a present OokCite title must not be replaced: {exported}"
        );
        assert_eq!(
            exported["authors"].as_array().unwrap().len(),
            1,
            "{exported}"
        );
        assert_eq!(exported["authors"][0]["family"], "Keeper");
    }

    #[test]
    fn article_number_is_eid_and_issue_is_number() {
        let bib = bib_of(json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Optimization methods for finding minimum energy paths"],
                "container-title": ["The Journal of Chemical Physics"],
                "volume": "128",
                "issue": "13",
                "article-number": "134106",
                "DOI": "10.1063/1.2841941",
                "URL": "https://doi.org/10.1063/1.2841941",
                "author": [{"given": "Daniel", "family": "Sheppard"}],
                "issued": {"date-parts": [[2008]]}
            }
        }));
        assert!(bib.contains("number = {13}"), "{bib}");
        assert!(bib.contains("eid = {134106}"), "{bib}");
        assert!(!bib.contains("134106--134106"), "{bib}");
        assert!(!bib.contains("pages = {134106}"), "{bib}");
    }

    #[test]
    fn book_chapter_is_an_incollection_with_chapter_and_pages() {
        let bib = bib_of(json!({
            "crossref": {
                "type": "book-chapter",
                "title": ["INTRODUCTION TO THE KINETIC MONTE CARLO METHOD"],
                "container-title": ["NATO Science Series", "Radiation Effects in Solids"],
                "publisher": "Springer Netherlands",
                "page": "1-23",
                "DOI": "10.1007/978-1-4020-5295-8_1",
                "URL": "https://doi.org/10.1007/978-1-4020-5295-8_1",
                "author": [{"given": "Arthur F.", "family": "Voter"}]
            }
        }));
        assert!(bib.starts_with("@incollection{"), "{bib}");
        assert!(
            bib.contains("booktitle = {Radiation Effects in Solids}"),
            "{bib}"
        );
        assert!(!bib.contains("NATO Science Series"), "{bib}");
        assert!(bib.contains("chapter = {1}"), "{bib}");
        assert!(bib.contains("pages = {1--23}"), "{bib}");
        // Title case is left to the style; only the names stay braced.
        assert!(bib.contains("Kinetic {Monte} {Carlo} Method"), "{bib}");
    }

    #[test]
    fn rfc_report_has_number_and_ietf_institution() {
        let bib = bib_of(json!({
            "crossref": {
                "type": "report",
                "title": ["The JavaScript Object Notation (JSON) Data Interchange Format"],
                "publisher": "RFC Editor",
                "DOI": "10.17487/rfc8259",
                "URL": "https://doi.org/10.17487/rfc8259",
                "editor": [{"given": "T.", "family": "Bray"}],
                "issued": {"date-parts": [[2017]]},
                "resource": {"primary": {"URL": "https://www.rfc-editor.org/info/rfc8259"}}
            }
        }));
        assert!(bib.starts_with("@techreport{"), "{bib}");
        assert!(bib.contains("number = {8259}"), "{bib}");
        assert!(bib.contains("institution = {IETF}"), "{bib}");
        assert!(bib.contains("author = {Bray, T.}"), "{bib}");
        assert!(bib.contains("{JavaScript}"), "{bib}");
        assert!(bib.contains("{JSON}"), "{bib}");
        assert!(bib.contains("brayJavascriptObjectNotation2017"), "{bib}");
        assert!(
            bib.contains("url = {https://www.rfc-editor.org/info/rfc8259}"),
            "{bib}"
        );
        assert!(!bib.contains("url = {https://doi.org/"), "{bib}");
    }

    #[test]
    fn preprint_is_misc_not_a_techreport() {
        let bib = bib_of(json!({
            "datacite": {
                "doi": "10.48550/arxiv.2510.21368",
                "types": {"resourceTypeGeneral": "Preprint"},
                "titles": [{"title": "Efficient Exploration of Chemical Kinetics"}],
                "creators": [{"name": "Goswami, Rohit", "givenName": "Rohit", "familyName": "Goswami", "nameType": "Personal"}],
                "publicationYear": 2025,
                "publisher": "arXiv"
            }
        }));
        assert!(bib.starts_with("@misc{"), "{bib}");
        assert!(!bib.contains("@techreport"), "{bib}");
        assert!(bib.contains("howpublished = {arXiv:2510.21368}"), "{bib}");
    }

    #[test]
    fn software_entry_is_configurable_and_zenodo_records_are_labeled() {
        let concept = json!({
            "datacite": {
                "doi": "10.5281/zenodo.18753567",
                "types": {"resourceTypeGeneral": "Software"},
                "titles": [{"title": "readcon-core: a CON/convel reader/writer with FFI bindings"}],
                "creators": [{"name": "Goswami, Rohit", "givenName": "Rohit", "familyName": "Goswami", "nameType": "Personal"}],
                "publicationYear": 2026,
                "version": "0.16.2",
                "publisher": "Zenodo",
                "relatedIdentifiers": [{"relationType": "HasVersion", "relatedIdentifier": "10.5281/zenodo.23264985"}]
            }
        });
        let version = json!({
            "datacite": {
                "doi": "10.5281/zenodo.23264985",
                "types": {"resourceTypeGeneral": "Software"},
                "titles": [{"title": "readcon-core: a CON/convel reader/writer with FFI bindings"}],
                "creators": [{"name": "Goswami, Rohit", "givenName": "Rohit", "familyName": "Goswami", "nameType": "Personal"}],
                "publicationYear": 2026,
                "version": "0.16.2",
                "publisher": "Zenodo",
                "relatedIdentifiers": [{"relationType": "IsVersionOf", "relatedIdentifier": "10.5281/zenodo.18753567"}]
            }
        });
        let concept_bib = bib_of(concept);
        assert!(concept_bib.starts_with("@software{"), "{concept_bib}");
        assert!(
            concept_bib.contains("note = {Zenodo concept DOI"),
            "{concept_bib}"
        );
        assert!(
            concept_bib.contains("doi = {10.5281/zenodo.18753567}"),
            "{concept_bib}"
        );
        assert!(!concept_bib.contains("\n  version = "), "{concept_bib}");
        assert!(concept_bib.contains("{CON}"), "{concept_bib}");
        assert!(concept_bib.contains("{FFI}"), "{concept_bib}");

        let version_bib = bib_of(version);
        assert!(
            version_bib.contains("note = {Zenodo version DOI; concept 10.5281/zenodo.18753567}"),
            "{version_bib}"
        );
        assert!(version_bib.contains("version = {0.16.2}"), "{version_bib}");

        let stored = json!({"doi": "10.5281/zenodo.18753567"});
        let provider = json!({
            "datacite": {
                "doi": "10.5281/zenodo.18753567",
                "types": {"resourceTypeGeneral": "Software"},
                "titles": [{"title": "readcon-core"}],
                "creators": [{"givenName": "Rohit", "familyName": "Goswami", "nameType": "Personal"}],
                "publicationYear": 2026,
                "publisher": "Zenodo",
                "relatedIdentifiers": [{"relationType": "HasVersion", "relatedIdentifier": "10.5281/zenodo.1"}]
            }
        });
        let misc = render_works(
            &[assemble(&stored, Some(&provider))],
            &BibOptions {
                software_as_misc: true,
                ..Default::default()
            },
        );
        assert!(misc.starts_with("@misc{"), "{misc}");
        assert!(misc.contains("howpublished = {Zenodo}"), "{misc}");
        assert!(misc.contains("note = {Software, all versions}"), "{misc}");
        assert!(!misc.contains("publisher"), "{misc}");
    }

    #[test]
    fn zenodo_logins_are_not_authors() {
        let bib = bib_of(json!({
            "datacite": {
                "doi": "10.5281/zenodo.18529495",
                "types": {"resourceTypeGeneral": "Software"},
                "titles": [{"title": "eOn"}],
                "creators": [
                    {"name": "Rohit Goswami", "familyName": "Rohit Goswami", "nameType": "Personal"},
                    {"name": "t-brink", "familyName": "t-brink", "nameType": "Personal"},
                    {"name": "satishskamath", "familyName": "satishskamath", "nameType": "Personal"}
                ],
                "publicationYear": 2026,
                "publisher": "Zenodo",
                "relatedIdentifiers": [{"relationType": "HasVersion", "relatedIdentifier": "10.5281/zenodo.1"}]
            }
        }));
        assert!(bib.contains("Goswami, Rohit"), "{bib}");
        assert!(!bib.contains("t-brink"), "{bib}");
        assert!(!bib.contains("satishskamath"), "{bib}");
        assert!(bib.contains("Zenodo concept DOI"), "{bib}");
    }

    #[test]
    fn a_hyphenated_or_lowercase_surname_is_not_a_login() {
        let bib = bib_of(json!({
            "datacite": {
                "doi": "10.5281/zenodo.18529496",
                "types": {"resourceTypeGeneral": "Software"},
                "titles": [{"title": "eOn"}],
                "creators": [
                    {"name": "García-López, María", "givenName": "María", "familyName": "García-López", "nameType": "Personal"},
                    {"name": "Al-Kindi", "familyName": "Al-Kindi", "nameType": "Personal"},
                    {"name": "brink, Tobias", "givenName": "Tobias", "familyName": "brink", "nameType": "Personal"},
                    {"name": "foo-bar", "nameType": "Personal"},
                    {"name": "user_12", "familyName": "user_12", "nameType": "Personal"},
                    {"name": "Octo7", "familyName": "Octo7", "nameType": "Personal"}
                ],
                "publicationYear": 2026,
                "publisher": "Zenodo"
            }
        }));
        assert!(
            bib.contains("author = {García-López, María and Al-Kindi and brink, Tobias}"),
            "{bib}"
        );
    }

    #[test]
    fn a_person_with_the_word_and_stays_one_author() {
        let bib = render_stored_entries(&[json!({
            "title": "Soil map",
            "authors": [
                {"family": "Food and Agriculture Organization"},
                {"family": "Lopez AND Smith", "given": "A."},
                {"family": "Pell", "given": "Ada and Bo"},
                {"family": "Anderson", "given": "Sandy"}
            ]
        })])
        .expect("citation keys");
        assert!(
            bib.contains(
                "author = {{Food and Agriculture Organization} and {Lopez AND Smith}, A. \
                 and Pell, {Ada and Bo} and Anderson, Sandy}"
            ),
            "{bib}"
        );
    }

    #[test]
    fn stored_people_are_kept_and_cleared_people_stay_away() {
        let provider = json!({
            "crossref": {
                "type": "book-chapter",
                "title": ["Quartz"],
                "container-title": ["Minerals"],
                "DOI": "10.5555/synth.people",
                "author": [{"family": "Quinn", "given": "Mira"}],
                "editor": [{"family": "Løvstad", "given": "Nóra"}]
            }
        });
        let render = |stored: Value| {
            render_works(
                &[assemble(&stored, Some(&provider))],
                &BibOptions::default(),
            )
        };
        let doi = "10.5555/synth.people";
        let editor = json!([{"family": "Smith", "given": "A."}]);
        for name in ["editor", "editors"] {
            let mut stored = json!({"doi": doi});
            stored[name] = editor.clone();
            let bib = render(stored);
            assert!(bib.contains("author = {Quinn, Mira}"), "{name}: {bib}");
            assert!(bib.contains("editor = {Smith, A.}"), "{name}: {bib}");
        }
        let bib = render(json!({"doi": doi, "author": [{"family": "Pell", "given": "Ada"}]}));
        assert!(bib.contains("author = {Pell, Ada}"), "{bib}");
        assert!(bib.contains("editor = {Løvstad, Nóra}"), "{bib}");
        for name in ["author", "authors"] {
            let bib = render(json!({"doi": doi, "authors": [], "user_fields": [name]}));
            assert!(!bib.contains("author ="), "{name}: {bib}");
        }
        let bib = render(json!({"doi": doi, "user_fields": ["editors"]}));
        assert!(!bib.contains("editor ="), "{bib}");

        // A volume with editors only takes the caller's list for them.
        let volume = json!({
            "crossref": {
                "type": "book",
                "title": ["Minerals"],
                "DOI": doi,
                "editor": [{"family": "Løvstad", "given": "Nóra"}]
            }
        });
        let stored = json!({"doi": doi, "editor": editor});
        let bib = render_works(&[assemble(&stored, Some(&volume))], &BibOptions::default());
        assert!(bib.contains("editor = {Smith, A.}"), "{bib}");
        assert!(!bib.contains("author ="), "{bib}");
        assert!(!bib.contains("Løvstad"), "{bib}");
    }

    #[test]
    fn every_record_gets_its_own_entry_type() {
        let ris_of = |entry_type: &Value| {
            render_single_ris("", &json!({"title": "A work", "entry_type": entry_type}))
        };
        for (kind, bib_type, ris_type) in [
            ("journal-article", "article", "JOUR"),
            ("proceedings-article", "inproceedings", "CPAPER"),
            ("proceedings", "proceedings", "CONF"),
            ("monograph", "book", "BOOK"),
            ("edited-book", "book", "BOOK"),
            ("reference-book", "book", "BOOK"),
            ("book-section", "incollection", "CHAP"),
            ("reference-entry", "incollection", "CHAP"),
            ("report-component", "techreport", "RPRT"),
            ("dissertation", "phdthesis", "THES"),
            ("standard", "misc", "STAND"),
            ("dataset", "misc", "DATA"),
            ("posted-content", "misc", "UNPD"),
            ("component", "misc", "GEN"),
        ] {
            let bib = bib_of(json!({"crossref": {"type": kind, "title": ["A work"]}}));
            assert!(bib.starts_with(&format!("@{bib_type}{{")), "{kind}: {bib}");
            let ris = ris_of(&json!(kind));
            assert!(
                ris.starts_with(&format!("TY  - {ris_type}\n")),
                "{kind}: {ris}"
            );
        }
        // The server has eleven names of its own and writes any other as an object.
        for (stored, bib_type, ris_type) in [
            (json!("Article"), "article", "JOUR"),
            (json!("InCollection"), "incollection", "CHAP"),
            (json!("Thesis"), "phdthesis", "THES"),
            (json!("Webpage"), "misc", "ELEC"),
            (json!({"Other": "manual"}), "manual", "GEN"),
            (json!({"Other": "misc"}), "misc", "GEN"),
            (json!({"Other": "proceedings"}), "proceedings", "CONF"),
            (json!({"Other": "preprint"}), "misc", "UNPD"),
        ] {
            let ris = ris_of(&stored);
            assert!(
                ris.starts_with(&format!("TY  - {ris_type}\n")),
                "{stored}: {ris}"
            );
            let record = json!({"title": "A work", "entry_type": stored});
            let bib = render_stored_entries(&[record]).expect("citation keys");
            assert!(
                bib.starts_with(&format!("@{bib_type}{{")),
                "{stored}: {bib}"
            );
        }
    }

    #[test]
    fn an_edited_volume_names_its_editors_and_a_thesis_its_school() {
        let edited = |kind: &str| {
            bib_of(json!({"crossref": {
                "type": kind,
                "title": ["Minerals"],
                "editor": [{"given": "Ada", "family": "Pell"}]
            }}))
        };
        for kind in ["edited-book", "proceedings", "book-chapter"] {
            let bib = edited(kind);
            assert!(bib.contains("editor = {Pell, Ada}"), "{kind}: {bib}");
            assert!(!bib.contains("author ="), "{kind}: {bib}");
        }
        // `@misc` has no editor.
        let bib = edited("posted-content");
        assert!(bib.contains("author = {Pell, Ada}"), "{bib}");
        assert!(!bib.contains("editor ="), "{bib}");

        let thesis = json!({
            "title": "A thesis",
            "entry_type": "Thesis",
            "publisher": "University of R&amp;D"
        });
        let bib = render_stored_entries(std::slice::from_ref(&thesis)).expect("citation keys");
        assert!(bib.contains(r"school = {University of R\&D}"), "{bib}");
        assert!(!bib.contains("publisher ="), "{bib}");
        let mut named = thesis;
        named["school"] = json!("Own School");
        named["user_fields"] = json!(["school"]);
        let bib = render_stored_entries(&[named]).expect("citation keys");
        assert!(bib.contains("school = {Own School}"), "{bib}");
        assert_eq!(bib.matches("school =").count(), 1, "{bib}");
    }

    #[test]
    fn a_merge_keeps_the_parts_of_a_name() {
        let stored = json!({
            "doi": "10.5555/synth.parts",
            "title": "Continuity",
            "authors": [
                {"family": "Waals", "given": "Johannes", "prefix": "van der", "suffix": "Jr."},
                {"family": "Pell", "given": "Ada", "prefix": "Prof. Dr."}
            ],
            "editors": [{"family": "Smith", "given": "A."}]
        });
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Continuity"],
                "DOI": "10.5555/synth.parts",
                "author": [{"family": "Waals", "given": "J."}]
            }
        });
        let merged = merge_corpus_first(&stored, &provider);
        assert_eq!(merged["authors"][0], stored["authors"][0], "{merged}");
        assert_eq!(
            merged["authors"][1],
            json!({"family": "Pell", "given": "Ada"}),
            "{merged}"
        );
        assert_eq!(merged["editors"], stored["editors"], "{merged}");
        let bib = render_stored_entries(std::slice::from_ref(&merged)).expect("citation keys");
        assert!(
            bib.contains("author = {van der Waals, Jr., Johannes and Pell, Ada}"),
            "{bib}"
        );
        let ris = render_single_ris("10.5555/synth.parts", &merged);
        assert!(
            ris.contains("AU  - van der Waals, Johannes, Jr.\nAU  - Pell, Ada\n"),
            "{ris}"
        );
    }

    #[test]
    fn a_name_in_capitals_keeps_a_capital_in_every_part() {
        for (shouted, name) in [
            ("GARCÍA LÓPEZ", "García López"),
            ("GARCI\u{301}A-LO\u{301}PEZ", "Garci\u{301}a-Lo\u{301}pez"),
            ("O'BRIEN", "O'Brien"),
            ("D\u{2019}ANGELO", "D\u{2019}Angelo"),
            ("LI", "Li"),
            ("McDONALD", "McDONALD"),
            ("S.R.", "S.R."),
        ] {
            assert_eq!(soften_shouting(shouted), name);
        }
        let mut people = vec![Person {
            family: "PERDEW".into(),
            given: "JP".into(),
            ..Default::default()
        }];
        soften_people(&mut people);
        assert_eq!(people[0].family, "Perdew");
        assert_eq!(people[0].given, "JP");
    }

    #[test]
    fn organisation_author_is_a_braced_literal() {
        let stored = json!({
            "title": "IEEE Standard for Floating-Point Arithmetic",
            "authors": [{"family": "{IEEE Computer Society}"}],
            "date": {"year": 2019},
            "doi": "10.1109/ieeestd.2019.8766229",
            "entry_type": "misc"
        });
        let bib = render_stored_entries(&[stored]).expect("citation keys");
        let author = bib.lines().find(|line| line.contains("author = ")).unwrap();
        assert!(author.contains("{{IEEE Computer Society}}"), "{author}");
        assert!(!author.contains("}}, {"), "{author}");
        assert!(
            bib.contains("ieeecomputersocietyIeeeStandardFloatingpoint2019"),
            "{bib}"
        );
    }

    #[test]
    fn custom_citation_key_is_kept() {
        let stored = json!({
            "title": "A paper",
            "authors": [{"family": "Goswami", "given": "Rohit"}],
            "date": {"year": 2026},
            "doi": "10.1/custom",
            "citation_key": "myCustomKey",
            "entry_type": "article",
            "journal": "MethodsX"
        });
        let first = render_stored_entries(std::slice::from_ref(&stored)).expect("citation keys");
        let second = render_stored_entries(&[stored]).expect("citation keys");
        assert_eq!(first, second);
        assert!(first.contains("@article{myCustomKey,"), "{first}");
    }

    #[test]
    fn caller_authors_win_when_they_were_edited() {
        let stored = json!({
            "doi": "10.5555/synth.caller-authors",
            "authors": [{"family": "Pell", "given": "Ada"}],
            "user_fields": ["authors"]
        });
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Synthetic quartz note"],
                "container-title": ["Synthetic Journal"],
                "DOI": "10.5555/synth.caller-authors",
                "author": [
                    {"given": "Ada", "family": "Pell"},
                    {"given": "Mira", "family": "Quinn"}
                ],
                "issued": {"date-parts": [[2026]]}
            }
        });
        let bib = render_works(
            &[assemble(&stored, Some(&provider))],
            &BibOptions::default(),
        );
        assert!(!bib.contains("Quinn"), "{bib}");
        assert!(bib.contains("Pell, Ada"), "{bib}");
    }

    #[test]
    fn entities_and_title_markup_are_cleaned() {
        let bib = bib_of(json!({
            "crossref": {
                "type": "journal-article",
                "title": ["P\n                    <scp>ACKMOL</scp>\n                    : A package for building initial configurations"],
                "container-title": ["Computing in Science &amp; Engineering"],
                "DOI": "10.1002/jcc.21224",
                "author": [{"given": "S.R.", "family": "Bahn"}, {"given": "K.W.", "family": "Jacobsen"}]
            }
        }));
        assert!(
            bib.contains("title = {{PACKMOL}: A package for building initial configurations}"),
            "{bib}"
        );
        assert!(
            bib.contains(r"journal = {Computing in Science \& Engineering}"),
            "{bib}"
        );
        assert!(
            bib.contains("author = {Bahn, S. R. and Jacobsen, K. W.}"),
            "{bib}"
        );

        let bib = bib_of(json!({
            "crossref": {
                "type": "journal-article",
                "title": ["<tt>metatensor</tt>\n   and\n   <tt>metatomic</tt>\n   : Foundational libraries"],
                "DOI": "10.1063/5.0304911"
            }
        }));
        assert!(
            bib.contains("title = {{metatensor} and {metatomic}: Foundational libraries}"),
            "{bib}"
        );

        let bib = bib_of(json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Efficient iterative schemes for\n   <i>ab initio</i>\n   total-energy calculations"],
                "DOI": "10.1103/physrevb.54.11169"
            }
        }));
        assert!(
            bib.contains(
                "title = {Efficient iterative schemes for ab initio total-energy calculations}"
            ),
            "{bib}"
        );
    }

    #[test]
    fn a_less_than_sign_is_text() {
        for (raw, text) in [
            (
                "Order at T &lt; 10 K and P &gt; 5 GPa",
                "Order at T < 10 K and P > 5 GPa",
            ),
            ("Clusters with n<N and N>10", "Clusters with n<N and N>10"),
            (
                "Gaps <mml:math><mml:mi>x</mml:mi><mml:mo>&lt;</mml:mo><mml:mn>2</mml:mn></mml:math>",
                "Gaps x<2",
            ),
            (
                r#"The <a href="https://example.org">phase</a> of < i >ice< /i ><br/>"#,
                "The phase of ice",
            ),
            ("<!-- note --><tt>ase</tt> tools", "{ase} tools"),
        ] {
            assert_eq!(clean_text(raw), text, "{raw}");
        }
    }

    #[test]
    fn long_markup_is_cleaned_in_linear_time() {
        let limit = std::time::Duration::from_secs(10);
        let names = finish_within(limit, || clean_text(&"<code>a</code>".repeat(100_000)));
        assert_eq!(names, "{a}".repeat(100_000));
        for (raw, text) in [("<", "<".repeat(200_000)), ("<>", "<>".repeat(200_000))] {
            let cleaned = finish_within(limit, move || clean_text(&raw.repeat(200_000)));
            assert_eq!(cleaned, text);
        }
    }

    #[test]
    fn accented_initials_are_tex_accents() {
        assert_eq!(tex_initial_letters("Ádám"), "{\\'A}dám");
        assert_eq!(tex_initial_letters("Jean-Éric"), "Jean-{\\'E}ric");
        assert_eq!(tex_initial_letters("Vilhjálmur"), "Vilhjálmur");
        assert_eq!(tex_initial_letters("Ö. R."), "{\\\"O}. R.");
    }

    #[test]
    fn dashes_and_spaces_are_normalised() {
        assert_eq!(clean_name("Michaud\u{2010}Agrawal"), "Michaud-Agrawal");
        assert_eq!(
            clean_text("LAMMPS - a flexible tool"),
            "LAMMPS -- a flexible tool"
        );
        assert_eq!(
            clean_text("environment\u{2014}a library, OVITO\u{2013}the tool"),
            "environment---a library, OVITO--the tool"
        );
        assert_eq!(clean_text("Michaud\u{2010}Agrawal"), "Michaud-Agrawal");
        assert_eq!(
            clean_text("implementation  - PLDI '90"),
            "implementation -- PLDI '90"
        );
        assert_eq!(clean_text("a ( b ) , c &#x2013; d"), "a (b), c -- d");
        assert_eq!(clean_text("R&D & more"), "R&D & more");
    }

    #[test]
    fn title_case_is_left_to_the_style_and_names_stay_braced() {
        assert_eq!(
            display_title("Nudged Elastic Band Method Using Energy-Weighted Springs with Gaussian Process Regression"),
            "Nudged Elastic Band Method Using Energy-Weighted Springs with {Gaussian} Process Regression"
        );
        assert_eq!(
            display_title("Reaction-rate theory: fifty years after Kramers"),
            "Reaction-rate theory: fifty years after {Kramers}"
        );
        assert_eq!(
            display_title(
                "Python Materials Genomics (pymatgen): A robust, open-source python library"
            ),
            "Python {Materials} {Genomics} (pymatgen): A robust, open-source {Python} library"
        );
        assert_eq!(
            display_title("IEEE Standard for Floating-Point Arithmetic"),
            "{IEEE} Standard for Floating-Point Arithmetic"
        );
        assert_eq!(
            display_title("Updating quasi-Newton matrices with limited storage"),
            "Updating {quasi-Newton} matrices with limited storage"
        );
        // Caller braces are copied unchanged.
        assert_eq!(
            display_title("The {JavaScript Object Notation (JSON)} Data Interchange Format"),
            "The {JavaScript Object Notation (JSON)} Data Interchange Format"
        );
    }

    #[test]
    fn a_formula_and_a_command_in_a_title_are_copied() {
        for (title, printed) in [
            (
                r"Constraints on $\Lambda$CDM cosmology",
                r"Constraints on $\Lambda${CDM} cosmology",
            ),
            (
                r"A 3 \AA resolution structure",
                r"A 3 \AA resolution structure",
            ),
            (
                r"STRUCTURE AT 3 \AA RESOLUTION",
                r"Structure at 3 \AA Resolution",
            ),
        ] {
            assert_eq!(display_title(title), printed);
        }
    }

    #[test]
    fn a_command_from_a_record_is_printed_and_not_obeyed() {
        let bib = bib_of(json!({
            "crossref": {
                "type": "journal-article",
                "title": [r"Decay of $\Lambda$ baryons \input{/etc/passwd}"],
                "container-title": [r"Letters \write18{id}"],
                "DOI": r"10.5555/a\input{b}",
                "volume": r"\input{c}",
                "issue": r"\input{d}",
                "page": r"\input{e}",
                "author": [{"family": r"\input{f}", "given": r"\input{g}"}]
            }
        }));
        for command in [r"\input", r"\write"] {
            assert!(!bib.contains(command), "{command}: {bib}");
        }
        for field in [
            r"title = {Decay of $\Lambda$ baryons \textbackslash{}input{/etc/passwd}}",
            r"volume = {\textbackslash{}input{c}}",
            r"doi = {10.5555/a%5Cinput{b}}",
        ] {
            assert!(bib.contains(field), "{field}: {bib}");
        }
    }

    #[test]
    fn a_title_in_capitals_keeps_its_short_forms() {
        for (shouted, title) in [
            ("HIV NMR STUDY", "{HIV} {NMR} Study"),
            (
                "COVID-19 VACCINES AND THE SARS-COV-2 SPIKE",
                "{COVID-19} Vaccines and the {SARS-CoV-2} Spike",
            ),
            (
                "DFT/MD SIMULATION OF H2O ON PT(111) SURFACES",
                "{DFT}/{MD} Simulation of {H2O} on Pt(111) Surfaces",
            ),
            (
                "X-RAY DIFFRACTION IN THE 21ST CENTURY",
                "X-ray Diffraction in the 21st Century",
            ),
            (
                "SCHRÖDINGER'S EQUATION, PART II: VITAMIN C VS. A",
                "Schrödinger's Equation, Part {II}: Vitamin C vs. A",
            ),
            ("STATE-OF-THE-ART METHODS", "State-of-the-art Methods"),
            ("DON'T PANIC", "Don't Panic"),
        ] {
            assert_eq!(display_title(shouted), title);
        }
    }

    #[test]
    fn article_number_can_go_to_pages_or_note() {
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Optimization methods for finding minimum energy paths"],
                "container-title": ["The Journal of Chemical Physics"],
                "volume": "128",
                "issue": "13",
                "article-number": "134106",
                "DOI": "10.1063/1.2841941"
            }
        });
        let work = assemble(&json!({"doi": "10.1063/1.2841941"}), Some(&provider));
        let render = |eid_as| {
            render_works(
                std::slice::from_ref(&work),
                &BibOptions {
                    eid_as,
                    ..Default::default()
                },
            )
        };
        let eid = render(EidPlacement::Eid);
        assert!(
            eid.contains("eid = {134106}") && !eid.contains("pages"),
            "{eid}"
        );
        let pages = render(EidPlacement::Pages);
        assert!(
            pages.contains("pages = {134106}") && !pages.contains("eid ="),
            "{pages}"
        );
        let note = render(EidPlacement::Note);
        assert!(
            note.contains("note = {Article 134106}") && !note.contains("eid ="),
            "{note}"
        );
        assert_eq!(EidPlacement::parse("PAGES"), EidPlacement::Pages);
        assert_eq!(EidPlacement::parse("anything"), EidPlacement::Eid);
    }

    #[test]
    fn local_clear_removes_provider_fields() {
        use crate::overrides::CollectionOverrides;
        use crate::tool_args::UpdateEntryMetadataArgs;
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Packmol"],
                "author": [{"given": "L.", "family": "Martinez"}],
                "container-title": ["Journal of Computational Chemistry"],
                "issued": {"date-parts": [[2009, 3]]},
                "volume": "30",
                "DOI": "10.1002/jcc.21224",
                "URL": "https://example.org/landing"
            }
        });
        let mut store = CollectionOverrides::new("paper");
        store.record(
            "doi:10.1002/jcc.21224".into(),
            &UpdateEntryMetadataArgs {
                collection: "paper".into(),
                entry_id: "e1".into(),
                clear: Some(vec!["year".into(), "volume".into(), "url".into()]),
                ..Default::default()
            },
        );
        let mut entries = vec![
            json!({"id": "e1", "metadata": {"doi": "10.1002/jcc.21224", "date": {"year": 2009}}}),
        ];
        store.apply_to_entries(&mut entries);
        let bib = render_works(
            &[assemble(&entries[0]["metadata"], Some(&provider))],
            &BibOptions::default(),
        );
        assert!(bib.contains("journal = {"), "{bib}");
        assert!(!bib.contains("year ="), "{bib}");
        assert!(!bib.contains("volume ="), "{bib}");
        assert!(!bib.contains("url ="), "{bib}");
    }

    #[test]
    fn local_override_wins_over_the_provider_record() {
        use crate::overrides::{apply, EntryOverride};
        let provider = json!({
            "crossref": {
                "type": "report",
                "title": ["The JavaScript Object Notation (JSON) Data Interchange Format"],
                "author": [{"given": "Tim", "family": "Bray"}],
                "editor": [{"given": "T.", "family": "Bray"}],
                "publisher": "RFC Editor",
                "DOI": "10.17487/rfc8259",
                "URL": "https://www.rfc-editor.org/info/rfc8259"
            }
        });
        let mut ov = EntryOverride::default();
        ov.fields.insert("url".into(), None);
        ov.fields
            .insert("citation_key".into(), Some("brayJson2017".into()));
        ov.fields
            .insert("entry_type".into(), Some("techreport".into()));
        ov.editor = Some(Vec::new());
        let stored = apply(&json!({"doi": "10.17487/rfc8259"}), &ov);
        let bib = render_works(
            &[assemble(&stored, Some(&provider))],
            &BibOptions::default(),
        );
        assert!(bib.starts_with("@techreport{brayJson2017,"), "{bib}");
        assert!(!bib.contains("editor"), "{bib}");
        assert!(!bib.contains("url ="), "{bib}");
        assert!(bib.contains("number = {8259}"), "{bib}");

        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Software citation principles"],
                "author": [{"given": "Arfon M.", "family": "Smith"}, {"name": "FORCE11 Software Citation Working Group"}],
                "DOI": "10.7717/peerj-cs.86"
            }
        });
        let ov = EntryOverride {
            authors: Some(vec![
                json!({"family": "Smith", "given": "Arfon M."}),
                json!({"family": "FORCE11 Software Citation Working Group", "literal": true}),
            ]),
            ..Default::default()
        };
        let stored = apply(&json!({"doi": "10.7717/peerj-cs.86"}), &ov);
        let bib = render_works(
            &[assemble(&stored, Some(&provider))],
            &BibOptions::default(),
        );
        assert!(
            bib.contains(
                "author = {Smith, Arfon M. and {FORCE11 Software Citation Working Group}}"
            ),
            "{bib}"
        );
    }

    #[test]
    fn caller_set_fields_map_unicode_hyphens_to_ascii() {
        use crate::overrides::{apply, EntryOverride};
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Original Title"],
                "author": [{"given": "Naveen", "family": "Michaud-Agrawal"}],
                "DOI": "10.5555/hyphens"
            }
        });
        let mut ov = EntryOverride::default();
        ov.fields.insert(
            "title".into(),
            Some("Free\u{2010}energy and non\u{2011}local springs".into()),
        );
        ov.fields
            .insert("pages".into(), Some("10\u{2010}20".into()));
        ov.fields
            .insert("note".into(), Some("Pre\u{2011}release note".into()));
        ov.fields.insert(
            "keywords".into(),
            Some("coarse\u{2010}grained, non\u{2011}adiabatic".into()),
        );
        let stored = apply(&json!({"doi": "10.5555/hyphens"}), &ov);
        let bib = render_works(
            &[assemble(&stored, Some(&provider))],
            &BibOptions::default(),
        );
        assert!(
            bib.contains("title = {Free-energy and non-local springs}"),
            "{bib}"
        );
        assert!(bib.contains("pages = {10-20}"), "{bib}");
        assert!(bib.contains("note = {Pre-release note}"), "{bib}");
        assert!(
            bib.contains("keywords = {coarse-grained, non-adiabatic}"),
            "{bib}"
        );
        assert!(!bib.contains('\u{2010}'), "{bib}");
        assert!(!bib.contains('\u{2011}'), "{bib}");
    }

    #[test]
    fn readcon_fixture_renders_clean_text() {
        let providers: HashMap<String, Value> =
            serde_json::from_str(include_str!("../tests/fixtures/providers.json")).unwrap();
        let mut dois: Vec<&String> = providers.keys().collect();
        dois.sort();
        let works: Vec<Work> = dois
            .iter()
            .map(|doi| assemble(&json!({"doi": doi}), Some(&providers[*doi])))
            .collect();
        let options = BibOptions {
            software_as_misc: true,
            eid_as: EidPlacement::Pages,
            ..BibOptions::default()
        };
        let exported = render_works(&works, &options);
        for entry in split_entries(&exported) {
            for line in entry.lines().skip(1) {
                let line = line.trim();
                if line == "}" || line.is_empty() {
                    continue;
                }
                assert!(
                    line.contains(" = {"),
                    "field broken over lines: {line}\n{entry}"
                );
                assert!(!line.contains("&amp;"), "{entry}");
                assert!(!line.contains('<'), "{entry}");
                assert!(!line.contains("  "), "{entry}");
                assert!(!line.contains(" - "), "{entry}");
                assert!(!line.starts_with("eid ="), "{entry}");
            }
            if entry.contains("howpublished = {Zenodo}") {
                assert!(entry.contains("note = {Software, "), "{entry}");
            }
        }
    }

    #[test]
    fn round_trip_of_the_readcon_bibliography() {
        let bib_src = include_str!("../tests/fixtures/sample-bibliography.bib");
        let providers: HashMap<String, Value> =
            serde_json::from_str(include_str!("../tests/fixtures/providers.json")).unwrap();
        let mut dois = Vec::new();
        for line in bib_src.lines() {
            let trimmed = line.trim();
            if let Some(rest) = trimmed.strip_prefix("doi = {") {
                let doi = rest.trim_end_matches(',').trim_end_matches('}').trim();
                if !doi.is_empty() {
                    dois.push(doi.to_string());
                }
            }
        }
        assert_eq!(dois.len(), 102);
        let works: Vec<Work> = dois
            .iter()
            .map(|doi| {
                let provider = providers
                    .get(doi)
                    .unwrap_or_else(|| panic!("missing {doi}"));
                assemble(&json!({"doi": doi}), Some(provider))
            })
            .collect();
        let exported = render_works(&works, &BibOptions::default());
        let entries = split_entries(&exported);
        assert_eq!(entries.len(), 102, "one entry per DOI");
        for (doi, work) in dois.iter().zip(works.iter()) {
            let entry = entries
                .iter()
                .find(|entry| {
                    entry
                        .to_ascii_lowercase()
                        .contains(&format!("doi = {{{doi}}}").to_ascii_lowercase())
                })
                .unwrap_or_else(|| panic!("missing entry for {doi}\n{exported}"));
            let provider = &providers[doi];
            if let Some(message) = provider.get("crossref") {
                let kind = message.get("type").and_then(Value::as_str).unwrap_or("");
                match kind {
                    "journal-article" => {
                        assert!(entry.starts_with("@article{"), "{doi}: {entry}");
                        assert!(entry.contains("journal = {"), "{doi}");
                    }
                    "proceedings-article" => {
                        assert!(entry.starts_with("@inproceedings{"), "{doi}: {entry}");
                        assert!(entry.contains("booktitle = {"), "{doi}: {entry}");
                        assert!(!entry.contains("\n  journal = "), "{doi}: {entry}");
                        let publisher = message
                            .get("publisher")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !publisher.is_empty() {
                            assert!(
                                !entry.contains(&format!("booktitle = {{{publisher}}}")),
                                "{doi}"
                            );
                        }
                    }
                    "book-chapter" => {
                        assert!(entry.starts_with("@incollection{"), "{doi}: {entry}");
                        assert!(entry.contains("booktitle = {"), "{doi}");
                        assert!(entry.contains("chapter = {"), "{doi}: {entry}");
                        assert!(entry.contains("pages = {"), "{doi}: {entry}");
                    }
                    "report" => {
                        assert!(entry.starts_with("@techreport{"), "{doi}: {entry}");
                        if doi.to_ascii_lowercase().contains("rfc") {
                            assert!(entry.contains("institution = {IETF}"), "{doi}: {entry}");
                            assert!(entry.contains("number = {"), "{doi}: {entry}");
                        }
                    }
                    "standard" => {
                        assert!(entry.starts_with("@misc{"), "{doi}: {entry}");
                        let author = entry
                            .lines()
                            .find(|line| line.contains("author = "))
                            .unwrap();
                        assert!(author.contains("{{") && author.contains("}}"), "{author}");
                        assert!(!author.contains("}}, {"), "{author}");
                    }
                    other => panic!("unexpected crossref type {other} for {doi}"),
                }
                if let Some(issue) = message.get("issue").and_then(Value::as_str) {
                    assert!(
                        entry.contains(&format!("number = {{{issue}}}")),
                        "{doi}: {entry}"
                    );
                }
                let page = message.get("page");
                if page.is_none() || page.is_some_and(Value::is_null) {
                    if let Some(article) = message.get("article-number").and_then(Value::as_str) {
                        assert!(
                            entry.contains(&format!("eid = {{{article}}}")),
                            "{doi}: {entry}"
                        );
                        assert!(!entry.contains(&format!("{article}--{article}")), "{doi}");
                    }
                }
            } else if let Some(attrs) = provider.get("datacite") {
                let general = attrs
                    .pointer("/types/resourceTypeGeneral")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if general == "Software" {
                    assert!(entry.starts_with("@software{"), "{doi}: {entry}");
                    if is_zenodo_doi(doi) {
                        assert!(
                            entry.contains("Zenodo concept DOI")
                                || entry.contains("Zenodo version DOI"),
                            "{doi}: {entry}"
                        );
                    }
                } else if general == "Preprint" {
                    assert!(entry.starts_with("@misc{"), "{doi}: {entry}");
                    assert!(entry.contains("howpublished = {arXiv:"), "{doi}: {entry}");
                }
            }
            assert!(!entry.contains("url = {https://doi.org/"), "{doi}: {entry}");
            assert!(!entry.contains("url = {http://doi.org/"), "{doi}: {entry}");
            let _ = work;
        }
        let again = render_works(
            &dois
                .iter()
                .map(|doi| assemble(&json!({"doi": doi}), Some(&providers[doi])))
                .collect::<Vec<_>>(),
            &BibOptions::default(),
        );
        assert_eq!(exported, again, "keys and fields stay stable");
    }

    #[test]
    fn a_server_rendered_title_turns_an_em_dash_into_tex() {
        let bib = render_stored_entries(&[json!({
            "entry_type": "article",
            "title": "Quartz\u{2014}An efficient synthetic format",
            "citation_key": "quartzFmt2017"
        })])
        .expect("citation keys");
        assert!(bib.contains("Quartz---"), "{bib}");
        assert!(!bib.contains('\u{2014}'), "{bib}");
    }

    #[test]
    fn a_locked_howpublished_url_keeps_its_underscore() {
        let bib = render_stored_entries(&[json!({
            "entry_type": "misc",
            "title": "Nimbus Documentation",
            "citation_key": "nimbusHowtoLattice2026",
            "howpublished": "\\url{https://example.org/Howto_lattice.html}",
            "user_fields": ["howpublished"]
        })])
        .expect("citation keys");
        assert!(
            bib.contains(r"howpublished = {\url{https://example.org/Howto_lattice.html}}"),
            "{bib}"
        );
        assert!(!bib.contains(r"Howto\_"), "{bib}");
    }

    #[test]
    fn a_locked_manual_keeps_its_type_braces_pages_and_particles() {
        let stored = json!({
            "entry_type": "manual",
            "title": "{H5MD} 1.1.0",
            "citation_key": "h5md110",
            "pages": "23-32",
            "number": "5--6",
            "edition": "Second",
            "series": "NATO Science Series",
            "organization": "H5MD",
            "address": "Dordrecht",
            "authors": [{
                "family": "Souza",
                "given": "Roger A.",
                "prefix": "De"
            }],
            "user_fields": ["entry_type", "title", "pages", "number", "edition", "series", "organization", "address", "authors"]
        });
        let bib = render_stored_entries(std::slice::from_ref(&stored)).expect("citation keys");
        assert!(bib.starts_with("@manual{h5md110,"), "{bib}");
        assert!(bib.contains("title = {{H5MD} 1.1.0}"), "{bib}");
        assert!(bib.contains("pages = {23-32}"), "{bib}");
        assert!(!bib.contains("23--32"), "{bib}");
        assert!(bib.contains("number = {5--6}"), "{bib}");
        assert!(bib.contains("author = {De Souza, Roger A.}"), "{bib}");
        assert!(!bib.contains("Souza, Roger A. De"), "{bib}");
        assert!(bib.contains("edition = {Second}"), "{bib}");
        assert!(bib.contains("series = {NATO Science Series}"), "{bib}");
        assert!(bib.contains("organization = {H5MD}"), "{bib}");
        assert!(bib.contains("address = {Dordrecht}"), "{bib}");
    }

    #[test]
    fn metadata_eprint_is_copied_verbatim() {
        let stored = json!({
            "entry_type": "misc",
            "title": "A preprint",
            "citation_key": "pre",
            "eprint": "cond-mat/9801_5%#&",
            "archiveprefix": "arXiv",
            "primaryclass": "cond-mat.stat-mech",
            "user_fields": ["entry_type", "title", "eprint", "archiveprefix", "primaryclass"]
        });
        let provider = json!({
            "crossref": {
                "type": "posted-content",
                "title": ["Resolver title"],
                "DOI": "10.48550/arxiv.cond-mat/9801005",
                "author": [{"family": "Author", "given": "A."}],
                "issued": {"date-parts": [[1998]]}
            }
        });
        let bib = render_pairs(&[(stored, Some(provider))], &BibOptions::default())
            .expect("citation keys");
        assert!(bib.contains("eprint = {cond-mat/9801_5%#&}"), "{bib}");
        assert_eq!(bib.matches("eprint =").count(), 1, "{bib}");
        assert!(!bib.contains("\\_"), "{bib}");
        assert!(!bib.contains("\\%"), "{bib}");
        assert!(!bib.contains("\\#"), "{bib}");
        assert!(!bib.contains("\\&"), "{bib}");
        assert!(bib.contains("archiveprefix = {arXiv}"), "{bib}");
        assert!(bib.contains("primaryclass = {cond-mat.stat-mech}"), "{bib}");
    }

    #[test]
    fn the_current_record_replaces_a_provider_software_version() {
        let stored = json!({
            "entry_type": "software",
            "title": "linkcell",
            "version": "0.5.0",
            "publisher": "Current Press",
            "url": "https://example.org/linkcell",
            "doi": "10.5281/zenodo.1000",
            "authors": [{"family": "Goswami", "given": "Rohit"}],
            "date": {"year": 2024}
        });
        let provider = json!({
            "datacite": {
                "doi": "10.5281/zenodo.1000",
                "types": {"resourceTypeGeneral": "Software"},
                "titles": [{"title": "linkcell"}],
                "creators": [{"givenName": "Rohit", "familyName": "Goswami", "nameType": "Personal"}],
                "publicationYear": 2019,
                "publisher": "Zenodo",
                "version": "0.3.11",
                "url": "https://zenodo.org/records/1000",
                "relatedIdentifiers": [{"relationType": "IsVersionOf", "relatedIdentifier": "10.5281/zenodo.999"}]
            },
            "zenodo": {
                "doi": "10.5281/zenodo.1000",
                "conceptdoi": "10.5281/zenodo.999",
                "version": "0.3.11"
            }
        });
        let bib = render_works(
            &[assemble(&stored, Some(&provider))],
            &BibOptions::default(),
        );
        assert!(bib.contains("version = {0.5.0}"), "{bib}");
        assert!(bib.contains("publisher = {Current Press}"), "{bib}");
        assert!(bib.contains("year = {2024}"), "{bib}");
        assert!(
            bib.contains("url = {https://example.org/linkcell}"),
            "{bib}"
        );
        assert!(!bib.contains("0.3.11"), "{bib}");
        assert!(!bib.contains("publisher = {Zenodo}"), "{bib}");

        let doi_url = json!({
            "doi": "10.5281/zenodo.1000",
            "url": "https://doi.org/10.5281/zenodo.1000"
        });
        let landing = json!({
            "crossref": {
                "type": "software",
                "title": ["linkcell"],
                "DOI": "10.5281/zenodo.1000",
                "URL": "https://doi.org/10.5281/zenodo.1000",
                "resource": {"primary": {"URL": "https://zenodo.org/records/1000"}},
                "author": [{"family": "Goswami", "given": "Rohit"}]
            }
        });
        let bib = render_works(
            &[assemble(&doi_url, Some(&landing))],
            &BibOptions::default(),
        );
        assert!(
            bib.contains("url = {https://zenodo.org/records/1000}"),
            "{bib}"
        );
        assert!(!bib.contains("url = {https://doi.org/"), "{bib}");

        let current_doi = json!({"doi": "10.1000/current", "title": "A paper"});
        let provider_doi = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["A paper"],
                "DOI": "10.1000/provider",
                "author": [{"family": "Goswami", "given": "Rohit"}]
            }
        });
        let bib = render_works(
            &[assemble(&current_doi, Some(&provider_doi))],
            &BibOptions::default(),
        );
        assert!(bib.contains("doi = {10.1000/current}"), "{bib}");
        assert!(!bib.contains("10.1000/provider"), "{bib}");
    }

    #[test]
    fn the_current_record_replaces_an_imported_software_version() {
        let stored = json!({
            "entry_type": "software",
            "title": "Server title",
            "version": "0.5.0",
            "publisher": "Resolver Press",
            "doi": "10.5281/zenodo.1000",
            "authors": [{"family": "Wrong", "given": "Name"}],
            "user_fields": ["title", "version", "publisher", "author"],
            "bib_source": {
                "key": "linkcell",
                "entry_type": "software",
                "fields": [
                    ["title", "{linkcell}"],
                    ["author", "Goswami, Rohit"],
                    ["year", "2024"],
                    ["version", "0.3.11"],
                    ["publisher", "Old Press"],
                    ["note", "kept note"],
                    ["doi", "10.5281/zenodo.1000"]
                ]
            }
        });
        let bib = render_pairs(&[(stored, None)], &BibOptions::default()).expect("citation keys");
        assert!(bib.contains("@software{linkcell,"), "{bib}");
        assert!(bib.contains("version = {0.5.0}"), "{bib}");
        assert!(bib.contains("title = {{linkcell}}"), "{bib}");
        assert!(bib.contains("author = {Goswami, Rohit}"), "{bib}");
        assert!(bib.contains("publisher = {Old Press}"), "{bib}");
        assert!(bib.contains("note = {kept note}"), "{bib}");
        assert!(!bib.contains("0.3.11"), "{bib}");
        assert!(!bib.contains("Server title"), "{bib}");
        assert!(!bib.contains("Resolver Press"), "{bib}");
    }

    #[test]
    fn thirty_duplicate_keys_have_no_braces_and_reparse() {
        let entries: Vec<Value> = (0..30)
            .map(|index| {
                json!({
                    "title": format!("Paper {index}"),
                    "citation_key": "same",
                    "entry_type": "article",
                    "date": {"year": 2020},
                })
            })
            .collect();
        let bib = render_stored_entries(&entries).expect("citation keys");
        let parsed = crate::bib_audit::parse_bibtex_raw(&bib).expect("export re-parses");
        assert_eq!(parsed.len(), 30, "{bib}");
        let unique: HashSet<_> = parsed.iter().map(|entry| entry.key.as_str()).collect();
        assert_eq!(unique.len(), 30);
        for entry in &parsed {
            assert!(
                !entry.key.contains('{') && !entry.key.contains('}'),
                "{}",
                entry.key
            );
        }
        assert_eq!(parsed[0].key, "same");
        assert_eq!(parsed[1].key, "samea");
        assert_eq!(parsed[2].key, "sameb");
        assert_eq!(parsed[3].key, "samec");
        assert_eq!(parsed[27].key, "sameaa");
    }

    #[test]
    fn enrich_does_not_refill_a_cleared_field() {
        let stored = json!({
            "doi": "10.1000/example",
            "user_fields": ["url", "volume", "issue"],
            "bib_source": {
                "key": "sample",
                "entry_type": "article",
                "fields": [
                    ["title", "Kept"],
                    ["year", "2020"]
                ]
            }
        });
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Resolver title"],
                "volume": "9",
                "issue": "4",
                "URL": "https://example.org/resolver",
                "DOI": "10.1000/example",
                "container-title": ["Journal of Testing"],
                "issued": {"date-parts": [[2020]]}
            }
        });
        let bib = render_pairs(
            &[(stored, Some(provider))],
            &BibOptions {
                enrich: true,
                ..BibOptions::default()
            },
        )
        .expect("citation keys");
        assert!(bib.contains("title = {Kept}"), "{bib}");
        assert!(bib.contains("journal = {Journal of Testing}"), "{bib}");
        assert!(!bib.contains("url ="), "{bib}");
        assert!(!bib.contains("volume ="), "{bib}");
        assert!(!bib.contains("number ="), "{bib}");
        assert!(!bib.contains("example.org/resolver"), "{bib}");
    }

    /// An imported entry printed with the empty fields filled from `crossref`.
    fn enriched(
        entry_type: &str,
        fields: &[(&str, &str)],
        crossref: &Value,
        eid_as: EidPlacement,
    ) -> String {
        let stored = json!({
            "bib_source": {"key": "sample", "entry_type": entry_type, "fields": fields}
        });
        let options = BibOptions {
            enrich: true,
            eid_as,
            ..BibOptions::default()
        };
        render_pairs(&[(stored, Some(json!({"crossref": crossref})))], &options)
            .expect("citation keys")
    }

    #[test]
    fn enrichment_fills_the_number_of_a_report() {
        let rfc = json!({
            "type": "report",
            "DOI": "10.17487/rfc9110",
            "title": ["HTTP Semantics"],
            "editor": [{"given": "R.", "family": "Fielding"}, {"given": "M.", "family": "Nottingham"}],
            "publisher": "RFC Editor",
            "issued": {"date-parts": [[2022]]}
        });
        let title = [("title", "HTTP Semantics")];
        let bib = enriched("techreport", &title, &rfc, EidPlacement::Eid);
        for line in [
            "author = {Fielding, R. and Nottingham, M.}",
            "number = {9110}",
            "institution = {IETF}",
            "year = {2022}",
        ] {
            assert!(bib.contains(line), "{line}: {bib}");
        }
        assert!(!bib.contains("editor ="), "{bib}");
        // Other types have no institution.
        let bib = enriched("misc", &title, &rfc, EidPlacement::Eid);
        assert!(bib.contains("number = {9110}"), "{bib}");
        assert!(!bib.contains("institution ="), "{bib}");
    }

    #[test]
    fn enrichment_gives_a_book_an_author_or_an_editor() {
        let person = json!([{"given": "Ada", "family": "Pell"}]);
        let edited = json!({"type": "book", "title": ["A handbook"], "editor": person});
        let written = json!({"type": "book", "title": ["A handbook"], "author": person});
        let print = |fields: &[(&str, &str)], book: &Value| {
            enriched("book", fields, book, EidPlacement::Eid)
        };
        let bib = print(&[], &edited);
        assert!(bib.contains("editor = {Pell, Ada}"), "{bib}");
        assert!(!bib.contains("author ="), "{bib}");
        let bib = print(&[("author", "Quinn, Mira")], &edited);
        assert!(bib.contains("author = {Quinn, Mira}"), "{bib}");
        assert!(!bib.contains("editor ="), "{bib}");

        let bib = print(&[], &written);
        assert!(bib.contains("author = {Pell, Ada}"), "{bib}");
        let bib = print(&[("editor", "Quinn, Mira")], &written);
        assert!(bib.contains("editor = {Quinn, Mira}"), "{bib}");
        assert!(!bib.contains("author ="), "{bib}");
    }

    #[test]
    fn enrichment_fills_a_part_of_a_volume() {
        let mut chapter = json!({
            "type": "book-chapter",
            "DOI": "10.1007/978-3-540-00000-0_7",
            "title": ["A chapter"],
            "author": [{"given": "Ada", "family": "Pell"}],
            "editor": [{"given": "Mira", "family": "Quinn"}],
            "container-title": ["Handbook of science &amp; testing"],
            "page": "11-19"
        });
        let title = [("title", "A chapter")];
        let bib = enriched("incollection", &title, &chapter, EidPlacement::Eid);
        for line in [
            "author = {Pell, Ada}",
            "editor = {Quinn, Mira}",
            r"booktitle = {Handbook of science \& testing}",
            "chapter = {7}",
            "pages = {11--19}",
        ] {
            assert!(bib.contains(line), "{line}: {bib}");
        }
        let bib = enriched("inproceedings", &title, &chapter, EidPlacement::Eid);
        assert!(bib.contains("editor = {Quinn, Mira}"), "{bib}");
        assert!(!bib.contains("chapter ="), "{bib}");

        chapter["author"] = json!([]);
        let bib = enriched("incollection", &title, &chapter, EidPlacement::Eid);
        assert!(bib.contains("editor = {Quinn, Mira}"), "{bib}");
        assert!(!bib.contains("author ="), "{bib}");
    }

    #[test]
    fn enrichment_gives_an_article_pages_or_an_article_number() {
        let title = ("title", "An article");
        let numbered = json!({
            "type": "journal-article",
            "title": ["An article"],
            "container-title": ["Computing in Science &amp; Engineering"],
            "article-number": "204801"
        });
        for (eid_as, line) in [
            (EidPlacement::Eid, "eid = {204801}"),
            (EidPlacement::Pages, "pages = {204801}"),
            (EidPlacement::Note, "note = {Article 204801}"),
        ] {
            let bib = enriched("article", &[title], &numbered, eid_as);
            assert!(bib.contains(line), "{line}: {bib}");
            assert_eq!(bib.matches("204801").count(), 1, "{bib}");
            assert!(
                bib.contains(r"journal = {Computing in Science \& Engineering}"),
                "{bib}"
            );
            let bib = enriched("article", &[title, ("pages", "1--9")], &numbered, eid_as);
            assert!(!bib.contains("204801"), "{bib}");
            let bib = enriched("article", &[title, ("eid", "204801")], &numbered, eid_as);
            assert_eq!(bib.matches("204801").count(), 1, "{bib}");
        }
        // Some journals repeat the article number as the page.
        let repeated = json!({
            "type": "journal-article",
            "title": ["An article"],
            "page": "e453",
            "article-number": "e453"
        });
        let bib = enriched(
            "article",
            &[title, ("eid", "e453")],
            &repeated,
            EidPlacement::Eid,
        );
        assert_eq!(bib.matches("e453").count(), 1, "{bib}");

        let cleared = json!({
            "user_fields": ["pages"],
            "bib_source": {"key": "sample", "entry_type": "article", "fields": [title]}
        });
        let options = BibOptions {
            enrich: true,
            eid_as: EidPlacement::Pages,
            ..BibOptions::default()
        };
        let provider = json!({"crossref": numbered});
        let bib = render_pairs(&[(cleared, Some(provider))], &options).expect("citation keys");
        assert!(!bib.contains("204801"), "{bib}");
    }

    #[test]
    fn an_empty_answer_does_not_hide_the_other_provider() {
        let provider = json!({
            "crossref": {},
            "datacite": {
                "doi": "10.5281/zenodo.11",
                "titles": [{"title": "A tool"}],
                "creators": [{"familyName": "Pell", "givenName": "Ada"}],
                "publicationYear": 2024,
                "types": {"resourceTypeGeneral": "Software"},
                "version": "2.0",
                "relatedIdentifiers": [
                    {"relationType": "IsVersionOf", "relatedIdentifier": "10.5281/zenodo.10"}
                ]
            }
        });
        let stored = json!({
            "bib_source": {"key": "tool", "entry_type": "software", "fields": [["title", "A tool"]]}
        });
        let options = BibOptions {
            enrich: true,
            ..BibOptions::default()
        };
        let bib = render_pairs(&[(stored, Some(provider.clone()))], &options).expect("keys");
        for line in ["author = {Pell, Ada}", "version = {2.0}", "year = {2024}"] {
            assert!(bib.contains(line), "{line}: {bib}");
        }
        assert_eq!(
            merge_provider_metadata(&json!({}), &provider)["title"],
            "A tool"
        );
        let nothing = json!({"crossref": {}, "datacite": {}});
        let stored = json!({"title": "Kept"});
        assert_eq!(merge_provider_metadata(&stored, &nothing), stored);
    }

    #[test]
    fn no_stored_value_leaves_its_field() {
        let stored = json!({
            "title": "Hello}\n  doi = {10.9/evil",
            "authors": [{"family": "Pell}", "given": "Ada {"}, {"family": "Group}", "literal": true}],
            "journal": "Journal }, doi = {10.9/evil",
            "volume": "7}, doi = {10.9/evil",
            "pages": "S1_1",
            "citation_key": "a},\n@article{b",
            "doi": "10.1000/x",
            "url": "https://example.org/a_b}",
            "date": {"year": 2020},
            "series}, doi = {10.9/evil": "X",
            "user_fields": ["citation_key", "journal", "series}, doi = {10.9/evil"],
        });
        let bib = render_pairs(&[(stored, None)], &BibOptions::default()).unwrap();
        let entries = crate::bib_audit::parse_bibtex_raw(&bib).unwrap();
        assert_eq!(entries.len(), 1, "{bib}");
        assert_eq!(entries[0].key, "a@articleb", "{bib}");
        let names: Vec<_> = entries[0]
            .fields
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(
            names,
            ["title", "author", "year", "journal", "volume", "pages", "doi", "url"],
            "{bib}"
        );
        assert!(bib.contains("  pages = {S1\\_1}"), "{bib}");
        assert!(
            bib.contains("  url = {https://example.org/a_b%7D}"),
            "{bib}"
        );
    }

    #[test]
    fn distinct_dois_are_not_merged() {
        let stored = json!({
            "doi": "10.5555/synth.kept",
            "title": "Structural note",
            "authors": [{"family": "Pell", "given": "Ada"}],
            "journal": "Synthetic Journal",
            "volume": "707",
            "pages": "11-19",
            "date": {"year": 2024}
        });
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "DOI": "10.5555/synth.other-work",
                "title": ["A different paper"],
                "author": [{"given": "Mira", "family": "Quinn"}],
                "container-title": ["Synthetic Journal"],
                "volume": "708",
                "issue": "7",
                "page": "21-29",
                "publisher": "Other Press",
                "issued": {"date-parts": [[2024]]}
            }
        });
        let merged = merge_provider_metadata(&stored, &provider);
        assert_eq!(merged["doi"], "10.5555/synth.kept");
        assert_eq!(merged["title"], "Structural note");
        assert_eq!(merged["volume"], "707");
        assert!(merged.get("issue").is_none(), "{merged}");
        assert_eq!(merged["authors"][0]["family"], "Pell");
        assert!(merged.get("publisher").is_none(), "{merged}");
    }

    #[test]
    fn enrich_does_not_fill_from_a_different_doi() {
        let stored = json!({
            "doi": "10.5555/synth.kept",
            "bib_source": {
                "key": "quartz2024",
                "entry_type": "article",
                "fields": [
                    ["title", "Structural note"],
                    ["doi", "10.5555/synth.kept"],
                    ["year", "2024"]
                ]
            }
        });
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "DOI": "10.5555/synth.other-work",
                "title": ["A different paper"],
                "container-title": ["Other Journal"],
                "issue": "7",
                "publisher": "Other Press",
                "issued": {"date-parts": [[2024]]}
            }
        });
        let bib = render_pairs(
            &[(stored, Some(provider))],
            &BibOptions {
                enrich: true,
                ..BibOptions::default()
            },
        )
        .expect("citation keys");
        assert!(bib.contains("title = {Structural note}"), "{bib}");
        assert!(bib.contains("doi = {10.5555/synth.kept}"), "{bib}");
        assert!(!bib.contains("Other Journal"), "{bib}");
        assert!(!bib.contains("number = {7}"), "{bib}");
        assert!(!bib.contains("10.5555/synth.other-work"), "{bib}");
    }

    #[test]
    fn equivalent_doi_prefixes_are_the_same_work() {
        let bare = "10.5555/synth.item";
        let forms = [
            "10.5555/synth.item",
            "10.5555/SYNTH.ITEM",
            "doi:10.5555/synth.item",
            "DOI:10.5555/SYNTH.ITEM",
            "Doi:10.5555/synth.item",
            "https://doi.org/10.5555/synth.item",
            "http://doi.org/10.5555/synth.item",
            "https://dx.doi.org/10.5555/synth.item",
            "http://dx.doi.org/10.5555/synth.item",
            "https://doi.org/doi/10.5555/synth.item",
            "http://doi.org/doi/10.5555/synth.item",
            "doi.org/10.5555/synth.item",
            "DOI.org/10.5555/SYNTH.ITEM",
            "dx.doi.org/10.5555/synth.item",
            "doi.org/doi/10.5555/synth.item",
            "dx.doi.org/doi/10.5555/synth.item",
            "  https://doi.org/10.5555/synth.item  ",
            "https://doi.org/10.5555/synth.item.",
        ];
        for form in forms {
            assert!(
                !distinct_dois(form, bare),
                "same work reported distinct: {form}"
            );
            assert!(
                !distinct_dois(bare, form),
                "same work reported distinct from the provider side: {form}"
            );
        }
        assert!(
            !distinct_dois(r"10.5555/synth\_item", "10.5555/synth_item"),
            "an escaped underscore compared as a different DOI"
        );
        assert!(
            distinct_dois("10.5555/synth.item", "10.5555/synth.other"),
            "different works compared equal"
        );
        assert!(
            distinct_dois(
                "https://doi.org/10.5555/synth.item",
                "https://dx.doi.org/10.5555/synth.other"
            ),
            "different URL forms compared equal"
        );
        assert!(
            distinct_dois("doi.org/10.5555/synth.item", "doi.org/10.5555/synth.other"),
            "different scheme-less URLs compared equal"
        );
        assert!(
            distinct_dois(
                "dx.doi.org/10.5555/synth.item",
                "dx.doi.org/10.5555/synth.other"
            ),
            "different dx.doi.org URLs compared equal"
        );
        assert!(
            distinct_dois(
                "doi.org/doi/10.5555/synth.item",
                "doi.org/doi/10.5555/synth.other"
            ),
            "different doi.org/doi URLs compared equal"
        );
        assert!(
            distinct_dois(
                "dx.doi.org/doi/10.5555/synth.item",
                "dx.doi.org/doi/10.5555/synth.other"
            ),
            "different dx.doi.org/doi URLs compared equal"
        );
        assert!(
            distinct_dois("doi:10.5555/synth.item", "DOI:10.5555/synth.other"),
            "different doi: forms compared equal"
        );
        assert!(
            distinct_dois(
                "http://doi.org/10.5555/synth.item",
                "http://dx.doi.org/10.5555/synth.other"
            ),
            "different http DOI URLs compared equal"
        );
        assert!(!distinct_dois("", "10.5555/synth.item"));
        assert!(!distinct_dois("10.5555/synth.item", ""));
        assert!(!distinct_dois("not-a-doi", "10.5555/synth.item"));
        assert!(!distinct_dois(
            "https://example.org/synth-quartz",
            "10.5555/synth.item"
        ));
    }

    #[test]
    fn equivalent_doi_urls_still_merge() {
        for stored_doi in [
            "https://doi.org/10.5555/synth.same",
            "http://dx.doi.org/10.5555/synth.same",
            "Doi:10.5555/synth.same",
            "doi.org/10.5555/synth.same",
        ] {
            let stored = json!({
                "doi": stored_doi,
                "title": "Synthetic quartz note"
            });
            let provider = json!({
                "crossref": {
                    "type": "journal-article",
                    "DOI": "10.5555/synth.same",
                    "title": ["Synthetic quartz note"],
                    "container-title": ["Synthetic Journal"],
                    "issued": {"date-parts": [[2024]]}
                }
            });
            let merged = merge_provider_metadata(&stored, &provider);
            assert_eq!(
                merged["journal"], "Synthetic Journal",
                "stored {stored_doi} was not merged: {merged}"
            );
            assert_eq!(merged["title"], "Synthetic quartz note");
        }
    }

    #[test]
    fn a_doi_is_printed_without_a_prefix_or_an_address() {
        for spelling in [
            "10.1000/AbC",
            "DOI:10.1000/AbC",
            "doi: 10.1000/AbC",
            "https://doi.org/10.1000/AbC",
            "https://doi.org/10.1000%2FAbC",
            "https://www.doi.org/10.1000%2fAbC",
            "http://dx.doi.org/10.1000/AbC/",
            "doi.org/10.1000/AbC?noredirect=1",
        ] {
            assert_eq!(bare_doi(spelling), "10.1000/AbC", "{spelling}");
            let stored = json!({
                "title": "A paper",
                "doi": spelling,
                "url": "https://doi.org/10.1000/abc"
            });
            let ris = render_single_ris("10.1000/abc", &stored);
            assert!(ris.contains("DO  - 10.1000/AbC\n"), "{spelling}: {ris}");
            let provider = json!({"DOI": spelling, "doi": spelling, "title": ["A paper"]});
            for bib in [
                render_stored_entries(&[stored]).expect("citation keys"),
                bib_of(json!({"crossref": provider})),
                bib_of(json!({"datacite": provider})),
            ] {
                assert!(bib.contains("doi = {10.1000/abc}"), "{spelling}: {bib}");
                assert!(!bib.contains("url ="), "{spelling}: {bib}");
            }
        }
        let sici = "10.1002/(SICI)1097-461X(1996)57:1<1::AID-QUA1>3.0.CO;2-T";
        let address =
            "https://doi.org/10.1002/(SICI)1097-461X(1996)57:1%3C1::AID-QUA1%3E3.0.CO;2-T";
        assert_eq!(bare_doi(address), sici);
        assert_eq!(bare_doi(sici), sici);
        assert!(url_repeats_doi(address, sici));
        // A last slash without an address in front may belong to the DOI.
        assert_eq!(bare_doi("10.1000/abc/"), "10.1000/abc/");
        let broken = "https://doi.org/10.1000%2Gabc";
        assert_eq!(bare_doi(broken), broken);
    }

    #[test]
    fn only_an_address_of_the_same_doi_is_left_out() {
        for same in [
            "https://doi.org/10.1000/abc",
            "http://dx.doi.org/10.1000/ABC",
            "https://www.doi.org/10.1000/abc/",
            "https://doi.org/doi/10.1000/abc",
            "https://doi.org/10.1000%2Fabc?noredirect=1",
        ] {
            assert!(url_repeats_doi(same, "10.1000/abc"), "{same}");
        }
        for other in [
            "https://doi.org/10.1000/abcd",
            "https://notdoi.org/10.1000/abc",
            "https://example.org/10.1000/abc",
            "https://example.org/go?to=https://doi.org/10.1000/abc",
        ] {
            assert!(!url_repeats_doi(other, "10.1000/abc"), "{other}");
        }
        let record = "10.5281/zenodo.123";
        assert!(url_repeats_doi(
            "https://zenodo.org/doi/10.5281/zenodo.123",
            record
        ));
        assert!(!url_repeats_doi(
            "https://zenodo.org/doi/10.5281/zenodo.1234",
            record
        ));
        assert!(!url_repeats_doi("https://doi.org/10.1000/abc", ""));
    }

    #[test]
    fn an_address_of_another_doi_keeps_the_provider_away() {
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "DOI": "10.1000/beta",
                "title": ["Beta"],
                "author": [{"family": "Beta", "given": "B."}],
                "volume": "4"
            }
        });
        let stored = json!({"title": "Alpha", "url": "https://doi.org/10.1000/alpha"});
        assert_eq!(merge_corpus_first(&stored, &provider), stored);
        for url in ["https://doi.org/10.1000/beta", "https://example.org/alpha"] {
            let stored = json!({"title": "Alpha", "url": url});
            let merged = merge_corpus_first(&stored, &provider);
            assert_eq!(merged["title"], "Alpha", "{url}: {merged}");
            assert_eq!(merged["volume"], "4", "{url}: {merged}");
        }
    }

    fn enrich_bib(stored: Value, provider_doi: &str) -> String {
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "DOI": provider_doi,
                "title": ["Provider title that must not replace"],
                "container-title": ["Synthetic Journal"],
                "volume": "707",
                "publisher": "Synthetic Press",
                "issued": {"date-parts": [[2024]]}
            }
        });
        render_pairs(
            &[(stored, Some(provider))],
            &BibOptions {
                enrich: true,
                ..BibOptions::default()
            },
        )
        .expect("citation keys")
    }

    fn source_record(doi: Option<&str>, fields: Vec<(&str, &str)>) -> Value {
        let mut record = json!({
            "title": "Synthetic quartz note",
            "bib_source": {
                "key": "synthQuartz",
                "entry_type": "article",
                "fields": fields
                    .into_iter()
                    .map(|(name, value)| json!([name, value]))
                    .collect::<Vec<_>>()
            }
        });
        if let Some(doi) = doi {
            record["doi"] = json!(doi);
        }
        record
    }

    fn refuses_provider_additions(bib: &str) {
        assert!(bib.contains("title = {Synthetic quartz note}"), "{bib}");
        assert!(bib.contains("year = {2024}"), "{bib}");
        assert!(!bib.contains("Synthetic Journal"), "{bib}");
        assert!(!bib.contains("Synthetic Press"), "{bib}");
        assert!(!bib.contains("volume = {707}"), "{bib}");
        assert!(!bib.contains("Provider title"), "{bib}");
    }

    #[test]
    fn enrichment_refuses_a_stored_doi_when_the_source_has_none() {
        let stored = source_record(
            Some("10.5555/synth.stored"),
            vec![("title", "Synthetic quartz note"), ("year", "2024")],
        );
        let bib = enrich_bib(stored, "10.5555/synth.provider");
        refuses_provider_additions(&bib);
        assert!(!bib.contains("doi = "), "{bib}");
    }

    #[test]
    fn enrichment_refuses_a_doi_url_in_the_source() {
        let stored = source_record(
            Some("10.5555/synth.provider"),
            vec![
                ("title", "Synthetic quartz note"),
                ("year", "2024"),
                ("url", "https://doi.org/10.5555/synth.from-url"),
            ],
        );
        let bib = enrich_bib(stored, "10.5555/synth.provider");
        refuses_provider_additions(&bib);
        assert!(!bib.contains("doi = "), "{bib}");
        assert!(
            bib.contains("url = {https://doi.org/10.5555/synth.from-url}"),
            "{bib}"
        );

        let scheme_less = source_record(
            None,
            vec![
                ("title", "Synthetic quartz note"),
                ("year", "2024"),
                ("url", "doi.org/10.5555/synth.from-url"),
            ],
        );
        let bib = enrich_bib(scheme_less, "10.5555/synth.provider");
        refuses_provider_additions(&bib);
        assert!(!bib.contains("doi = "), "{bib}");
        assert!(
            bib.contains("url = {doi.org/10.5555/synth.from-url}"),
            "{bib}"
        );

        let dx = source_record(
            Some("http://dx.doi.org/10.5555/synth.provider"),
            vec![
                ("title", "Synthetic quartz note"),
                ("year", "2024"),
                ("url", "dx.doi.org/10.5555/synth.from-url"),
            ],
        );
        let bib = enrich_bib(dx, "10.5555/synth.provider");
        refuses_provider_additions(&bib);
        assert!(!bib.contains("doi = "), "{bib}");
    }

    fn metadata_with_url(url: &str) -> Value {
        let mut stored = source_record(
            None,
            vec![("title", "Synthetic quartz note"), ("year", "2024")],
        );
        stored["url"] = json!(url);
        stored
    }

    #[test]
    fn an_encoded_slash_is_the_same_doi_in_either_case() {
        for url in [
            "https://doi.org/10.5555%2Fwork-a",
            "http://doi.org/10.5555%2fwork-a",
            "https://dx.doi.org/10.5555%2Fwork-a",
            "http://dx.doi.org/10.5555%2fwork-a",
            "doi.org/10.5555%2Fwork-a",
            "dx.doi.org/10.5555%2fwork-a",
            "  https://doi.org/10.5555%2Fwork-a  ",
            "https://doi.org/10.5555%2Fwork-a?noredirect=1",
            "https://dx.doi.org/10.5555%2fwork-a#ref",
        ] {
            assert_eq!(
                canonical_doi(url).as_deref(),
                Some("10.5555/work-a"),
                "{url}"
            );
            assert!(!distinct_dois(url, "10.5555/work-a"), "{url}");
            assert!(
                distinct_dois(url, "10.5555/work-b"),
                "{url} compared equal to a different DOI"
            );
        }
    }

    #[test]
    fn an_encoded_metadata_url_that_matches_does_not_block_enrichment() {
        let url = "https://dx.doi.org/10.5555%2fwork-a";
        assert_eq!(canonical_doi(url).as_deref(), Some("10.5555/work-a"));
        let bib = enrich_bib(metadata_with_url(url), "10.5555/work-a");
        assert!(bib.contains("journal = {Synthetic Journal}"), "{bib}");
        assert!(bib.contains("volume = {707}"), "{bib}");
        assert!(bib.contains("doi = {10.5555/work-a}"), "{bib}");
        assert!(!bib.contains("Provider title"), "{bib}");
    }

    #[test]
    fn an_encoded_metadata_url_for_another_doi_blocks_enrichment() {
        for url in [
            "https://doi.org/10.5555%2Fwork-a",
            "https://dx.doi.org/10.5555%2fwork-a",
        ] {
            let bib = enrich_bib(metadata_with_url(url), "10.5555/work-b");
            refuses_provider_additions(&bib);
            assert!(!bib.contains("10.5555/work-b"), "{url}: {bib}");
        }
        let mut wrapped = source_record(
            None,
            vec![("title", "Synthetic quartz note"), ("year", "2024")],
        );
        wrapped["metadata"] = json!({"url": "https://doi.org/10.5555%2Fwork-a"});
        let bib = enrich_bib(wrapped, "10.5555/work-b");
        refuses_provider_additions(&bib);
    }

    #[test]
    fn a_double_encoded_slash_is_not_the_doi() {
        let url = "https://doi.org/10.5555%252Fwork-a";
        assert_ne!(canonical_doi(url).as_deref(), Some("10.5555/work-a"));
        assert!(
            distinct_dois(url, "10.5555/work-a"),
            "a double-encoded slash matched the DOI"
        );
        let bib = enrich_bib(metadata_with_url(url), "10.5555/work-a");
        refuses_provider_additions(&bib);
        assert!(!distinct_dois(
            "https://example.org/10.5555%2Fwork-a",
            "10.5555/work-a"
        ));
    }

    #[test]
    fn an_invalid_percent_escape_is_not_a_doi_match() {
        for url in [
            "https://doi.org/10.5555%2Gwork-a",
            "https://dx.doi.org/10.5555%2",
            "http://doi.org/10.5555%ZZwork-a",
        ] {
            assert_eq!(canonical_doi(url), None, "{url}");
            assert!(distinct_dois(url, "10.5555/work-a"), "{url} matched a DOI");
        }
        let bib = enrich_bib(
            metadata_with_url("https://doi.org/10.5555%2Gwork-a"),
            "10.5555/work-a",
        );
        refuses_provider_additions(&bib);
    }

    #[test]
    fn enrichment_refuses_when_any_known_doi_differs() {
        let source_field = source_record(
            Some("10.5555/synth.provider"),
            vec![
                ("title", "Synthetic quartz note"),
                ("year", "2024"),
                ("doi", "10.5555/synth.stored"),
            ],
        );
        let source_bib = enrich_bib(source_field, "10.5555/synth.provider");
        refuses_provider_additions(&source_bib);
        assert!(
            source_bib.contains("doi = {10.5555/synth.stored}"),
            "{source_bib}"
        );
        assert!(
            !source_bib.contains("doi = {10.5555/synth.provider}"),
            "{source_bib}"
        );

        let stored_field = source_record(
            Some("https://doi.org/10.5555/synth.stored"),
            vec![
                ("title", "Synthetic quartz note"),
                ("year", "2024"),
                ("doi", "10.5555/synth.provider"),
                ("url", "https://doi.org/10.5555/synth.provider"),
            ],
        );
        let stored_bib = enrich_bib(stored_field, "10.5555/synth.provider");
        refuses_provider_additions(&stored_bib);
        assert!(
            stored_bib.contains("doi = {10.5555/synth.provider}"),
            "{stored_bib}"
        );
        assert!(
            stored_bib.contains("url = {https://doi.org/10.5555/synth.provider}"),
            "{stored_bib}"
        );
    }

    #[test]
    fn equivalent_doi_forms_are_enriched_and_an_ordinary_url_is_not_a_doi() {
        for (stored_doi, source_doi, provider_doi) in [
            (
                Some("10.5555/synth.same"),
                "https://doi.org/10.5555/synth.same",
                "10.5555/synth.same",
            ),
            (
                Some("https://doi.org/10.5555/synth.same"),
                "10.5555/synth.same",
                "http://dx.doi.org/10.5555/synth.same",
            ),
            (
                Some("doi.org/10.5555/synth.same"),
                "Doi:10.5555/synth.same",
                "https://dx.doi.org/10.5555/SYNTH.SAME",
            ),
            (
                None,
                "http://doi.org/10.5555/synth.same",
                "doi:10.5555/synth.same",
            ),
        ] {
            let stored = source_record(
                stored_doi,
                vec![
                    ("title", "Synthetic quartz note"),
                    ("year", "2024"),
                    ("doi", source_doi),
                    ("url", "https://example.org/synth-quartz"),
                ],
            );
            let bib = enrich_bib(stored, provider_doi);
            assert!(
                bib.contains("journal = {Synthetic Journal}"),
                "provider {provider_doi} did not fill source {source_doi}: {bib}"
            );
            assert!(bib.contains("volume = {707}"), "{bib}");
            assert!(bib.contains(&format!("doi = {{{source_doi}}}")), "{bib}");
            assert!(!bib.contains("Provider title"), "{bib}");
            assert!(
                bib.contains("url = {https://example.org/synth-quartz}"),
                "{bib}"
            );
        }

        let matching_url = source_record(
            Some("10.5555/synth.same"),
            vec![
                ("title", "Synthetic quartz note"),
                ("year", "2024"),
                ("url", "https://doi.org/10.5555/synth.same"),
            ],
        );
        let bib = enrich_bib(matching_url, "10.5555/synth.same");
        assert!(bib.contains("journal = {Synthetic Journal}"), "{bib}");
        assert!(bib.contains("doi = {10.5555/synth.same}"), "{bib}");
        assert!(
            bib.contains("url = {https://doi.org/10.5555/synth.same}"),
            "{bib}"
        );

        let no_known_doi = source_record(
            None,
            vec![
                ("title", "Synthetic quartz note"),
                ("year", "2024"),
                ("url", "https://example.org/synth-quartz"),
            ],
        );
        let bib = enrich_bib(no_known_doi, "10.5555/synth.same");
        assert!(bib.contains("journal = {Synthetic Journal}"), "{bib}");
        assert!(bib.contains("doi = {10.5555/synth.same}"), "{bib}");
    }

    #[test]
    fn a_record_without_a_doi_still_takes_the_provider() {
        let stored = json!({
            "title": "Short",
            "authors": [{"family": "Ada", "given": "A"}]
        });
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "DOI": "10.1000/filled",
                "title": ["Short"],
                "author": [{"given": "A", "family": "Ada"}],
                "container-title": ["Filled Journal"],
                "volume": "3",
                "issued": {"date-parts": [[2020]]}
            }
        });
        let merged = merge_provider_metadata(&stored, &provider);
        assert_eq!(merged["doi"], "10.1000/filled");
        assert_eq!(merged["journal"], "Filled Journal");
        assert_eq!(merged["volume"], "3");
        assert_eq!(merged["title"], "Short");
    }

    #[test]
    fn a_provider_without_a_doi_still_fills_empty_fields() {
        let stored = json!({
            "doi": "10.1000/same",
            "title": "Kept title"
        });
        let provider = json!({
            "crossref": {
                "type": "journal-article",
                "title": ["Kept title"],
                "container-title": ["Filled Journal"],
                "issued": {"date-parts": [[2020]]}
            }
        });
        let merged = merge_provider_metadata(&stored, &provider);
        assert_eq!(merged["doi"], "10.1000/same");
        assert_eq!(merged["journal"], "Filled Journal");
        assert_eq!(merged["title"], "Kept title");
    }

    #[test]
    fn only_a_possible_year_is_printed() {
        for meta in [
            json!({"title": "Far", "year": 3_000_000_000_i64}),
            json!({"title": "Far", "date": {"year": 3_000_000_000_i64}}),
            json!({"title": "Far", "date": {"year": "in press"}}),
        ] {
            let bib = render_stored_entries(std::slice::from_ref(&meta)).expect("citation keys");
            assert!(!bib.contains("year ="), "{bib}");
            let ris = render_single_ris("", &meta);
            assert!(!ris.contains("PY  -"), "{ris}");
        }
        for meta in [
            json!({"title": "Near", "year": "2020"}),
            json!({"title": "Near", "date": {"year": "2020"}}),
            json!({"title": "Near", "year": 2020, "date": {"year": 3_000_000_000_i64}}),
        ] {
            let bib = render_stored_entries(std::slice::from_ref(&meta)).expect("citation keys");
            assert!(bib.contains("year = {2020}"), "{bib}");
            let ris = render_single_ris("", &meta);
            assert!(ris.contains("PY  - 2020\n"), "{ris}");
        }
        for (year, printed) in [
            (json!(3_000_000_000_i64), None),
            (json!("2020"), Some(2020)),
            (json!(2020), Some(2020)),
        ] {
            let work = work_from_datacite(&json!({"publicationYear": year}));
            assert_eq!(work.year, printed, "{year}");
        }
    }

    #[test]
    fn metadata_export_stops_at_the_citation_key_cap() {
        // One base key, `a`–`z`, then `aa`–`zz`.
        const KEYS: usize = 1 + 26 + 26 * 26;
        fn colliding(count: usize) -> Vec<Value> {
            (0..count)
                .map(|index| {
                    json!({
                        "title": format!("Paper {index}"),
                        "citation_key": "same",
                        "entry_type": "article",
                        "date": {"year": 2020},
                    })
                })
                .collect()
        }
        let bib = finish_within(std::time::Duration::from_secs(10), || {
            render_stored_entries(&colliding(KEYS)).expect("citation keys")
        });
        let keys: Vec<String> = crate::bib_audit::parse_bibtex_raw(&bib)
            .expect("export")
            .into_iter()
            .map(|entry| entry.key)
            .collect();
        assert_eq!(keys.len(), KEYS);
        let unique: HashSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len());
        for (key, want) in keys.iter().zip(["same", "samea", "sameb", "samec"]) {
            assert_eq!(key, want);
        }
        assert_eq!(keys[26], "samez");
        assert_eq!(keys[27], "sameaa");
        assert_eq!(keys[KEYS - 1], "samezz");
        assert!(keys.iter().all(|key| key.is_ascii()));

        let error = render_stored_entries(&colliding(KEYS + 1)).unwrap_err();
        assert_eq!(error.base, "same");
        assert_eq!(
            error.to_string(),
            "no free citation key for \"same\" after suffixes a-z and aa-zz"
        );
    }

    fn finish_within<T>(limit: std::time::Duration, work: impl FnOnce() -> T + Send + 'static) -> T
    where
        T: Send + 'static,
    {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
            let _ = tx.send(result);
        });
        match rx.recv_timeout(limit) {
            Ok(Ok(value)) => value,
            Ok(Err(payload)) => std::panic::resume_unwind(payload),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                eprintln!("the call did not finish within {limit:?}");
                std::process::exit(101);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("the call stopped without a result");
            }
        }
    }

    #[test]
    fn an_unlocked_howpublished_url_and_verbatim_fields_are_not_escaped() {
        let bib = render_stored_entries(&[json!({
            "entry_type": "misc",
            "title": "LAMMPS Documentation",
            "citation_key": "lammpsHowtoTriclinic2026",
            "howpublished": r"\url{https://docs.lammps.org/Howto_triclinic.html}",
            "url": "https://example.org/a_b%20c#d",
            "doi": "10.5555/synth.a_b",
            "eprint": "cond-mat/9801_5",
            "user_fields": ["eprint"]
        })])
        .expect("citation keys");
        assert!(
            bib.contains(r"howpublished = {\url{https://docs.lammps.org/Howto_triclinic.html}}"),
            "{bib}"
        );
        assert!(!bib.contains(r"Howto\_"), "{bib}");
        assert!(
            bib.contains("url = {https://example.org/a_b%20c#d}"),
            "{bib}"
        );
        assert!(!bib.contains(r"a\_b"), "{bib}");
        assert!(bib.contains("doi = {10.5555/synth.a_b}"), "{bib}");
        assert!(bib.contains("eprint = {cond-mat/9801_5}"), "{bib}");
        assert!(!bib.contains(r"9801\_5"), "{bib}");
    }

    #[test]
    fn a_resolver_record_does_not_replace_imported_user_fields() {
        let source = include_str!("../tests/fixtures/readcon-paper-entries.bib");
        let parsed = crate::bib_audit::parse_bibtex_raw(source).expect("fixture parses");
        let pairs: Vec<(Value, Option<Value>)> = parsed
            .iter()
            .map(|entry| {
                let fields: Vec<Value> = entry
                    .fields
                    .iter()
                    .map(|(name, value)| json!([name, value]))
                    .collect();
                let separators: Vec<Value> = entry
                    .separators
                    .iter()
                    .cloned()
                    .map(Value::String)
                    .collect();
                let stored = json!({
                    "entry_type": "software",
                    "title": "Transition-State Library for ASE",
                    "version": "1.0",
                    "note": "Software, Zenodo concept record of all versions",
                    "authors": [{"family": "Henkelman Research Group", "literal": true}],
                    "publisher": "Resolver Press",
                    "url": "https://zenodo.org/records/9",
                    "bib_source": {
                        "key": entry.key,
                        "entry_type": entry.entry_type,
                        "fields": fields,
                        "separators": separators,
                    }
                });
                let provider = json!({
                    "crossref": {
                        "type": "dataset",
                        "title": ["Transition-State Library for ASE"],
                        "author": [{"name": "Henkelman Research Group"}],
                        "DOI": "10.5281/zenodo.18753567"
                    },
                    "zenodo": {
                        "conceptdoi": "10.5281/zenodo.18753567",
                        "doi": "10.5281/zenodo.999",
                        "version": "1.0"
                    }
                });
                (stored, Some(provider))
            })
            .collect();
        let bib = render_pairs(&pairs, &BibOptions::default()).expect("citation keys");
        assert_eq!(bib, source, "{bib}");
    }

    fn split_entries(bib: &str) -> Vec<String> {
        bib.split("\n@")
            .enumerate()
            .map(|(index, part)| {
                if index == 0 {
                    part.to_string()
                } else {
                    format!("@{part}")
                }
            })
            .filter(|entry| entry.trim_start().starts_with('@'))
            .collect()
    }
}
