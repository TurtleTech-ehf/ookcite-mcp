//! Source bibliography entries kept across import and export.
//!
//! The OokCite API does not yet store every BibTeX field, and a resolver
//! value must not replace a value the file already has. On a single-user
//! server the import writes one [`BibSource`] per entry into the local
//! override file. Export prints that record.
//!
//! What is normalised, and nothing else:
//! - the entry type is lower case, and a field name keeps the source spelling;
//! - field order is the source order;
//! - each field is written as `  name = {value}`, keeping the source
//!   characters between the name and the value, with a comma between
//!   fields and no comma after the last;
//! - entries are separated by a blank line, and the text ends at the last
//!   entry's closing line;
//! - a numeric or quoted value is written in braces;
//! - `#` concatenation of braced text is joined. A value that names an
//!   `@string` macro is written bare, so `month = jan` stays `month = jan`;
//! - `doi`, `url`, and `eprint` are copied verbatim;
//! - a kept source is copied with its characters, including a Unicode dash;
//! - a bare `&`, `%`, `#`, or `_` outside a `\url{}` or `\href{}{}` argument
//!   and outside `$...$` or `$$...$$` is escaped, and an escaped one is not
//!   escaped again. `\$` is not a math delimiter; `\\$` is.
//!
//! A stored entry can hold what no parser would have read. Its values, key,
//! type and field names are printed so that each ends where it should: see
//! [`balance_braces`], [`safe_key`] and [`is_field_name`].
//!
//! Dash normalization belongs to a server-rendered entry that has no kept
//! source. It is not applied on the way back out of a kept source.
//!
//! Braces, `--`, name particles, and LaTeX accents are copied as written.
//! A citation key is kept. A key is generated only when the source entry
//! has none. A repeated key keeps the first spelling and then takes the
//! suffixes `a`, `b`, `c`, through `z`, then `aa` through `zz`. One more
//! collision is an error. Resolver fields are not added unless export is
//! asked to enrich, and then only a field the source left empty and the
//! caller did not clear.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::bib_audit::{parse_bibtex_raw, RawBibEntry};
use crate::bib_names;
use crate::collection_entries::{entry_doi, normalize_doi_token};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BibSource {
    pub key: String,
    #[serde(default)]
    pub entry_type: String,
    #[serde(default)]
    pub fields: Vec<(String, String)>,
    /// Characters between each field name and its value, including `=`.
    /// Empty means the spaced form ` = `.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub separators: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedSource {
    pub entry_id: Option<String>,
    pub doi: Option<String>,
    pub source: BibSource,
}

#[cfg(test)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BibliographyDiff {
    pub source_entries: usize,
    pub export_entries: usize,
    pub key_changes: usize,
    pub type_changes: usize,
    pub entries_differing: usize,
    pub dropped_fields: usize,
    pub added_fields: usize,
    pub value_changes: usize,
}

impl BibSource {
    pub fn field(&self, name: &str) -> Option<&str> {
        self.fields
            .iter()
            .find(|(field, _)| field.eq_ignore_ascii_case(name))
            .map(|(_, value)| bare_expr(value).unwrap_or(value.as_str()))
    }

    pub fn set_field(&mut self, name: &str, value: String) {
        if let Some(existing) = self
            .fields
            .iter_mut()
            .find(|(field, _)| field.eq_ignore_ascii_case(name))
        {
            existing.1 = value;
            return;
        }
        self.fields.push((name.to_string(), value));
        self.separators.push(" = ".into());
    }

    pub fn remove_field(&mut self, name: &str) {
        let Some(index) = self
            .fields
            .iter()
            .position(|(field, _)| field.eq_ignore_ascii_case(name))
        else {
            return;
        };
        self.fields.remove(index);
        if index < self.separators.len() {
            self.separators.remove(index);
        }
    }
}

pub fn source_from_meta(meta: &Value) -> Option<BibSource> {
    serde_json::from_value(meta.get("bib_source")?.clone()).ok()
}

/// Parse a bibliography and attach each entry to the server record it became.
///
/// A normalized DOI matches first. Records that share a DOI are told apart by
/// title, and the rest of them are taken in the order of the file. What is left
/// matches one record by arXiv or eprint id, then by ISBN, then by the original citation key, then by URL.
/// A title matches when that title hits one record on each side. Years have to
/// agree when both sides have one. A title with no year on either side still
/// matches. An entry that matches nothing is still returned, with no entry id,
/// so its source snapshot stays.
pub fn pair_with_server(
    content: &str,
    server: &[Value],
) -> Result<Vec<PairedSource>, BibliographyError> {
    let entries = parse_bibtex_raw(content).map_err(BibliographyError::Parse)?;
    let mut used = vec![false; server.len()];
    let mut paired: Vec<Option<usize>> = vec![None; entries.len()];
    let mut records_of: HashMap<String, Vec<usize>> = HashMap::new();
    for (pos, record) in server.iter().enumerate() {
        if let Some(doi) = server_doi(record) {
            records_of.entry(doi).or_default().push(pos);
        }
    }
    let dois: Vec<Option<String>> = entries.iter().map(source_doi).collect();
    for by_title in [true, false] {
        for (index, entry) in entries.iter().enumerate() {
            let records = dois[index].as_ref().and_then(|doi| records_of.get(doi));
            let (None, Some(records)) = (paired[index], records) else {
                continue;
            };
            let title = loose_title(field_raw(entry, "title").unwrap_or(""));
            let matches = |pos: usize| {
                !by_title
                    || (!title.is_empty() && loose_title(&server_title(&server[pos])) == title)
            };
            if let Some(pos) = records
                .iter()
                .copied()
                .find(|pos| !used[*pos] && matches(*pos))
            {
                used[pos] = true;
                paired[index] = Some(pos);
            }
        }
    }
    let mut source_left: Vec<usize> = paired
        .iter()
        .enumerate()
        .filter_map(|(index, slot)| slot.is_none().then_some(index))
        .collect();
    let mut server_left: Vec<usize> = used
        .iter()
        .enumerate()
        .filter_map(|(index, taken)| (!taken).then_some(index))
        .collect();
    // Identifiers before a title. A match has to be unique on both sides.
    take_unique_matches(
        &entries,
        server,
        &mut source_left,
        &mut server_left,
        &mut paired,
        |entry, record| same_id(source_eprint(entry), server_eprint(record)),
    );
    take_unique_matches(
        &entries,
        server,
        &mut source_left,
        &mut server_left,
        &mut paired,
        |entry, record| same_id(source_isbn(entry), server_isbn(record)),
    );
    take_unique_matches(
        &entries,
        server,
        &mut source_left,
        &mut server_left,
        &mut paired,
        |entry, record| {
            let key = entry.key.trim();
            !key.is_empty()
                && server_citation_key(record).is_some_and(|have| have.eq_ignore_ascii_case(key))
        },
    );
    take_unique_matches(
        &entries,
        server,
        &mut source_left,
        &mut server_left,
        &mut paired,
        |entry, record| same_id(source_page_url(entry), server_page_url(record)),
    );
    take_unique_matches(
        &entries,
        server,
        &mut source_left,
        &mut server_left,
        &mut paired,
        |entry, record| {
            let title = loose_title(field_raw(entry, "title").unwrap_or(""));
            if title.is_empty() || loose_title(&server_title(record)) != title {
                return false;
            }
            match (entry_year(entry), server_year(record)) {
                (Some(source_year), Some(record_year)) => source_year == record_year,
                (None, None) => true,
                _ => false,
            }
        },
    );
    let mut seen_keys = HashSet::new();
    let mut out = Vec::new();
    for (index, entry) in entries.iter().enumerate() {
        let source = to_source(entry, &mut seen_keys)?;
        let Some(server_index) = paired[index] else {
            out.push(PairedSource {
                entry_id: None,
                doi: source_doi(entry),
                source,
            });
            continue;
        };
        let record = &server[server_index];
        out.push(PairedSource {
            entry_id: record
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string),
            doi: server_doi(record).or_else(|| source_doi(entry)),
            source,
        });
    }
    Ok(out)
}

fn take_unique_matches(
    entries: &[RawBibEntry],
    server: &[Value],
    source_left: &mut Vec<usize>,
    server_left: &mut Vec<usize>,
    paired: &mut [Option<usize>],
    matches: impl Fn(&RawBibEntry, &Value) -> bool,
) {
    let sources: Vec<usize> = source_left.clone();
    let servers: Vec<usize> = server_left.clone();
    let hit_of: Vec<(usize, Option<usize>)> = sources
        .iter()
        .copied()
        .map(|source_index| {
            (
                source_index,
                single_hit(&entries[source_index], server, &servers, &matches),
            )
        })
        .collect();
    for (source_index, hit) in &hit_of {
        let Some(server_index) = *hit else {
            continue;
        };
        let claims = hit_of
            .iter()
            .filter(|(_, other)| *other == Some(server_index))
            .count();
        if claims != 1 {
            continue;
        }
        paired[*source_index] = Some(server_index);
        source_left.retain(|index| *index != *source_index);
        server_left.retain(|index| *index != server_index);
    }
}

/// The one server record `entry` matches, or nothing when it matches several.
fn single_hit(
    entry: &RawBibEntry,
    server: &[Value],
    servers: &[usize],
    matches: &impl Fn(&RawBibEntry, &Value) -> bool,
) -> Option<usize> {
    let mut found = None;
    for pos in servers {
        if !matches(entry, &server[*pos]) {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(*pos);
    }
    found
}

fn same_id(left: Option<String>, right: Option<String>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn source_eprint(entry: &RawBibEntry) -> Option<String> {
    field_raw(entry, "eprint")
        .or_else(|| field_raw(entry, "arxiv"))
        .and_then(normalize_eprint)
}

fn server_eprint(record: &Value) -> Option<String> {
    meta_str(record, "eprint")
        .or_else(|| meta_str(record, "arxiv"))
        .and_then(normalize_eprint)
}

fn normalize_eprint(raw: &str) -> Option<String> {
    let lower = raw.to_ascii_lowercase();
    let id = lower.strip_prefix("arxiv:").unwrap_or(lower.as_str());
    if id.is_empty() {
        None
    } else {
        Some(id.to_string())
    }
}

fn source_isbn(entry: &RawBibEntry) -> Option<String> {
    field_raw(entry, "isbn").and_then(normalize_isbn)
}

fn server_isbn(record: &Value) -> Option<String> {
    meta_str(record, "isbn").and_then(normalize_isbn)
}

fn normalize_isbn(raw: &str) -> Option<String> {
    let folded: String = raw
        .chars()
        .filter(|ch| ch.is_ascii_alphanumeric())
        .map(|ch| ch.to_ascii_uppercase())
        .collect();
    if folded.is_empty() {
        None
    } else {
        Some(folded)
    }
}

fn meta_str<'a>(record: &'a Value, name: &str) -> Option<&'a str> {
    let meta = record.get("metadata").unwrap_or(record);
    meta.get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn server_citation_key(record: &Value) -> Option<String> {
    let meta = record.get("metadata").unwrap_or(record);
    meta.get("citation_key")
        .or_else(|| meta.get("cite_key"))
        .or_else(|| record.pointer("/render/citation_key"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|key| !key.is_empty())
        .map(str::to_string)
}

fn server_title(record: &Value) -> String {
    let meta = record.get("metadata").unwrap_or(record);
    meta.get("title")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

/// The year of a server record, from `year` or from `date.year`.
pub(crate) fn server_year(record: &Value) -> Option<i32> {
    let meta = record.get("metadata").unwrap_or(record);
    meta.get("year")
        .and_then(year_value)
        .or_else(|| meta.pointer("/date/year").and_then(year_value))
}

/// A year of four digits, stored as a number or as text.
pub(crate) fn year_value(value: &Value) -> Option<i32> {
    match value {
        Value::String(text) => first_year(text),
        _ => value
            .as_i64()
            .and_then(|year| i32::try_from(year).ok())
            .filter(|year| (1000..3000).contains(year)),
    }
}

fn entry_year(entry: &RawBibEntry) -> Option<i32> {
    field_raw(entry, "year").and_then(first_year)
}

pub(crate) fn loose_title(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        if ch == '{' || ch == '}' {
            continue;
        }
        if ch.is_whitespace() {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
        } else {
            out.extend(ch.to_lowercase());
        }
    }
    out.trim().to_string()
}

#[cfg(test)]
pub fn render_bibliography(entries: &[BibSource]) -> Result<String, CitationKeyExhausted> {
    let mut used = HashSet::new();
    let mut out = String::new();
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        out.push_str(&render_entry(entry, &mut used)?);
    }
    Ok(out)
}

pub fn render_entry(
    entry: &BibSource,
    used: &mut HashSet<String>,
) -> Result<String, CitationKeyExhausted> {
    let mut key = safe_key(&entry.key);
    if key.is_empty() {
        key = generate_key(entry);
    }
    if key.is_empty() {
        key = "ref".into();
    }
    key = dedup_key(key, used)?;
    let entry_type = entry.entry_type.trim().to_ascii_lowercase();
    let entry_type = if is_field_name(&entry_type) {
        entry_type.as_str()
    } else {
        "misc"
    };
    let mut lines = Vec::new();
    for (index, (name, value)) in entry.fields.iter().enumerate() {
        let name = name.trim();
        if !is_field_name(name)
            || name.eq_ignore_ascii_case("citation_key")
            || name.eq_ignore_ascii_case("entry_type")
        {
            continue;
        }
        let separator = entry
            .separators
            .get(index)
            .map(String::as_str)
            .filter(|text| text.trim() == "=")
            .unwrap_or(" = ");
        if let Some(line) = format_field_line(name, value, separator) {
            lines.push(line);
        }
    }
    Ok(format!(
        "@{entry_type}{{{key},\n{}\n}}\n",
        lines.join(",\n")
    ))
}

/// Fill only fields the source does not already have.
pub fn fill_empty(entry: &mut BibSource, additions: &[(String, String)]) {
    for (name, value) in additions {
        let name = name.trim().to_ascii_lowercase();
        let value = value.trim();
        if name.is_empty() || value.is_empty() {
            continue;
        }
        let present = entry
            .field(&name)
            .is_some_and(|have| !have.trim().is_empty());
        if !present {
            entry.set_field(&name, value.to_string());
        }
    }
}

/// Text that the caller wrote, ready for a field.
pub fn prepare_field_value(value: &str) -> String {
    escape_latex_specials(&print_file_commands(&unicode_dashes_to_tex(value)))
}

pub fn escape_latex_specials(value: &str) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        if let Some(end) =
            verbatim_command_end(&chars, index).or_else(|| math_span_end(&chars, index))
        {
            for ch in &chars[index..end] {
                out.push(*ch);
            }
            index = end;
            continue;
        }
        let ch = chars[index];
        if matches!(ch, '&' | '%' | '#' | '_') && !is_escaped(&chars, index) {
            out.push('\\');
        }
        out.push(ch);
        index += 1;
    }
    out
}

/// Commands that do more than set text: they read or write a file, run a
/// program, end the document, or change what another command means.
const ACTIVE_COMMANDS: &str = "\
    AddToHook AtBeginDocument AtEndDocument DeclareDocumentCommand DeclareRobustCommand \
    ExpandArgs ExplSyntaxOn IfFileExists InputIfFileExists LoadClass NewDocumentCommand \
    ProvideDocumentCommand RenewDocumentCommand RequirePackage ShellEscape UseName VerbatimInput \
    addbibresource begin bibliography bye catcode csdef csname csuse def directlua documentclass \
    edef end endcsname endinput expandafter filedump futurelet gdef immediate import include \
    includegraphics includepdf input inputminted latelua let letcs loop lstinputlisting luadirect \
    luaexec makeatletter makeatother newcommand openin openout pdffiledump pdfximage \
    providecommand read readline \
    renewcommand scantextokens scantokens special subfile subimport typein usepackage \
    verbatiminput write xdef";

/// Environments that set text. `\begin{input}` runs `\input`, and `filecontents`
/// writes a file, so an entry of the caller keeps only these.
const TEXT_ENVIRONMENTS: &str = "\
    Bmatrix Vmatrix align alignat aligned alignedat array bmatrix cases center description \
    displaymath enumerate eqnarray equation flalign flushleft flushright gather gathered itemize \
    list math matrix multline pmatrix quotation quote smallmatrix split subequations tabular \
    verse vmatrix";

fn is_listed(list: &str, name: &str) -> bool {
    list.split_whitespace().any(|listed| listed == name)
}

fn is_active_command(name: &str) -> bool {
    // A condition without an end skips the rest of the file. `\iff` is a symbol.
    is_condition(name) || is_listed(ACTIVE_COMMANDS, name)
}

fn is_condition(name: &str) -> bool {
    name.starts_with("if") && name != "iff"
}

/// Text of a record, in which such a command is printed and not obeyed.
///
/// Whoever deposits a work writes its record, and TeX would run the command
/// with the rights of the person who cites the work. Accents, fonts and
/// formulas stay as they are.
pub(crate) fn print_active_commands(value: &str) -> String {
    print_commands(value, r"\textbackslash{}", |name, _| {
        is_active_command(name)
    })
}

/// Text of an entry that the caller imported or typed.
///
/// It keeps the conditions and the environments that publishers write into
/// their files, such as `\ifmmode \check{S}\else \v{S}\fi`. A command that
/// reads or writes a file, runs a program or changes what another command
/// means is printed, because the entry may come from a stranger's file.
fn print_file_commands(value: &str) -> String {
    print_commands(value, r"\textbackslash{}", touches_files)
}

/// An address of such an entry. A `\url{...}` around it stays.
fn encode_file_commands(value: &str) -> String {
    let mut address = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '^' && chars.peek() == Some(&'^') {
            address.push_str("%5E");
        } else {
            address.push(ch);
        }
    }
    print_commands(&address, "%5C", touches_files)
}

fn touches_files(name: &str, rest: &[char]) -> bool {
    match name {
        "begin" | "end" => !names_text_environment(rest),
        _ => is_active_command(name) && !is_condition(name),
    }
}

/// Whether `rest` starts with the braced name of an environment for text.
fn names_text_environment(rest: &[char]) -> bool {
    let Some((&'{', inside)) = rest.split_first() else {
        return false;
    };
    let Some(end) = inside.iter().position(|ch| *ch == '}') else {
        return false;
    };
    let name: String = inside[..end].iter().collect();
    is_listed(
        TEXT_ENVIRONMENTS,
        name.strip_suffix('*').unwrap_or(name.as_str()),
    )
}

/// `value` with `printed` for the backslash of each command that `active`
/// names. `active` gets the name and the text behind it.
fn print_commands(value: &str, printed: &str, active: impl Fn(&str, &[char]) -> bool) -> String {
    let mut chars: Vec<char> = value.chars().collect();
    // TeX reads `^^69` as an `i`, in the name of a command too.
    chars.dedup_by(|next, kept| *next == '^' && *kept == '^');
    let mut out = String::with_capacity(value.len());
    let mut index = 0;
    while index < chars.len() {
        if chars[index] != '\\' {
            out.push(chars[index]);
            index += 1;
            continue;
        }
        let Some((name, end)) = command_name(&chars, index + 1) else {
            out.extend(chars.iter().skip(index).take(2));
            index += 2;
            continue;
        };
        out.push_str(if active(&name, &chars[end..]) {
            printed
        } else {
            r"\"
        });
        out.push_str(&name);
        index = end;
    }
    out
}

/// Index after the formula or the command that starts at `index`. A command
/// is a backslash with a name or with one other character.
pub(crate) fn formula_or_command_end(chars: &[char], index: usize) -> Option<usize> {
    if chars.get(index) != Some(&'\\') {
        return math_span_end(chars, index);
    }
    let end = command_name(chars, index + 1).map_or(index + 2, |(_, end)| end);
    Some(end.min(chars.len()))
}

/// Byte after a complete `\url{...}` or `\href{...}{...}` that starts at `index`.
///
/// Arguments of those commands are copied unchanged, so a path underscore is
/// not turned into `\_`. An incomplete command is not treated as protected.
fn verbatim_command_end(chars: &[char], index: usize) -> Option<usize> {
    if chars.get(index) != Some(&'\\') {
        return None;
    }
    let (name, mut cursor) = command_name(chars, index + 1)?;
    let groups = match name.as_str() {
        "url" => 1,
        "href" => 2,
        _ => return None,
    };
    for _ in 0..groups {
        if chars.get(cursor) != Some(&'{') {
            return None;
        }
        cursor = end_of_brace_group(chars, cursor)?;
    }
    Some(cursor)
}

fn command_name(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut end = start;
    while end < chars.len() && chars[end].is_ascii_alphabetic() {
        end += 1;
    }
    if end == start {
        None
    } else {
        Some((chars[start..end].iter().collect(), end))
    }
}

/// Byte after a complete `$...$` or `$$...$$` that starts at `index`.
///
/// A `$` preceded by an odd number of backslashes is escaped (`\$`, `\\\$`)
/// and neither opens nor closes math. An even number (`\\$`) leaves a real
/// delimiter. An unclosed opener is not protected.
fn math_span_end(chars: &[char], index: usize) -> Option<usize> {
    if chars.get(index) != Some(&'$') || is_escaped(chars, index) {
        return None;
    }
    if chars.get(index + 1) == Some(&'$') {
        let mut cursor = index + 2;
        while cursor + 1 < chars.len() {
            if chars[cursor] == '$' && chars[cursor + 1] == '$' && !is_escaped(chars, cursor) {
                return Some(cursor + 2);
            }
            cursor += 1;
        }
        return None;
    }
    let mut cursor = index + 1;
    while cursor < chars.len() {
        if chars[cursor] == '$' && !is_escaped(chars, cursor) {
            return Some(cursor + 1);
        }
        cursor += 1;
    }
    None
}

/// True when an odd run of `\` characters immediately before `index` escapes it.
fn is_escaped(chars: &[char], index: usize) -> bool {
    let mut slashes = 0usize;
    let mut cursor = index;
    while cursor > 0 && chars[cursor - 1] == '\\' {
        slashes += 1;
        cursor -= 1;
    }
    slashes % 2 == 1
}

fn end_of_brace_group(chars: &[char], open: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut index = open;
    while index < chars.len() {
        match chars[index] {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(index + 1);
                }
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// `value` with a partner for every brace, so that it ends with its field.
///
/// BibTeX counts each `{` and `}`, an escaped one too. A `}` that closes
/// nothing is left out, and a `{` that nothing closes is closed at the end. An
/// escaped brace without a partner is left out with its backslash. In an
/// address such a brace is percent-encoded. A balanced value is not changed.
pub(crate) fn balance_braces(value: &str, address: bool) -> String {
    let chars: Vec<char> = value.chars().collect();
    let mut open = Vec::new();
    let mut lone = Vec::new();
    for (index, ch) in chars.iter().enumerate() {
        if *ch == '{' {
            open.push(index);
        } else if *ch == '}' && open.pop().is_none() {
            lone.push(index);
        }
    }
    // Whatever is still open comes after the last `}` without a partner.
    lone.append(&mut open);
    let mut out = String::with_capacity(value.len() + lone.len());
    let mut copied = 0;
    let mut unclosed = 0;
    for index in lone {
        let escaped = is_escaped(&chars, index);
        if chars[index] == '{' && !escaped && !address {
            unclosed += 1;
            continue;
        }
        out.extend(&chars[copied..index - usize::from(escaped)]);
        if address {
            out.push_str(if chars[index] == '{' { "%7B" } else { "%7D" });
        }
        copied = index + 1;
    }
    out.extend(&chars[copied..]);
    out.push_str(&"}".repeat(unclosed));
    out
}

/// Whether a bare value ends with its field: every brace and quote is closed,
/// and outside of them there are only names, white space and `#`.
fn is_closed_expression(expr: &str) -> bool {
    let mut depth = 0usize;
    let mut quoted = false;
    for ch in expr.chars() {
        match ch {
            '{' => depth += 1,
            '}' if depth == 0 => return false,
            '}' => depth -= 1,
            '"' if depth == 0 => quoted = !quoted,
            '%' | '\'' | '(' | ')' | ',' | '=' if depth == 0 && !quoted => return false,
            _ => {}
        }
    }
    depth == 0 && !quoted
}

/// A citation key without the characters that would end it.
pub(crate) fn safe_key(key: &str) -> String {
    key.chars()
        .filter(|ch| !(ch.is_whitespace() || ch.is_control() || matches!(ch, ',' | '{' | '}')))
        .collect()
}

/// Whether BibTeX reads `name` as one name, of a field or of an entry type.
pub(crate) fn is_field_name(name: &str) -> bool {
    !name.is_empty()
        && !name.chars().any(|ch| {
            ch.is_whitespace()
                || ch.is_control()
                || matches!(
                    ch,
                    '"' | '#' | '%' | '\'' | '(' | ')' | ',' | '=' | '{' | '}' | '\\'
                )
        })
}

pub fn unicode_dashes_to_tex(value: &str) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        match ch {
            '—' | '―' => out.push_str("---"),
            '–' | '‒' => out.push_str("--"),
            '\u{2010}' | '\u{2011}' => out.push('-'),
            _ => out.push(ch),
        }
    }
    out
}

/// Replaces Unicode hyphens (`U+2010`, `U+2011`) with ASCII `-` so TeX fonts do not drop them.
pub(crate) fn unicode_hyphens_to_ascii(value: &str) -> String {
    value.replace(['\u{2010}', '\u{2011}'], "-")
}

/// Field and type differences between two bibliographies.
///
/// Entries are aligned by DOI, then by a brace-stripped title, then by
/// position. `entries_differing` counts an entry whose type or fields differ.
/// A key change alone does not. Values are compared after collapsing
/// whitespace. A source value is escaped before that comparison, except
/// `doi`, `url`, `eprint`, and a bare macro, which are compared as written.
/// Unicode em and en dashes are compared as written; `U+2010` and `U+2011`
/// outside address fields compare as `-`.
#[cfg(test)]
pub fn diff_bibliographies(source: &str, exported: &str) -> Result<BibliographyDiff, String> {
    compare_bibliographies(source, exported, true)
}

#[cfg(test)]
fn compare_bibliographies(
    source: &str,
    exported: &str,
    canonical: bool,
) -> Result<BibliographyDiff, String> {
    let source_entries = parse_bibtex_raw(source)?;
    let export_entries = parse_bibtex_raw(exported)?;
    let export_of = align(&source_entries, &export_entries);
    let mut diff = BibliographyDiff {
        source_entries: source_entries.len(),
        export_entries: export_entries.len(),
        key_changes: 0,
        type_changes: 0,
        entries_differing: 0,
        dropped_fields: 0,
        added_fields: 0,
        value_changes: 0,
    };
    for (index, entry) in source_entries.iter().enumerate() {
        let Some(other) = export_of[index].and_then(|pos| export_entries.get(pos)) else {
            diff.key_changes += 1;
            diff.entries_differing += 1;
            diff.dropped_fields += entry.fields.len();
            continue;
        };
        let mut field_diff = false;
        if entry.key != other.key {
            diff.key_changes += 1;
        }
        if entry.entry_type != other.entry_type {
            diff.type_changes += 1;
            field_diff = true;
        }
        let source_fields = field_map(entry);
        let export_fields = field_map(other);
        for (name, value) in &source_fields {
            match export_fields.get(name) {
                None => {
                    diff.dropped_fields += 1;
                    field_diff = true;
                }
                Some(exported) if !values_equal(name, value, exported, canonical) => {
                    diff.value_changes += 1;
                    field_diff = true;
                }
                Some(_) => {}
            }
        }
        for name in export_fields.keys() {
            if !source_fields.contains_key(name) {
                diff.added_fields += 1;
                field_diff = true;
            }
        }
        if field_diff {
            diff.entries_differing += 1;
        }
    }
    Ok(diff)
}

#[cfg(test)]
fn values_equal(name: &str, source: &str, exported: &str, canonical: bool) -> bool {
    let source = collapse_whitespace(source);
    let exported = collapse_whitespace(exported);
    let address = matches!(name, "doi" | "url" | "eprint");
    let bare = bare_expr(&source).is_some();
    if canonical && !address {
        let normalized = if bare {
            unicode_hyphens_to_ascii(&source)
        } else {
            escape_latex_specials(&unicode_hyphens_to_ascii(&source))
        };
        normalized == exported
    } else {
        source == exported
    }
}

#[cfg(test)]
fn collapse_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
fn field_map(entry: &RawBibEntry) -> HashMap<String, String> {
    entry
        .fields
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect()
}

#[cfg(test)]
fn align(source: &[RawBibEntry], exported: &[RawBibEntry]) -> Vec<Option<usize>> {
    let mut used = vec![false; exported.len()];
    let mut paired = vec![None; source.len()];
    for (index, entry) in source.iter().enumerate() {
        let Some(doi) = source_doi(entry) else {
            continue;
        };
        if let Some(pos) = exported.iter().enumerate().position(|(pos, other)| {
            !used[pos] && source_doi(other).as_deref() == Some(doi.as_str())
        }) {
            used[pos] = true;
            paired[index] = Some(pos);
        }
    }
    for (index, entry) in source.iter().enumerate() {
        if paired[index].is_some() {
            continue;
        }
        let title = match_title(field_raw(entry, "title").unwrap_or(""));
        if title.is_empty() {
            continue;
        }
        let hits: Vec<usize> = exported
            .iter()
            .enumerate()
            .filter(|(pos, other)| {
                !used[*pos] && match_title(field_raw(other, "title").unwrap_or("")) == title
            })
            .map(|(pos, _)| pos)
            .collect();
        if hits.len() == 1 {
            used[hits[0]] = true;
            paired[index] = Some(hits[0]);
        }
    }
    for (index, slot) in paired.iter_mut().enumerate() {
        if slot.is_some() {
            continue;
        }
        if index < exported.len() && !used[index] {
            used[index] = true;
            *slot = Some(index);
        }
    }
    paired
}

#[cfg(test)]
fn match_title(value: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for ch in value.chars() {
        match ch {
            '{' | '}' => {}
            '—' | '―' | '–' | '‒' | '\u{2010}' | '\u{2011}' | '-' => {
                if !dash {
                    out.push('-');
                    dash = true;
                }
            }
            ch if ch.is_whitespace() => {
                dash = false;
                out.push(' ');
            }
            ch => {
                dash = false;
                out.extend(ch.to_lowercase());
            }
        }
    }
    collapse_whitespace(&out)
}

fn to_source(
    entry: &RawBibEntry,
    used: &mut HashSet<String>,
) -> Result<BibSource, CitationKeyExhausted> {
    let mut key = entry.key.trim().to_string();
    if key.is_empty() {
        let draft = BibSource {
            key: String::new(),
            entry_type: entry.entry_type.clone(),
            fields: entry.fields.clone(),
            separators: entry.separators.clone(),
        };
        key = generate_key(&draft);
    }
    if key.is_empty() {
        key = "ref".into();
    }
    key = dedup_key(key, used)?;
    Ok(BibSource {
        key,
        entry_type: entry.entry_type.clone(),
        fields: entry.fields.clone(),
        separators: entry.separators.clone(),
    })
}

pub(crate) fn normalized_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn source_page_url(entry: &RawBibEntry) -> Option<String> {
    field_raw(entry, "url").and_then(normalized_url)
}

fn server_page_url(record: &Value) -> Option<String> {
    meta_str(record, "url").and_then(normalized_url)
}

/// The first valid DOI among every `doi` field and then every `url` field.
fn source_doi(entry: &RawBibEntry) -> Option<String> {
    for name in ["doi", "url"] {
        for (_, value) in entry
            .fields
            .iter()
            .filter(|(field, _)| field.eq_ignore_ascii_case(name))
        {
            if let Some(doi) = crate::bib_audit::clean_doi(value) {
                return Some(doi);
            }
        }
    }
    None
}

fn server_doi(entry: &Value) -> Option<String> {
    let raw = entry_doi(entry)?;
    let normalized = normalize_doi_token(&raw);
    crate::bib_audit::clean_doi(&normalized).or(Some(normalized))
}

fn field_raw<'a>(entry: &'a RawBibEntry, name: &str) -> Option<&'a str> {
    entry
        .fields
        .iter()
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn generate_key(entry: &BibSource) -> String {
    let author = entry.field("author").unwrap_or("");
    let family = bib_names::parse_list(author)
        .into_iter()
        .next()
        .map(|name| fold_key(&name.last))
        .filter(|family| !family.is_empty())
        .unwrap_or_else(|| "unknown".into());
    let mut key = family;
    key.push_str(&title_key_words(entry.field("title").unwrap_or("")));
    if let Some(year) = entry.field("year").and_then(first_year) {
        key.push_str(&year.to_string());
    }
    key
}

fn title_key_words(title: &str) -> String {
    const STOP: &[&str] = &[
        "a", "an", "the", "of", "and", "for", "in", "on", "to", "with", "via", "from", "by", "or",
        "at", "as", "its",
    ];
    let plain = brace_text(title);
    let mut out = String::new();
    let mut count = 0;
    for raw in plain.split_whitespace() {
        if count == 3 {
            break;
        }
        let folded = fold_key(raw);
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

fn brace_text(value: &str) -> String {
    let mut out = String::new();
    let mut chars = value.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            while chars.peek().is_some_and(|next| next.is_ascii_alphabetic()) {
                chars.next();
            }
            continue;
        }
        if ch != '{' && ch != '}' {
            out.push(ch);
        }
    }
    out
}

fn fold_key(value: &str) -> String {
    let plain = brace_text(value);
    let mut out = String::new();
    for ch in plain.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        }
    }
    out
}

pub(crate) fn first_year(value: &str) -> Option<i32> {
    let digits: String = value
        .chars()
        .skip_while(|ch| !ch.is_ascii_digit())
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    if digits.len() != 4 {
        return None;
    }
    let year = digits.parse::<i32>().ok()?;
    (1000..3000).contains(&year).then_some(year)
}

/// A stored value that must be emitted as a BibTeX expression, not wrapped in braces.
const BARE_VALUE: char = '\u{1}';

pub(crate) fn bare_value(expr: &str) -> String {
    format!("{BARE_VALUE}{expr}")
}

pub(crate) fn bare_expr(value: &str) -> Option<&str> {
    value.strip_prefix(BARE_VALUE)
}

/// A value that was typed as text. It never counts as a BibTeX expression.
pub(crate) fn text_value(value: &str) -> &str {
    value.trim_start_matches(BARE_VALUE)
}

/// One `name = {value}` line, or nothing for an empty value.
pub(crate) fn format_field_line(name: &str, value: &str, separator: &str) -> Option<String> {
    let folded = name.to_ascii_lowercase();
    let address = matches!(folded.as_str(), "doi" | "url" | "eprint");
    if let Some(expr) = bare_expr(value).map(str::trim) {
        if expr.is_empty() {
            return None;
        }
        if is_closed_expression(expr) {
            let expr = print_file_commands(expr);
            let expr = if address {
                expr
            } else {
                unicode_hyphens_to_ascii(&expr)
            };
            return Some(format!("  {name}{separator}{expr}"));
        }
    }
    let value = text_value(value).trim();
    let value = if address {
        balance_braces(&encode_file_commands(value), true)
    } else {
        balance_braces(
            &escape_latex_specials(&print_file_commands(&unicode_hyphens_to_ascii(value))),
            false,
        )
    };
    if value.trim().is_empty() {
        return None;
    }
    Some(format!("  {name}{separator}{{{value}}}"))
}

/// Longest disambiguating suffix. `a`–`z`, then `aa`–`zz`, and then stop.
const MAX_SUFFIX_CHARS: usize = 2;

/// No suffix of `a`–`z` or `aa`–`zz` was free for `base`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitationKeyExhausted {
    pub base: String,
}

impl std::fmt::Display for CitationKeyExhausted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "no free citation key for \"{}\" after suffixes a-z and aa-zz",
            self.base
        )
    }
}

impl std::error::Error for CitationKeyExhausted {}

/// A bibliography could not be paired or its citation keys ran out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BibliographyError {
    Parse(String),
    CitationKey(CitationKeyExhausted),
}

impl std::fmt::Display for BibliographyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Parse(message) => f.write_str(message),
            Self::CitationKey(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for BibliographyError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Parse(_) => None,
            Self::CitationKey(error) => Some(error),
        }
    }
}

impl From<CitationKeyExhausted> for BibliographyError {
    fn from(error: CitationKeyExhausted) -> Self {
        Self::CitationKey(error)
    }
}

/// Return `key` when it is free. Otherwise append `a`, `b`, `c`, through `z`, then `aa` through `zz`.
///
/// The first twenty-six collisions are the single letters this exporter already
/// wrote. A further collision past `zz` is [`CitationKeyExhausted`].
pub(crate) fn dedup_key(
    key: String,
    used: &mut HashSet<String>,
) -> Result<String, CitationKeyExhausted> {
    if used.insert(key.clone()) {
        return Ok(key);
    }
    let base = key;
    let mut suffix = String::new();
    while next_letter_suffix(&mut suffix) {
        let candidate = format!("{base}{suffix}");
        if used.insert(candidate.clone()) {
            return Ok(candidate);
        }
    }
    Err(CitationKeyExhausted { base })
}

/// Advance `suffix` through `a`–`z`, then `aa`–`zz`. Returns false at the cap.
fn next_letter_suffix(suffix: &mut String) -> bool {
    if suffix.is_empty() {
        suffix.push('a');
        return true;
    }
    let mut chars: Vec<char> = suffix.chars().collect();
    let mut index = chars.len();
    while index > 0 {
        index -= 1;
        if chars[index] != 'z' {
            let next = u32::from(chars[index]) + 1;
            chars[index] = char::from_u32(next).unwrap_or(chars[index]);
            *suffix = chars.into_iter().collect();
            return true;
        }
        chars[index] = 'a';
    }
    if chars.len() >= MAX_SUFFIX_CHARS {
        return false;
    }
    chars.insert(0, 'a');
    *suffix = chars.into_iter().collect();
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn round_trip(bib: &str) -> String {
        let entries = parse_bibtex_raw(bib).unwrap();
        let mut used = HashSet::new();
        let sources: Vec<BibSource> = entries
            .iter()
            .map(|entry| to_source(entry, &mut used))
            .collect::<Result<_, _>>()
            .unwrap();
        render_bibliography(&sources).unwrap()
    }

    #[test]
    fn source_key_is_kept_and_a_missing_key_is_generated() {
        let kept = round_trip("@article{voter2007,\n  title = {A title},\n  author = {Voter, Arthur F.},\n  year = {2007}\n}\n");
        assert!(kept.starts_with("@article{voter2007,"), "{kept}");
        assert!(!kept.contains("voterATitle2007"), "{kept}");
        let generated = round_trip("@article{,\n  title = {A title about atoms},\n  author = {van der Spoel, David},\n  year = {2001}\n}\n");
        assert!(generated.contains("@article{spoel"), "{generated}");
        assert!(!generated.contains("@article{,"), "{generated}");
    }

    #[test]
    fn a_capitalized_doi_field_keeps_its_underscore() {
        let bib = "@article{capdoi,\n  DOI={10.1000/a_b}\n}\n";
        let out = round_trip(bib);
        assert!(out.contains("DOI={10.1000/a_b}"), "{out}");
        assert!(!out.contains('\\'), "{out}");
    }

    #[test]
    fn replacing_a_field_does_not_emit_it_twice() {
        let entries = parse_bibtex_raw("@article{v,\n  title={T},\n  version={1}\n}\n").unwrap();
        let mut used = HashSet::new();
        let mut source = to_source(&entries[0], &mut used).unwrap();
        source.set_field("version", "2".into());
        let out = render_entry(&source, &mut HashSet::new()).unwrap();
        assert!(out.contains("title={T}"), "{out}");
        assert!(out.contains("version={2}"), "{out}");
        assert_eq!(out.matches("version").count(), 1, "{out}");
    }

    #[test]
    fn removing_a_field_keeps_the_next_separator() {
        let entries =
            parse_bibtex_raw("@article{v,\n  title={T},\n  note = {N},\n  year={2020}\n}\n")
                .unwrap();
        let mut used = HashSet::new();
        let mut source = to_source(&entries[0], &mut used).unwrap();
        source.remove_field("note");
        let out = render_entry(&source, &mut HashSet::new()).unwrap();
        assert!(out.contains("title={T}"), "{out}");
        assert!(out.contains("year={2020}"), "{out}");
        assert!(!out.contains("year ="), "{out}");
        assert!(!out.contains("note"), "{out}");
    }

    #[test]
    fn removing_a_field_with_no_separator_does_not_panic() {
        let mut source = BibSource {
            key: "k".into(),
            entry_type: "article".into(),
            fields: vec![("title".into(), "T".into()), ("year".into(), "2020".into())],
            separators: Vec::new(),
        };
        source.remove_field("title");
        assert_eq!(source.fields.len(), 1);
        assert_eq!(source.fields[0].0, "year");
        let out = render_entry(&source, &mut HashSet::new()).unwrap();
        assert!(out.contains("year = {2020}"), "{out}");
        assert!(!out.contains("title"), "{out}");
    }

    #[test]
    fn citation_key_and_entry_type_fields_are_not_emitted() {
        let source = BibSource {
            key: "kept".into(),
            entry_type: "article".into(),
            fields: vec![
                ("citation_key".into(), "other".into()),
                ("entry_type".into(), "book".into()),
                ("title".into(), "T".into()),
            ],
            separators: vec![" = ".into(), " = ".into(), " = ".into()],
        };
        let out = render_entry(&source, &mut HashSet::new()).unwrap();
        assert!(out.starts_with("@article{kept,"), "{out}");
        assert!(out.contains("title = {T}"), "{out}");
        assert!(!out.contains("citation_key"), "{out}");
        assert!(!out.contains("entry_type"), "{out}");
        assert!(!out.contains("book"), "{out}");
    }

    #[test]
    fn dropped_source_fields_are_kept() {
        let bib = r#"@inproceedings{clinger1990,
  title = {How to read},
  booktitle = {Proceedings of the {ACM} {SIGPLAN}},
  howpublished = {Zenodo},
  note = {Accessed 2026-11-17},
  version = {1.1.0},
  institution = {IETF},
  address = {Hoboken, NJ},
  type = {RFC},
  edition = {Second},
  series = {NATO Science Series},
  organization = {JCGM},
  editor = {{Zarr Developers}}
}
"#;
        let out = round_trip(bib);
        for field in [
            "booktitle = {Proceedings of the {ACM} {SIGPLAN}}",
            "howpublished = {Zenodo}",
            "note = {Accessed 2026-11-17}",
            "version = {1.1.0}",
            "institution = {IETF}",
            "address = {Hoboken, NJ}",
            "type = {RFC}",
            "edition = {Second}",
            "series = {NATO Science Series}",
            "organization = {JCGM}",
            "editor = {{Zarr Developers}}",
        ] {
            assert!(out.contains(field), "missing {field}\n{out}");
        }
    }

    #[test]
    fn source_entry_types_are_not_rewritten() {
        let bib = r#"@manual{h5md110,
  title = {{H5MD}},
  author = {{H5MD developers}},
  version = {1.1.0}
}
@incollection{voter2007,
  title = {Introduction to the kinetic {Monte} {Carlo} method},
  booktitle = {Radiation Effects in Solids},
  series = {NATO Science Series}
}
@misc{ieee754,
  title = {{IEEE} Standard},
  author = {{IEEE Computer Society}}
}
@techreport{bray2017,
  title = {The {JSON} format},
  institution = {IETF}
}
@phdthesis{student2020,
  title = {A thesis}
}
@software{chemfiles2023,
  title = {chemfiles}
}
@online{docs2026,
  title = {Getting started}
}
"#;
        let out = round_trip(bib);
        for header in [
            "@manual{h5md110,",
            "@incollection{voter2007,",
            "@misc{ieee754,",
            "@techreport{bray2017,",
            "@phdthesis{student2020,",
            "@software{chemfiles2023,",
            "@online{docs2026,",
        ] {
            assert!(out.contains(header), "missing {header}\n{out}");
        }
        assert!(!out.contains("@inbook"), "{out}");
    }

    #[test]
    fn braces_dashes_and_names_are_copied() {
        let bib = r#"@article{sample,
  title = {{IRA}: A Shape Matching Approach -- with {Monte} {Carlo}},
  author = {van der Spoel, David and de Buyl, Pierre and in 't Veld, Pieter J. and Steele, Jr., Guy L. and De Souza, Roger A. and Le Roux, Nicolas and S{\o}rensen, M. R. and B{\'e}land, Laurent Karim and Pober{\v{z}}nik, Matic and {Joint Committee for Guides in Metrology}},
  editor = {{Zarr Developers} and van der Walt, St{\'e}fan J.},
  pages = {5446--5457},
  number = {5--6},
  publisher = {Society for Industrial \& Applied Mathematics}
}
"#;
        let out = round_trip(bib);
        assert!(
            out.contains("title = {{IRA}: A Shape Matching Approach -- with {Monte} {Carlo}}"),
            "{out}"
        );
        assert!(out.contains("van der Spoel, David"), "{out}");
        assert!(out.contains("de Buyl, Pierre"), "{out}");
        assert!(out.contains("in 't Veld, Pieter J."), "{out}");
        assert!(out.contains("Steele, Jr., Guy L."), "{out}");
        assert!(out.contains("De Souza, Roger A."), "{out}");
        assert!(out.contains("Le Roux, Nicolas"), "{out}");
        assert!(!out.contains("Souza, Roger A. De"), "{out}");
        assert!(!out.contains("Roux, Nicolas Le"), "{out}");
        assert!(out.contains("S{\\o}rensen, M. R."), "{out}");
        assert!(!out.contains("So/rensen"), "{out}");
        assert!(!out.contains('ø'), "{out}");
        assert!(out.contains("B{\\'e}land, Laurent Karim"), "{out}");
        assert!(!out.contains("B{\\'e}land, L."), "{out}");
        assert!(out.contains("Pober{\\v{z}}nik, Matic"), "{out}");
        assert!(
            out.contains("{Joint Committee for Guides in Metrology}"),
            "{out}"
        );
        assert!(
            out.contains("editor = {{Zarr Developers} and van der Walt, St{\\'e}fan J.}"),
            "{out}"
        );
        assert!(out.contains("pages = {5446--5457}"), "{out}");
        assert!(out.contains("number = {5--6}"), "{out}");
        assert!(
            out.contains("publisher = {Society for Industrial \\& Applied Mathematics}"),
            "{out}"
        );
        assert!(!out.contains("\\\\&"), "{out}");
        assert!(!out.contains('–'), "{out}");
    }

    #[test]
    fn a_bare_ampersand_is_escaped_once() {
        let out = round_trip("@book{higham,\n  publisher = {Society for Industrial & Applied Mathematics},\n  title = {Accuracy and Stability}\n}\n");
        assert!(
            out.contains("publisher = {Society for Industrial \\& Applied Mathematics}"),
            "{out}"
        );
        assert!(!out.contains("\\\\&"), "{out}");
        let twice = prepare_field_value(r"Society for Industrial \& Applied Mathematics");
        assert_eq!(twice, r"Society for Industrial \& Applied Mathematics");
    }

    #[test]
    fn ascii_hyphen_pages_are_not_rewritten() {
        let out = round_trip("@inproceedings{thakur,\n  pages = {23-32},\n  title = {MPI-IO}\n}\n");
        assert!(out.contains("pages = {23-32}"), "{out}");
        assert!(!out.contains("23--32"), "{out}");
    }

    #[test]
    fn enrichment_fills_only_an_empty_field() {
        let mut source = BibSource {
            key: "k".into(),
            entry_type: "article".into(),
            fields: vec![
                ("title".into(), "Source title".into()),
                ("pages".into(), "1--5".into()),
            ],

            separators: Vec::new(),
        };
        fill_empty(
            &mut source,
            &[
                ("title".into(), "Resolver title".into()),
                ("volume".into(), "74".into()),
                ("pages".into(), "9--9".into()),
                ("issn".into(), "0000-0000".into()),
            ],
        );
        assert_eq!(source.field("title"), Some("Source title"));
        assert_eq!(source.field("pages"), Some("1--5"));
        assert_eq!(source.field("volume"), Some("74"));
        assert_eq!(source.field("issn"), Some("0000-0000"));
    }

    #[test]
    fn a_kept_title_keeps_its_em_dash() {
        let bib = "@article{quartzFmt2017,\n  title = {Quartz\u{2014}An efficient synthetic format},\n  year = {2017}\n}\n";
        let out = round_trip(bib);
        assert!(
            out.contains("Quartz\u{2014}An efficient synthetic format"),
            "{out}"
        );
        assert!(!out.contains("Quartz---"), "{out}");
    }

    #[test]
    fn a_kept_compound_title_keeps_its_em_dash() {
        let bib = "@article{pebbleSet2020,\n  title = {PebbleSet and Toolset\u{2014}Lightweight},\n  year = {2020}\n}\n";
        let out = round_trip(bib);
        assert!(
            out.contains("PebbleSet and Toolset\u{2014}Lightweight"),
            "{out}"
        );
        assert!(!out.contains("Toolset---"), "{out}");
    }

    #[test]
    fn a_kept_misc_title_keeps_its_em_dash() {
        let bib =
            "@misc{nimbusRead2026,\n  title = {Nimbus\u{2014}a fast reader},\n  year = {2026}\n}\n";
        let out = round_trip(bib);
        assert!(out.contains("Nimbus\u{2014}a fast reader"), "{out}");
        assert!(!out.contains("Nimbus---"), "{out}");
    }

    #[test]
    fn a_kept_field_keeps_padding_out_and_an_en_dash() {
        let source = BibSource {
            key: "k".into(),
            entry_type: "article".into(),
            fields: vec![
                ("title".into(), "  Keep\u{2014}this  ".into()),
                ("pages".into(), "1\u{2013}2".into()),
            ],

            separators: Vec::new(),
        };
        let out = render_bibliography(&[source]).unwrap();
        assert!(out.contains("title = {Keep\u{2014}this}"), "{out}");
        assert!(out.contains("pages = {1\u{2013}2}"), "{out}");
        assert!(!out.contains("---"), "{out}");
        assert!(!out.contains("--"), "{out}");
    }

    #[test]
    fn unicode_dashes_to_tex_maps_unicode_hyphens_to_ascii() {
        assert_eq!(
            unicode_dashes_to_tex(
                "Michaud\u{2010}Agrawal, non\u{2011}breaking, 1\u{2013}2, a\u{2014}b"
            ),
            "Michaud-Agrawal, non-breaking, 1--2, a---b"
        );
        assert_eq!(
            prepare_field_value("Free\u{2010}energy & non\u{2011}local"),
            r"Free-energy \& non-local"
        );
    }

    #[test]
    fn a_kept_source_maps_unicode_hyphens_while_keeping_em_and_en_dashes() {
        let bib = "@article{michaud2011,\n  author = {Michaud\u{2010}Agrawal, Naveen},\n  title = {Non\u{2011}equilibrium Quartz\u{2014}A Tool for Free\u{2010}Energy},\n  pages = {1\u{2013}9},\n  month = jan # \" pre\u{2010}print\",\n  note = \"pre\u{2010}print\" # \" non\u{2011}final\",\n  year = {2011}\n}\n";
        let out = round_trip(bib);
        assert!(out.contains("author = {Michaud-Agrawal, Naveen}"), "{out}");
        assert!(
            out.contains("title = {Non-equilibrium Quartz\u{2014}A Tool for Free-Energy}"),
            "{out}"
        );
        assert!(out.contains("pages = {1\u{2013}9}"), "{out}");
        assert!(out.contains("month = jan # { pre-print}"), "{out}");
        assert!(out.contains("note = {pre-print non-final}"), "{out}");
        assert!(!out.contains('\u{2010}'), "{out}");
        assert!(!out.contains('\u{2011}'), "{out}");
        let diff = diff_bibliographies(bib, &out).unwrap();
        assert_eq!(diff.entries_differing, 0, "{diff:?}");
        assert_eq!(diff.value_changes, 0, "{diff:?}");
    }

    #[test]
    fn escape_leaves_url_and_href_arguments_unchanged() {
        let out = escape_latex_specials(r"\url{https://ex.org/a_b%20c#d&e} and f_g 100% C#");
        assert_eq!(out, r"\url{https://ex.org/a_b%20c#d&e} and f\_g 100\% C\#");
        let href = escape_latex_specials(r"\href{https://ex.org/a_b}{see {c_d}} tail_e");
        assert_eq!(href, r"\href{https://ex.org/a_b}{see {c_d}} tail\_e");
        let open = escape_latex_specials(r"\url{http://a_b and c_d");
        assert!(open.contains(r"c\_d"), "{open}");
        let outside = escape_latex_specials(r"a_b \unknown{c_d}");
        assert!(outside.contains(r"a\_b"), "{outside}");
        assert!(outside.contains(r"c\_d"), "{outside}");
        assert_eq!(escape_latex_specials(r"\url"), r"\url");
        assert_eq!(escape_latex_specials(r"\href"), r"\href");
        assert_eq!(
            escape_latex_specials(r"{SO}$_4^{2-}$ and a_b"),
            r"{SO}$_4^{2-}$ and a\_b"
        );
        assert_eq!(escape_latex_specials(r"$$x_y$$ z_w"), r"$$x_y$$ z\_w");
        assert_eq!(escape_latex_specials(r"$$a_b$ c_d$$"), r"$$a_b$ c_d$$");
        let open_double = escape_latex_specials(r"$$a_b");
        assert!(open_double.contains(r"a\_b"), "{open_double}");
        assert_eq!(escape_latex_specials(r"$$a_b$"), r"$$a_b$");
        assert_eq!(escape_latex_specials(r"$a_b$"), r"$a_b$");
        assert_eq!(escape_latex_specials(r"$ab_$"), r"$ab_$");
        assert_eq!(escape_latex_specials(r"$a$b_c$"), r"$a$b\_c$");
        assert_eq!(escape_latex_specials(r"\$a_b$"), r"\$a\_b$");
        let open = escape_latex_specials(r"$a_b and c_d");
        assert!(open.contains(r"a\_b"), "{open}");
        assert!(open.contains(r"c\_d"), "{open}");
    }

    #[test]
    fn an_underscore_inside_url_or_href_is_not_escaped() {
        let bib = r#"@misc{nimbusHowtoLattice2026,
  howpublished = {\url{https://example.org/Howto_lattice.html}},
  note = {\href{https://ex.org/a_b}{see_c} and d_e},
  url = {https://example.org/a_b%20c#frag},
  doi = {10.5555/synth.a_b}
}
"#;
        let out = round_trip(bib);
        assert!(
            out.contains(r"howpublished = {\url{https://example.org/Howto_lattice.html}}"),
            "{out}"
        );
        assert!(!out.contains(r"Howto\_lattice"), "{out}");
        assert!(
            out.contains(r"note = {\href{https://ex.org/a_b}{see_c} and d\_e}"),
            "{out}"
        );
        assert!(!out.contains(r"a\_b"), "{out}");
        assert!(!out.contains(r"see\_c"), "{out}");
        assert!(
            out.contains("url = {https://example.org/a_b%20c#frag}"),
            "{out}"
        );
        assert!(out.contains("doi = {10.5555/synth.a_b}"), "{out}");
        assert!(!out.contains(r"\%"), "{out}");
        assert!(!out.contains(r"\#"), "{out}");
    }

    #[test]
    fn a_compact_field_keeps_its_equals_spacing() {
        let bib = "\
@article{compact2020,
  title={Compact title},
  year = {2020},
  doi={10.1000/compact}
}
";
        assert_eq!(round_trip(bib), bib);
    }

    #[test]
    fn an_underscore_inside_math_is_not_escaped() {
        let bib = "\
@article{ion2019,
  title = {{SO}$_4^{2-}$ and H_2O},
  year = {2019}
}
";
        let out = round_trip(bib);
        assert!(out.contains("{SO}$_4^{2-}$ and H\\_2O"), "{out}");
        assert!(!out.contains(r"\_4"), "{out}");
    }

    #[test]
    fn an_escaped_dollar_does_not_close_math_and_a_doubled_backslash_does() {
        assert_eq!(escape_latex_specials(r"$a_b\$c_d$"), r"$a_b\$c_d$");
        assert_eq!(escape_latex_specials(r"$a_b\$"), r"$a\_b\$");
        assert_eq!(escape_latex_specials(r"\\$a_b$"), r"\\$a_b$");
        assert_eq!(escape_latex_specials(r"a_b\\$c_d$"), r"a\_b\\$c_d$");
        assert_eq!(escape_latex_specials(r"$a_b\\$c_d$"), r"$a_b\\$c\_d$");
        assert_eq!(escape_latex_specials(r"$a_b\\\$c_d$"), r"$a_b\\\$c_d$");
        assert_eq!(escape_latex_specials(r"\$a_b$"), r"\$a\_b$");
        assert_eq!(escape_latex_specials(r"$$a_b\$$c_d$$"), r"$$a_b\$$c_d$$");
        assert_eq!(escape_latex_specials(r"$$a_b\\$$c_d$$"), r"$$a_b\\$$c\_d$$");
        let bib = r"
@article{synthMath,
  title = {Keep $a_b\$c_d$ and \\$e_f$},
  year = {2024}
}
";
        let out = round_trip(bib);
        assert!(out.contains(r"Keep $a_b\$c_d$ and \\$e_f$"), "{out}");
        assert!(!out.contains(r"c\_d"), "{out}");
        assert!(!out.contains(r"e\_f"), "{out}");
    }

    #[test]
    fn a_field_name_keeps_its_capital_letters() {
        let bib = "\
@article{note2026,
  title = {A note},
  archivePrefix = {arXiv},
  eprint = {1234.56789}
}
";
        let out = round_trip(bib);
        assert!(out.contains("archivePrefix = {arXiv}"), "{out}");
        assert!(!out.contains("archiveprefix"), "{out}");
    }

    #[test]
    fn a_repeated_field_keeps_the_first_spelling() {
        let bib = "\
@article{twice,
  Title = {First},
  title = {Second}
}
";
        let out = round_trip(bib);
        assert!(out.contains("Title = {Second}"), "{out}");
        assert!(!out.contains("title ="), "{out}");
    }

    #[test]
    fn a_manual_without_a_year_pairs_by_its_url() {
        let bib = "\
@manual{nimbus110,
  author = {{Nimbus developers}},
  title = {Nimbus format specification version 1.1.0},
  version = {1.1.0},
  url = {https://example.org/releases/nimbus-1.1.0.html}
}
";
        let server = vec![json!({
            "id": "nimbusdevelopersNimbusFormatSpecification",
            "render": {"citation_key": "nimbusdevelopersNimbusFormatSpecification"},
            "metadata": {
                "title": "Resolved manual page",
                "entry_type": "article",
                "authors": [{"family": "Nimbus developers"}],
                "url": "https://example.org/releases/nimbus-1.1.0.html/ "
            }
        })];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired.len(), 1, "{paired:?}");
        assert_eq!(
            paired[0].entry_id.as_deref(),
            Some("nimbusdevelopersNimbusFormatSpecification"),
            "{paired:?}"
        );
        assert_eq!(paired[0].source.entry_type, "manual");
        assert_eq!(paired[0].source.field("version"), Some("1.1.0"));
        assert_eq!(paired[0].doi, None);
    }

    #[test]
    fn duplicate_urls_stay_unpaired() {
        let bib = "\
@manual{one,
  title = {First page},
  url = {https://example.org/spec}
}
@manual{two,
  title = {Second page},
  url = {https://example.org/spec/}
}
";
        let server = vec![json!({
            "id": "s-spec",
            "metadata": {"title": "Elsewhere", "url": "https://example.org/spec"}
        })];
        let paired = pair_with_server(bib, &server).unwrap();
        assert!(
            paired.iter().all(|item| item.entry_id.is_none()),
            "{paired:?}"
        );
    }

    #[test]
    fn a_yearless_title_pairs_when_the_server_title_is_unique() {
        let bib = "\
@manual{spec,
  title = {{Nimbus} format specification},
  version = {1.1.0}
}
";
        let server = vec![json!({
            "id": "s-spec",
            "metadata": {
                "title": "Nimbus format specification",
                "entry_type": "article"
            }
        })];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired[0].entry_id.as_deref(), Some("s-spec"), "{paired:?}");
        assert_eq!(paired[0].source.field("version"), Some("1.1.0"));
    }

    #[test]
    fn a_blank_url_does_not_pair() {
        let bib = "@manual{one,\n  title = {One manual},\n  url = {/}\n}\n";
        let server = vec![json!({
            "id": "s-blank",
            "metadata": {"title": "Other manual", "url": "   "}
        })];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired[0].entry_id, None, "{paired:?}");
    }

    #[test]
    fn a_title_pairs_on_a_string_year_or_a_nested_date_year() {
        let bib = "\
@manual{stringy,
  title = {String year manual},
  year = {2017}
}
@manual{nested,
  title = {Nested year manual},
  year = {2018}
}
@manual{nestedtext,
  title = {Nested text manual},
  year = {2016}
}
@manual{ancient,
  title = {Out of range manual},
  year = {999}
}
";
        let server = vec![
            json!({"id": "s-string", "metadata": {"title": "String year manual", "year": "2017"}}),
            json!({"id": "s-nested", "metadata": {"title": "Nested year manual", "date": {"year": 2018}}}),
            json!({"id": "s-text", "metadata": {"title": "Nested text manual", "date": {"year": "2016"}}}),
            json!({"id": "s-ancient", "metadata": {"title": "Out of range manual", "year": 999}}),
        ];
        let paired = pair_with_server(bib, &server).unwrap();
        let id = |key: &str| {
            paired
                .iter()
                .find(|item| item.source.key == key)
                .and_then(|item| item.entry_id.clone())
        };
        assert_eq!(id("stringy").as_deref(), Some("s-string"), "{paired:?}");
        assert_eq!(id("nested").as_deref(), Some("s-nested"), "{paired:?}");
        assert_eq!(id("nestedtext").as_deref(), Some("s-text"), "{paired:?}");
        assert_eq!(id("ancient").as_deref(), Some("s-ancient"), "{paired:?}");
    }

    #[test]
    fn a_canonical_entry_is_byte_for_byte() {
        let bib = "\
@article{sample2001,
  title = {{IRA}: A shape with {Monte} {Carlo}},
  author = {van der Spoel, David and De Souza, Roger A.},
  year = {2001},
  journal = {The Journal of Chemical Physics},
  volume = {115},
  number = {5--6},
  pages = {5446--5457},
  doi = {10.1063/1.1}
}
";
        assert_eq!(round_trip(bib), bib);
    }

    #[test]
    fn pairing_uses_the_doi_and_keeps_an_unmatched_page() {
        let bib = "\
@article{kept,
  title = {Real title},
  doi = {10.1000/Kept}
}
@manual{web,
  title = {A page},
  url = {https://example.org/page}
}
";
        let server = vec![
            json!({"id": "e2", "metadata": {"title": "Resolver page"}}),
            json!({"id": "e1", "metadata": {"doi": "10.1000/kept", "title": "Other title", "entry_type": "misc"}}),
        ];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired.len(), 2);
        let by_key = |key: &str| paired.iter().find(|item| item.source.key == key).unwrap();
        assert_eq!(by_key("kept").entry_id.as_deref(), Some("e1"));
        assert_eq!(by_key("kept").source.field("title"), Some("Real title"));
        let web = by_key("web");
        assert_eq!(web.entry_id, None);
        assert_eq!(web.doi, None);
        assert_eq!(web.source.entry_type, "manual");
        assert_eq!(web.source.field("title"), Some("A page"));
        assert_eq!(web.source.field("url"), Some("https://example.org/page"));
    }

    #[test]
    fn a_command_that_does_more_than_set_text_is_printed() {
        for (value, printed) in [
            (
                r"\input{/etc/passwd}",
                r"\textbackslash{}input{/etc/passwd}",
            ),
            (
                r"\immediate\write18{id}",
                r"\textbackslash{}immediate\textbackslash{}write18{id}",
            ),
            (
                r"\csname input\endcsname x",
                r"\textbackslash{}csname input\textbackslash{}endcsname x",
            ),
            (r"\iffalse x", r"\textbackslash{}iffalse x"),
            (r"\^^69nput x", r"\^69nput x"),
            (r"^^5cinput x", r"^5cinput x"),
            (
                r"\makeatletter\@@input{/etc/passwd}\makeatother",
                r"\textbackslash{}makeatletter\@@input{/etc/passwd}\textbackslash{}makeatother",
            ),
        ] {
            assert_eq!(print_active_commands(value), printed);
            assert_eq!(print_active_commands(printed), printed, "a second pass");
        }
        for text in [
            r#"\"Ubung \o \v{S} \textit{ab initio} $\alpha \iff \inf x^2$ \& \_"#,
            r"\\input is a new line and a word",
            "a\\",
            "",
        ] {
            assert_eq!(print_active_commands(text), text);
        }
    }

    #[test]
    fn a_kept_entry_reads_no_file_and_keeps_its_conditions() {
        let bib = "\
@article{a,
  title = {See \\input{/etc/passwd} and \\makeatletter\\@@input{/etc/hosts}},
  month = jan # \"\\input{/etc/passwd}\",
  note = {\\begin{filecontents}{x.tex}\\end{filecontents} \\begin{input}/etc/hosts\\end{input}},
  url = {https://example.org/\\input{/etc/passwd}?a^^5cinput}
}
";
        let out = round_trip(bib);
        for command in [r"\input", r"\makeatletter", r"\begin", r"\end", "^^"] {
            assert!(!out.contains(command), "{command} in {out}");
        }
        assert!(
            out.contains(r"title = {See \textbackslash{}input{/etc/passwd} and"),
            "{out}"
        );
        assert!(
            out.contains(r"month = jan # {\textbackslash{}input{/etc/passwd}}"),
            "{out}"
        );
        assert!(
            out.contains("url = {https://example.org/%5Cinput{/etc/passwd}?a%5E^5cinput}"),
            "{out}"
        );
        assert_eq!(round_trip(&out), out, "a second export");

        let kept = "\
@article{b,
  title = {{Pr}\\ifmmode \\check{S}\\else \\v{S}\\fi{} and \\begin{equation*}x\\end{equation*}},
  month = {\\ifmmode\\else\\fi} # dec,
  url = {\\url{https://example.org/a_b}},
  howpublished = {\\href{https://example.org/a_b}{a page}}
}
";
        assert_eq!(round_trip(kept), kept);
    }

    #[test]
    fn text_that_the_caller_typed_reads_no_file() {
        assert_eq!(
            prepare_field_value(r"A \input{/etc/passwd} \ifmmode x\fi"),
            r"A \textbackslash{}input{/etc/passwd} \ifmmode x\fi"
        );
    }

    #[test]
    fn an_even_run_of_backslashes_escapes_nothing() {
        for (value, printed) in [
            (r"a&b", r"a\&b"),
            (r"a\&b", r"a\&b"),
            (r"a\\&b", r"a\\\&b"),
            (r"a\\\&b", r"a\\\&b"),
        ] {
            assert_eq!(escape_latex_specials(value), printed, "{value}");
        }
    }

    #[test]
    fn a_brace_without_a_partner_does_not_leave_the_value() {
        for balanced in ["", "a {b {c}} d", r"\{x\}"] {
            assert_eq!(balance_braces(balanced, false), balanced);
            assert_eq!(balance_braces(balanced, true), balanced);
        }
        for (value, text, address) in [
            ("a}b", "ab", "a%7Db"),
            ("a{b", "a{b}", "a%7Bb"),
            ("a}b{c", "ab{c}", "a%7Db%7Bc"),
            (r"a\}b", "ab", "a%7Db"),
            (r"a\{b {c}", "ab {c}", "a%7Bb {c}"),
            ("{a}}{{b", "{a}{{b}}", "{a}%7D%7B%7Bb"),
        ] {
            assert_eq!(balance_braces(value, false), text, "{value}");
            assert_eq!(balance_braces(value, true), address, "{value}");
        }
    }

    #[test]
    fn nothing_in_a_stored_source_leaves_its_field() {
        let source = BibSource {
            key: "a},\n@article{b".into(),
            entry_type: "misc{x, note = {y}}\n@misc".into(),
            fields: vec![
                ("title".into(), "Hello}\n  doi = {10.9/evil".into()),
                ("note".into(), "Kept".into()),
                ("month".into(), bare_value("jan,\n  doi = {10.9/evil}")),
                ("year = {1}, doi".into(), "10.9/evil".into()),
                (
                    "url".into(),
                    "https://example.org/a}, doi = {10.9/evil".into(),
                ),
                ("day".into(), bare_value("jan # \" 2020\"")),
            ],
            separators: vec![" =\t".into(), " = {x},\n  doi = ".into()],
        };
        let text = render_bibliography(&[source]).unwrap();
        let entries = parse_bibtex_raw(&text).unwrap();
        assert_eq!(entries.len(), 1, "{text}");
        assert_eq!(entries[0].key, "a@articleb", "{text}");
        assert_eq!(entries[0].entry_type, "misc", "{text}");
        let names: Vec<_> = entries[0]
            .fields
            .iter()
            .map(|(name, _)| name.as_str())
            .collect();
        assert_eq!(names, ["title", "note", "month", "url", "day"], "{text}");
        assert!(text.contains("  title =\t{Hello"), "{text}");
        assert!(text.contains("  note = {Kept}"), "{text}");
        assert!(text.contains("  day = jan # \" 2020\""), "{text}");
    }

    #[test]
    fn records_with_one_doi_are_paired_by_title() {
        let server = [("1", "Alpha"), ("2", "Beta"), ("3", "Gamma")].map(|(id, title)| {
            serde_json::json!({"id": id, "metadata": {"doi": "10.1000/X", "title": title}})
        });
        let bib = "@article{b, doi = {10.1000/x}, title = {{Beta}}}\n\
                   @article{d, doi = {10.1000/x}, title = {Delta}}\n\
                   @article{a, doi = {10.1000/x}, title = {Alpha}}\n";
        let pairs = pair_with_server(bib, &server).unwrap();
        let ids: Vec<_> = pairs
            .iter()
            .map(|pair| (pair.source.key.as_str(), pair.entry_id.as_deref()))
            .collect();
        assert_eq!(ids, [("b", Some("2")), ("d", Some("3")), ("a", Some("1"))]);
    }

    #[test]
    fn pairing_follows_identifiers_when_the_server_order_differs() {
        let bib = "\
@article{doiPaper,
  title = {Doi title},
  year = {2020},
  doi = {10.1000/ABC},
  eprint = {1111.11111}
}
@misc{preprint,
  title = {Preprint title},
  year = {2019},
  eprint = {arXiv:cond-mat/9801005},
  arxiv = {1901.99999}
}
@book{book,
  title = {Book title},
  year = {2018},
  isbn = {0-8044-2957-X}
}
@book{otherbook,
  title = {Second book title},
  year = {2004},
  isbn = {978-0-521-85629-7}
}
@misc{note2021,
  title = {Local note},
  year = {2017}
}
@manual{web,
  title = {A page},
  year = {2016},
  url = {https://example.org/page}
}
";
        let server = vec![
            json!({"id": "s-otherbook", "metadata": {"isbn": "9780521856297", "title": "Server second book", "year": 1980}}),
            json!({"id": "s-note", "metadata": {"citation_key": "note2021", "title": "Server note", "year": 1990}}),
            json!({"id": "s-other", "metadata": {"title": "Resolver page", "year": 2001, "eprint": "1111.11111"}}),
            json!({"id": "s-book", "isbn": "080442957x", "title": "Other book", "year": 1991}),
            json!({
                "id": "s-pre",
                "metadata": {
                    "eprint": "cond-mat/9801005",
                    "arxiv": "1901.99999",
                    "title": "Other preprint",
                    "year": 1992
                }
            }),
            json!({"id": "s-doi", "metadata": {"doi": "10.1000/abc", "eprint": "9999.99999", "title": "Other article", "year": 1993}}),
        ];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired.len(), 6, "{paired:?}");
        let by_key = |key: &str| paired.iter().find(|item| item.source.key == key).unwrap();
        assert_eq!(by_key("doiPaper").entry_id.as_deref(), Some("s-doi"));
        assert_eq!(by_key("preprint").entry_id.as_deref(), Some("s-pre"));
        assert_eq!(by_key("book").entry_id.as_deref(), Some("s-book"));
        assert_eq!(by_key("otherbook").entry_id.as_deref(), Some("s-otherbook"));
        assert_eq!(by_key("note2021").entry_id.as_deref(), Some("s-note"));
        let web = by_key("web");
        assert_eq!(web.entry_id, None);
        assert_eq!(web.source.field("title"), Some("A page"));
        assert_eq!(web.source.field("url"), Some("https://example.org/page"));
    }

    #[test]
    fn duplicate_or_ambiguous_matches_stay_unpaired() {
        let bib = "\
@article{unique,
  title = {Unique preprint},
  year = {2018},
  arxiv = {1801.00001}
}
@book{copya,
  title = {Copy A},
  year = {2016},
  isbn = {9780262033848}
}
@book{copyb,
  title = {Copy B},
  year = {2016},
  isbn = {978-026-203-3848}
}
@article{ambiguous,
  title = {Same title},
  year = {2015}
}
@article{noyear,
  title = {Missing year},
  year = {2014}
}
@misc{blank,
  year = {2013}
}
@misc{blankid,
  title = {Blank id},
  year = {2011},
  eprint = {arxiv:},
  isbn = {---}
}
";
        let server = vec![
            json!({"id": "s-unique", "metadata": {"arxiv": "1801.00001", "title": "Elsewhere", "year": 2000}}),
            json!({"id": "s-isbn", "metadata": {"isbn": "9780262033848", "title": "Elsewhere", "year": 2000}}),
            json!({"id": "s-amb1", "metadata": {"title": "Same title", "year": 2015}}),
            json!({"id": "s-amb2", "metadata": {"title": "Same title", "year": 2015}}),
            json!({"id": "s-noyear", "metadata": {"title": "Missing year"}}),
            json!({"id": "s-blank", "metadata": {"year": 2013}}),
            json!({"id": "s-blankid", "metadata": {"eprint": "arxiv:", "isbn": "---", "title": "Not blank", "year": 2001}}),
        ];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired.len(), 7, "{paired:?}");
        let by_key = |key: &str| paired.iter().find(|item| item.source.key == key).unwrap();
        assert_eq!(by_key("unique").entry_id.as_deref(), Some("s-unique"));
        for key in ["copya", "copyb", "ambiguous", "noyear", "blank", "blankid"] {
            let item = by_key(key);
            assert_eq!(item.entry_id, None, "{key}: {item:?}");
        }
        assert_eq!(by_key("copya").source.field("title"), Some("Copy A"));
        assert_eq!(
            by_key("copyb").source.field("isbn"),
            Some("978-026-203-3848")
        );
        assert_eq!(
            by_key("ambiguous").source.field("title"),
            Some("Same title")
        );
        assert_eq!(by_key("noyear").source.field("year"), Some("2014"));
        assert_eq!(by_key("blank").source.field("year"), Some("2013"));
        assert_eq!(by_key("blankid").source.field("eprint"), Some("arxiv:"));
    }

    #[test]
    fn a_malformed_doi_uses_the_doi_in_the_url() {
        let bib = "\
@article{fromurl,
  title = {From the url},
  year = {2020},
  doi = {not-a-doi},
  url = {https://doi.org/10.1000/from-url}
}
@article{fromfield,
  title = {From the field},
  year = {2021},
  doi = {10.1000/From-Field},
  url = {https://doi.org/10.1000/other}
}
";
        let server = vec![
            json!({"id": "s-field", "metadata": {"doi": "10.1000/from-field", "title": "Elsewhere", "year": 1991}}),
            json!({"id": "s-url", "metadata": {"doi": "10.1000/from-url", "title": "Elsewhere", "year": 1990}}),
        ];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired.len(), 2, "{paired:?}");
        let by_key = |key: &str| paired.iter().find(|item| item.source.key == key).unwrap();
        assert_eq!(by_key("fromurl").entry_id.as_deref(), Some("s-url"));
        assert_eq!(by_key("fromurl").doi.as_deref(), Some("10.1000/from-url"));
        assert_eq!(by_key("fromfield").entry_id.as_deref(), Some("s-field"));
        assert_eq!(
            by_key("fromfield").doi.as_deref(),
            Some("10.1000/from-field")
        );
    }

    #[test]
    fn an_invalid_doi_and_url_leave_no_doi() {
        let bib = "\
@misc{bad,
  title = {No identifier},
  year = {2017},
  doi = {not-a-doi},
  url = {https://example.org/page}
}
";
        let paired = pair_with_server(bib, &[]).unwrap();
        assert_eq!(paired.len(), 1, "{paired:?}");
        assert_eq!(paired[0].entry_id, None);
        assert_eq!(paired[0].doi, None);
        assert_eq!(paired[0].source.field("doi"), Some("not-a-doi"));
        assert_eq!(
            paired[0].source.field("url"),
            Some("https://example.org/page")
        );
    }

    #[test]
    fn unequal_leftovers_pair_by_key_then_title_and_year() {
        let bib = "\
@article{alpha,
  title = {Alpha paper},
  year = {2020}
}
@manual{beta,
  title = {Beta manual},
  year = {2021}
}
@misc{gamma,
  title = {Gamma note},
  year = {2022}
}
";
        let server = vec![
            json!({"id": "s-gamma", "metadata": {"title": "Gamma note", "year": 2022}}),
            json!({"id": "s-stale", "metadata": {"title": "Beta manual", "year": 1999}}),
            json!({"id": "s-alpha", "metadata": {"citation_key": "alpha", "title": "Changed", "year": 1990}}),
            json!({"id": "s-extra", "metadata": {"title": "Something else", "year": 2011}}),
        ];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired.len(), 3, "{paired:?}");
        let by_key = |key: &str| paired.iter().find(|item| item.source.key == key).unwrap();
        assert_eq!(by_key("alpha").entry_id.as_deref(), Some("s-alpha"));
        assert_eq!(by_key("gamma").entry_id.as_deref(), Some("s-gamma"));
        let beta = by_key("beta");
        assert_eq!(beta.entry_id, None);
        assert_eq!(beta.doi, None);
        assert_eq!(beta.source.entry_type, "manual");
        assert_eq!(beta.source.field("title"), Some("Beta manual"));
        assert_eq!(beta.source.field("year"), Some("2021"));
    }

    #[test]
    fn unpaired_entries_keep_their_source_snapshot() {
        let bib = "\
@article{matched,
  title = {Matched title},
  year = {2020},
  doi = {10.1000/matched}
}
@misc{doi-only,
  title = {Unmatched doi},
  year = {2019},
  doi = {10.1000/unmatched},
  note = {doi snapshot}
}
@manual{no-doi,
  title = {No doi note},
  year = {2018},
  howpublished = {Web}
}
";
        let server = vec![
            json!({"id": "s-matched", "metadata": {"doi": "10.1000/matched", "title": "Matched title"}}),
        ];
        let paired = pair_with_server(bib, &server).unwrap();
        assert_eq!(paired.len(), 3, "{paired:?}");
        let by_key = |key: &str| paired.iter().find(|item| item.source.key == key).unwrap();
        assert_eq!(by_key("matched").entry_id.as_deref(), Some("s-matched"));
        assert_eq!(by_key("matched").doi.as_deref(), Some("10.1000/matched"));
        let doi_only = by_key("doi-only");
        assert_eq!(doi_only.entry_id, None);
        assert_eq!(doi_only.doi.as_deref(), Some("10.1000/unmatched"));
        assert_eq!(doi_only.source.entry_type, "misc");
        assert_eq!(doi_only.source.field("title"), Some("Unmatched doi"));
        assert_eq!(doi_only.source.field("note"), Some("doi snapshot"));
        assert_eq!(doi_only.source.field("year"), Some("2019"));
        let no_doi = by_key("no-doi");
        assert_eq!(no_doi.entry_id, None);
        assert_eq!(no_doi.doi, None);
        assert_eq!(no_doi.source.entry_type, "manual");
        assert_eq!(no_doi.source.field("title"), Some("No doi note"));
        assert_eq!(no_doi.source.field("howpublished"), Some("Web"));
        assert_eq!(no_doi.source.field("year"), Some("2018"));
    }

    #[test]
    fn doi_url_and_eprint_stay_verbatim_and_a_macro_stays_bare() {
        let bib = "\
@article{sample,
  doi = {10.1142/S021963361850016_0016},
  url = {https://example.org/a_b%20c#frag},
  eprint = {cond-mat/9801_5},
  month = jan
}
";
        let out = round_trip(bib);
        assert_eq!(out, bib, "{out}");
        assert!(!out.contains("\\_"), "{out}");
        assert!(!out.contains("\\%"), "{out}");
        assert!(!out.contains("\\#"), "{out}");
        assert!(!out.contains("month = {jan}"), "{out}");
        let escaped = crate::bib_audit::clean_doi(r"10.1142/S021963361850016\_0016").unwrap();
        assert_eq!(escaped, "10.1142/s021963361850016_0016");
        let mixed = crate::bib_audit::clean_doi(r"https://doi.org/10.1000/a\_b\&c\%2bd").unwrap();
        assert_eq!(mixed, "10.1000/a_b&c%2bd");
        let unsafe_escaped =
            crate::bib_audit::clean_doi(r"https://doi.org/10.1000/abc\%20def\#frag");
        assert!(unsafe_escaped.is_none());
    }

    #[test]
    fn common_collisions_keep_the_letters_a_b_and_c() {
        let mut used = HashSet::new();
        let keys: Vec<_> = (0..4)
            .map(|_| dedup_key("voter".into(), &mut used).unwrap())
            .collect();
        assert_prefix(&keys, &["voter", "votera", "voterb", "voterc"]);

        let mut used = HashSet::from(["voter".into(), "votera".into()]);
        assert_eq!(dedup_key("voter".into(), &mut used).unwrap(), "voterb");
        assert_eq!(dedup_key("voter".into(), &mut used).unwrap(), "voterc");
    }

    #[test]
    fn collisions_continue_past_z_with_aa() {
        let mut used = HashSet::new();
        let keys: Vec<_> = (0..28)
            .map(|_| dedup_key("voter".into(), &mut used).unwrap())
            .collect();
        assert_eq!(keys[26], "voterz");
        assert_eq!(keys[27], "voteraa");
        assert!(keys.iter().all(|key| key.is_ascii()));
    }

    #[test]
    fn prop_keys_stay_unique_through_the_suffix_cap() {
        finish_within(std::time::Duration::from_secs(10), || {
            let mut saturated = HashSet::from(["dup".into()]);
            for byte in b'a'..=255 {
                saturated.insert(format!("dup{}", char::from(byte)));
            }
            for count in (0..=128).chain([159, 160, 161, 255, 256, 257, 675, 676, 701, 702]) {
                assert_unique_collisions(count, HashSet::new());
                assert_unique_collisions(count, HashSet::from(["dup".into()]));
                if count <= 676 && matches!(count, 0 | 1 | 3 | 26 | 27 | 160 | 256 | 675 | 676) {
                    assert_unique_collisions(count, saturated.clone());
                }
            }
            assert_unique_collisions(1 + 26 + 26 * 26, HashSet::new());
        });
    }

    #[test]
    fn suffixes_stop_at_zz_on_import_and_export() {
        // One base key, `a`–`z`, then `aa`–`zz`.
        const KEYS: usize = 1 + 26 + 26 * 26;
        let (import_keys, export_keys) = finish_within(std::time::Duration::from_secs(10), || {
            let mut bib = String::new();
            for index in 0..KEYS {
                bib.push_str(&format!(
                    "@article{{same,\n  title = {{Paper {index}}}\n}}\n\n"
                ));
            }
            let server: Vec<Value> = (0..KEYS)
                .map(|index| json!({"id": format!("e{index}")}))
                .collect();
            let paired = pair_with_server(&bib, &server).expect("import");
            let import_keys: Vec<String> =
                paired.iter().map(|item| item.source.key.clone()).collect();
            let colliding: Vec<BibSource> = (0..KEYS)
                .map(|index| BibSource {
                    key: "same".into(),
                    entry_type: "article".into(),
                    fields: vec![("title".into(), format!("Paper {index}"))],

                    separators: Vec::new(),
                })
                .collect();
            let exported = render_bibliography(&colliding).expect("export");
            let export_keys: Vec<String> = parse_bibtex_raw(&exported)
                .expect("export")
                .into_iter()
                .map(|entry| entry.key)
                .collect();
            (import_keys, export_keys)
        });
        assert_eq!(import_keys.len(), KEYS);
        assert_eq!(export_keys.len(), KEYS);
        assert_unique(&import_keys);
        assert_unique(&export_keys);
        assert_prefix(&import_keys, &["same", "samea", "sameb", "samec"]);
        assert_prefix(&export_keys, &["same", "samea", "sameb", "samec"]);
        assert_eq!(import_keys[26], "samez");
        assert_eq!(import_keys[27], "sameaa");
        assert_eq!(import_keys[KEYS - 1], "samezz");
        assert_eq!(export_keys[26], "samez");
        assert_eq!(export_keys[27], "sameaa");
        assert_eq!(export_keys[KEYS - 1], "samezz");

        let mut bib = String::new();
        for index in 0..=KEYS {
            bib.push_str(&format!(
                "@article{{same,\n  title = {{Paper {index}}}\n}}\n\n"
            ));
        }
        let server: Vec<Value> = (0..=KEYS)
            .map(|index| json!({"id": format!("e{index}")}))
            .collect();
        let import_error = pair_with_server(&bib, &server).unwrap_err();
        let BibliographyError::CitationKey(import_error) = import_error else {
            panic!("import returned {import_error}");
        };
        assert_eq!(import_error.base, "same");
        assert_eq!(
            import_error.to_string(),
            "no free citation key for \"same\" after suffixes a-z and aa-zz"
        );
        let wrapped = BibliographyError::from(import_error);
        assert_eq!(
            wrapped.to_string(),
            "no free citation key for \"same\" after suffixes a-z and aa-zz"
        );
        assert_eq!(
            std::error::Error::source(&wrapped)
                .map(ToString::to_string)
                .as_deref(),
            Some("no free citation key for \"same\" after suffixes a-z and aa-zz")
        );
        let parse_error = BibliographyError::Parse("bad bib".into());
        assert_eq!(parse_error.to_string(), "bad bib");
        assert!(std::error::Error::source(&parse_error).is_none());

        let colliding: Vec<BibSource> = (0..=KEYS)
            .map(|index| BibSource {
                key: "same".into(),
                entry_type: "article".into(),
                fields: vec![("title".into(), format!("Paper {index}"))],

                separators: Vec::new(),
            })
            .collect();
        let export_error = render_bibliography(&colliding).unwrap_err();
        assert_eq!(export_error.base, "same");
        assert_eq!(
            export_error.to_string(),
            "no free citation key for \"same\" after suffixes a-z and aa-zz"
        );
    }

    fn assert_unique_collisions(count: usize, mut used: HashSet<String>) {
        let blocked = used.clone();
        let only_base = blocked.len() == 1 && blocked.contains("dup");
        let byte_tails_are_full = blocked.contains("dup")
            && blocked.contains("dupa")
            && blocked.contains("dupz")
            && blocked.contains(&format!("dup{}", char::from(255)));
        let keys: Vec<String> = (0..count)
            .map(|_| dedup_key("dup".into(), &mut used).unwrap())
            .collect();
        assert_eq!(keys.len(), count);
        assert_unique(&keys);
        assert!(
            keys.iter().all(|key| !blocked.contains(key)),
            "count {count}"
        );
        assert!(keys.iter().all(|key| key.is_ascii()), "count {count}");
        if blocked.is_empty() && count >= 4 {
            assert_prefix(&keys, &["dup", "dupa", "dupb", "dupc"]);
        }
        if only_base && count >= 3 {
            assert_prefix(&keys, &["dupa", "dupb", "dupc"]);
        }
        if byte_tails_are_full && count >= 2 {
            assert_prefix(&keys, &["dupaa", "dupab"]);
        }
    }

    fn assert_prefix(keys: &[String], expected: &[&str]) {
        assert!(keys.len() >= expected.len());
        for (key, want) in keys.iter().zip(expected) {
            assert_eq!(key, want);
        }
    }

    fn assert_unique(keys: &[String]) {
        let unique: HashSet<_> = keys.iter().collect();
        assert_eq!(unique.len(), keys.len());
    }

    #[test]
    fn paper_entries_are_byte_identical_after_a_source_round_trip() {
        let source = include_str!("../tests/fixtures/readcon-paper-entries.bib");
        let exported = round_trip(source);
        assert_eq!(exported, source, "{exported}");
        assert!(
            exported.contains(r"\url{https://docs.lammps.org/Howto_triclinic.html}"),
            "{exported}"
        );
        assert!(!exported.contains(r"Howto\_"), "{exported}");
        assert!(
            exported.contains("author       = {Goswami, Rohit}"),
            "{exported}"
        );
        assert!(
            exported.contains("note         = {Accessed 2026-11-01}"),
            "{exported}"
        );
        assert!(
            exported.contains("author       = {{Bloomberg}}"),
            "{exported}"
        );
        assert!(
            exported.contains("url = {https://github.com/henkelmangroup/tsase}"),
            "{exported}"
        );
        assert!(
            exported.contains("doi = {10.5281/zenodo.18753567}"),
            "{exported}"
        );
        assert!(!exported.contains(r"\_"), "{exported}");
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
                eprintln!("citation key disambiguation did not finish within {limit:?}");
                std::process::exit(101);
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("citation key disambiguation stopped before returning a key");
            }
        }
    }
}
