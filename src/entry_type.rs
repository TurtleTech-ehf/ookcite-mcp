//! The entry type the OokCite server accepts.
//!
//! A record merged with a Crossref or DataCite answer carries the provider's
//! own type name, such as `journal-article`. The server's
//! `EntryType` knows eleven names and `{"Other": text}`, so any other
//! string is a 422 `unknown variant`. [`wire_entry`] maps a copy of the record at
//! the request boundary. The record, the DOI cache, and the BibTeX and RIS
//! writers keep the raw type.

use serde_json::{json, Value};

/// The server's own default, sent when a record has no usable type.
const DEFAULT_TYPE: &str = "Article";

/// Copies of `entries` that are safe to send to the server.
pub fn wire_entries(entries: &[Value]) -> Vec<Value> {
    entries.iter().map(wire_entry).collect()
}

/// A copy of `meta` whose `entry_type` is a value the server accepts.
/// Anything that is not an object is returned as it is.
pub fn wire_entry(meta: &Value) -> Value {
    let mut wire = meta.clone();
    if let Some(object) = wire.as_object_mut() {
        let mapped = canonical(object.get("entry_type"));
        object.insert("entry_type".into(), mapped);
    }
    wire
}

fn canonical(raw: Option<&Value>) -> Value {
    match raw {
        Some(Value::String(text)) => from_text(text),
        Some(Value::Object(map))
            if map.len() == 1 && map.get("Other").is_some_and(Value::is_string) =>
        {
            Value::Object(map.clone())
        }
        _ => Value::String(DEFAULT_TYPE.into()),
    }
}

fn from_text(text: &str) -> Value {
    let raw = text.trim();
    if raw.is_empty() {
        return Value::String(DEFAULT_TYPE.into());
    }
    match variant(&kebab(raw)) {
        Some(name) => Value::String(name.into()),
        None => json!({ "Other": raw }),
    }
}

/// Lower case, with `_`, spaces, and a camel-case hump written as one `-`.
fn kebab(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    let mut after_lower = false;
    for ch in raw.trim().chars() {
        if matches!(ch, '_' | ' ' | '-') {
            if !out.is_empty() && !out.ends_with('-') {
                out.push('-');
            }
            after_lower = false;
        } else if ch.is_ascii_uppercase() {
            if after_lower && !out.ends_with('-') {
                out.push('-');
            }
            out.push(ch.to_ascii_lowercase());
            after_lower = false;
        } else {
            out.push(ch.to_ascii_lowercase());
            after_lower = ch.is_ascii_lowercase() || ch.is_ascii_digit();
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

/// The server variant for a CSL, Crossref, DataCite, or BibTeX type name
/// written in kebab case. Types with no variant of their own, such as
/// `misc`, `manual`, and `proceedings`, are left to the `Other` fallback.
fn variant(key: &str) -> Option<&'static str> {
    Some(match key {
        "journal-article" | "article" | "article-journal" | "article-magazine"
        | "article-newspaper" | "magazine-article" | "newspaper-article" | "posted-content"
        | "preprint" | "data-paper" => "Article",
        "book" | "monograph" | "edited-book" | "reference-book" | "book-set" | "book-series" => {
            "Book"
        }
        "book-chapter" | "book-section" | "book-part" | "chapter" | "incollection"
        | "in-collection" | "reference-entry" => "InCollection",
        "inbook" | "in-book" => "InBook",
        "proceedings-article"
        | "paper-conference"
        | "conference-paper"
        | "inproceedings"
        | "in-proceedings"
        | "conference" => "InProceedings",
        "dissertation" | "thesis" | "phdthesis" | "phd-thesis" | "mastersthesis"
        | "masters-thesis" => "Thesis",
        "report" | "techreport" | "tech-report" | "report-component" | "report-series"
        | "standard" => "Report",
        "webpage" | "web-page" | "web" | "page" | "post" | "post-weblog" | "online" | "website" => {
            "Webpage"
        }
        "patent" => "Patent",
        "dataset" | "database" => "Dataset",
        "software" | "computational-notebook" | "workflow" => "Software",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const UNIT_ROWS: [(&str, &[&str]); 11] = [
        (
            "Article",
            &[
                "journal-article",
                "article",
                "article-journal",
                "article-magazine",
                "article-newspaper",
                "magazine-article",
                "newspaper-article",
                "posted-content",
                "preprint",
                "JournalArticle",
                "DataPaper",
                "Article",
            ],
        ),
        (
            "Book",
            &[
                "book",
                "monograph",
                "edited-book",
                "reference-book",
                "book-set",
                "book-series",
                "Book",
            ],
        ),
        (
            "InCollection",
            &[
                "book-chapter",
                "book-section",
                "book-part",
                "chapter",
                "incollection",
                "reference-entry",
                "BookChapter",
                "InCollection",
            ],
        ),
        ("InBook", &["inbook", "in-book", "InBook"]),
        (
            "InProceedings",
            &[
                "proceedings-article",
                "paper-conference",
                "conference-paper",
                "inproceedings",
                "conference",
                "ConferencePaper",
                "InProceedings",
            ],
        ),
        (
            "Thesis",
            &[
                "dissertation",
                "thesis",
                "phdthesis",
                "mastersthesis",
                "Dissertation",
                "Thesis",
            ],
        ),
        (
            "Report",
            &[
                "report",
                "techreport",
                "report-component",
                "report-series",
                "standard",
                "Report",
            ],
        ),
        (
            "Webpage",
            &[
                "webpage",
                "web",
                "page",
                "post",
                "post-weblog",
                "online",
                "website",
                "Webpage",
            ],
        ),
        ("Patent", &["patent", "Patent"]),
        ("Dataset", &["dataset", "database", "Dataset"]),
        (
            "Software",
            &[
                "software",
                "computational-notebook",
                "ComputationalNotebook",
                "workflow",
                "Software",
            ],
        ),
    ];

    const OTHER_ROWS: [&str; 24] = [
        "misc",
        "manual",
        "unpublished",
        "booklet",
        "proceedings",
        "proceedings-series",
        "journal",
        "journal-issue",
        "journal-volume",
        "book-track",
        "component",
        "peer-review",
        "grant",
        "other",
        "Audiovisual",
        "Image",
        "Sound",
        "Event",
        "Collection",
        "Model",
        "Service",
        "Text",
        "InteractiveResource",
        "a type nobody has met",
    ];

    fn typed(entry_type: Value) -> Value {
        json!({ "id": "e1", "title": "T", "entry_type": entry_type })
    }

    fn wire_type(entry_type: Value) -> Value {
        wire_entry(&typed(entry_type))["entry_type"].clone()
    }

    #[test]
    fn every_table_name_maps_to_its_variant() {
        for (variant, names) in UNIT_ROWS {
            for name in names {
                assert_eq!(wire_type(json!(name)), json!(variant), "{name}");
            }
        }
    }

    #[test]
    fn every_unit_variant_is_produced_by_some_input() {
        let produced: std::collections::BTreeSet<String> = UNIT_ROWS
            .iter()
            .flat_map(|(_, names)| names.iter())
            .filter_map(|name| wire_type(json!(name)).as_str().map(str::to_string))
            .collect();
        let expected: std::collections::BTreeSet<String> = [
            "Article",
            "Book",
            "InBook",
            "InCollection",
            "InProceedings",
            "Thesis",
            "Report",
            "Webpage",
            "Patent",
            "Dataset",
            "Software",
        ]
        .iter()
        .map(|name| name.to_string())
        .collect();
        assert_eq!(produced, expected);
    }

    #[test]
    fn a_type_with_no_variant_keeps_its_text_under_other() {
        for name in OTHER_ROWS {
            assert_eq!(wire_type(json!(name)), json!({ "Other": name }), "{name}");
        }
        assert_eq!(wire_type(json!("  misc  ")), json!({ "Other": "misc" }));
    }

    #[test]
    fn case_separators_and_camel_case_are_one_spelling() {
        for name in [
            "journal-article",
            "journal_article",
            "Journal Article",
            "JOURNAL-ARTICLE",
            "JournalArticle",
            "  journal-article  ",
            "journal--article",
            "journal_-article",
        ] {
            assert_eq!(wire_type(json!(name)), json!("Article"), "{name:?}");
        }
        assert_eq!(wire_type(json!("mastersThesis")), json!("Thesis"));
        assert_eq!(wire_type(json!("PHDTHESIS")), json!("Thesis"));
        assert_eq!(wire_type(json!("Post_Weblog")), json!("Webpage"));
    }

    #[test]
    fn server_form_values_pass_through() {
        let other = json!({ "Other": "x" });
        assert_eq!(wire_type(other.clone()), other);
        for (variant, _) in UNIT_ROWS {
            assert_eq!(wire_type(json!(variant)), json!(variant));
        }
    }

    #[test]
    fn a_missing_or_unusable_type_becomes_article() {
        assert_eq!(
            wire_entry(&json!({ "id": "e1" }))["entry_type"],
            json!("Article")
        );
        for value in [
            json!(""),
            json!("   "),
            json!(null),
            json!(7),
            json!(["Book"]),
            json!({ "Other": 5 }),
            json!({ "Other": "a", "extra": 1 }),
            json!({ "Book": null }),
        ] {
            assert_eq!(wire_type(value.clone()), json!("Article"), "{value}");
        }
    }

    #[test]
    fn the_copy_leaves_the_record_and_its_other_fields_alone() {
        let record = json!({
            "id": "e1",
            "doi": "10.1/x",
            "title": "T",
            "entry_type": "book-chapter",
            "authors": [{ "family": "Example" }]
        });
        let before = record.clone();
        let wire = wire_entry(&record);
        assert_eq!(record, before);
        assert_eq!(wire["entry_type"], json!("InCollection"));
        let mut expected = before;
        expected["entry_type"] = json!("InCollection");
        assert_eq!(wire, expected);
    }

    #[test]
    fn a_value_that_is_not_an_object_is_returned_as_it_is() {
        for value in [json!("text"), json!([1, 2]), json!(null), json!(3)] {
            assert_eq!(wire_entry(&value), value);
        }
    }

    #[test]
    fn wire_entries_maps_each_entry_in_order() {
        let wire = wire_entries(&[
            typed(json!("journal-article")),
            typed(json!("misc")),
            typed(json!("Software")),
        ]);
        let types: Vec<&Value> = wire.iter().map(|entry| &entry["entry_type"]).collect();
        assert_eq!(
            types,
            [
                &json!("Article"),
                &json!({ "Other": "misc" }),
                &json!("Software")
            ]
        );
        assert!(wire_entries(&[]).is_empty());
    }
}
