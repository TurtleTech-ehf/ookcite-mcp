//! Bounded document and style operations on the citation service.
use super::{draft, read, record, wire, Call, Operation, MAX_REQUEST};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::HashSet;

const DOCUMENT_RECORDS: usize = 1000;

#[derive(Debug)]
pub struct Printed {
    pub intext: String,
    pub bibliography: String,
    pub citation_key: String,
}

#[derive(Debug)]
pub struct Printing {
    pub plain: String,
    pub entries: Vec<Printed>,
}

#[derive(Debug)]
pub struct Style {
    pub id: String,
    pub title: String,
    pub short: String,
    pub category: String,
}

#[derive(Debug)]
pub struct Fragment {
    pub source: String,
    /// Full citation wording, distinct from a title or identifier alone.
    pub cleaned_text: Option<String>,
    pub family: String,
    pub record: Option<Value>,
}

#[derive(Debug)]
pub struct Issue {
    pub key: String,
    pub line: u32,
    pub reason: String,
}

#[derive(Debug)]
pub struct Normalized {
    pub count: u32,
    pub bibtex: String,
    pub left_out: Vec<Issue>,
    pub unread_dates: Vec<Issue>,
    pub without_parent: Vec<Issue>,
}

fn issues(p: capnp::struct_list::Reader<'_, wire::issue_location::Owned>) -> Result<Vec<Issue>> {
    ensure!(p.len() <= 4096, "too many conversion issues");
    p.iter()
        .map(|item| {
            Ok(Issue {
                key: item.get_key()?.to_str()?.to_owned(),
                line: item.get_line(),
                reason: item.get_reason()?.to_str()?.to_owned(),
            })
        })
        .collect()
}

fn document(content: &str) -> Result<()> {
    ensure!(
        content.len() <= MAX_REQUEST && !content.trim().is_empty() && !content.contains('\0'),
        "expected nonempty document within the citation request limit"
    );
    Ok(())
}

impl Call {
    pub fn styles(text: &str, offset: u32, limit: u16) -> Result<Self> {
        ensure!(
            text.chars().count() <= 200
                && !text.contains('\0')
                && offset <= 65_536
                && (1..=256).contains(&limit),
            "invalid style page"
        );
        Self::encode(Operation::Styles, 0, limit as usize, |p| {
            let mut page = p.init_styles();
            if !text.is_empty() {
                page.set_text(text);
            }
            page.set_offset(offset);
            page.set_limit(limit);
            Ok(())
        })
    }

    pub fn segment(content: &str) -> Result<Self> {
        document(content)?;
        Self::encode(Operation::Segment, 0, DOCUMENT_RECORDS, |p| {
            p.init_segment().set_content(content);
            Ok(())
        })
    }

    pub fn normalize(format: &str, content: &str) -> Result<Self> {
        document(content)?;
        ensure!(
            matches!(format, "ris" | "bibtex" | "csl-json"),
            "unknown bibliography format"
        );
        Self::encode(Operation::Normalize, 0, 0, |p| {
            let mut input = p.init_normalize();
            input.set_format(format);
            input.set_content(content);
            Ok(())
        })
    }

    pub fn compose(items: &[Value], style: &str, locale: &str, grouped: bool) -> Result<Self> {
        let count = items.len();
        ensure!(
            (1..=DOCUMENT_RECORDS).contains(&count),
            "invalid bibliography length"
        );
        ensure!(
            !style.is_empty()
                && [style, locale].iter().all(|s| {
                    s.len() <= 512 && s.trim() == *s && !s.chars().any(char::is_control)
                }),
            "invalid style or language"
        );
        Self::encode(
            Operation::Compose,
            if grouped { 0 } else { count },
            count,
            |p| {
                let mut c = p.init_compose();
                c.set_style(style);
                if !locale.is_empty() {
                    c.set_locale(locale);
                }
                c.set_complete(false);
                if grouped {
                    let mut indices = c.reborrow().init_indices(count as u32);
                    for i in 0..count as u32 {
                        indices.set(i, i);
                    }
                }
                draft::records(c.init_records(count as u32), items)
            },
        )
    }

    fn document_reply<'a>(
        &self,
        message: &'a capnp::message::Reader<capnp::serialize::OwnedSegments>,
        operation: Operation,
    ) -> Result<wire::reply::Reader<'a>> {
        let p = self.reply(message)?;
        read::checked(p)?;
        ensure!(
            self.op == operation
                && p.get_outcome()? == wire::Outcome::Ok
                && p.get_rows()?.is_empty()
                && p.get_editions()?.is_empty()
                && p.get_notices()?.is_empty()
                && p.get_metrics()?.is_empty()
                && p.has_printing() == (self.op == Operation::Compose)
                && p.has_normalized() == (self.op == Operation::Normalize)
                && (self.op == Operation::Segment || p.get_fragments()?.is_empty())
                && (self.op == Operation::Styles || p.get_styles()?.is_empty()),
            "inconsistent document reply"
        );
        Ok(p)
    }

    pub fn printing(&self, bytes: &[u8]) -> Result<Printing> {
        let message = self.frame(bytes)?;
        let p = self
            .document_reply(&message, Operation::Compose)?
            .get_printing()?;
        let plain = p.get_plain()?.to_str()?.to_owned();
        let rows = p.get_entries()?;
        ensure!(
            rows.len() as usize == self.slots && (self.slots > 0 || !plain.trim().is_empty()),
            "incomplete printing"
        );
        let entries = rows
            .iter()
            .enumerate()
            .map(|(i, row)| {
                ensure!(
                    row.get_key()?.to_str()? == format!("local:{i}") && !row.has_completed(),
                    "wrong bibliography entry"
                );
                Ok(Printed {
                    intext: row.get_intext_plain()?.to_str()?.to_owned(),
                    bibliography: row.get_bib_plain()?.to_str()?.to_owned(),
                    citation_key: row.get_citation_key()?.to_str()?.to_owned(),
                })
            })
            .collect::<Result<_>>()?;
        Ok(Printing { plain, entries })
    }

    pub fn style_list(&self, bytes: &[u8]) -> Result<Vec<Style>> {
        let message = self.frame(bytes)?;
        let list = self
            .document_reply(&message, Operation::Styles)?
            .get_styles()?;
        ensure!(
            list.len() as usize <= self.limit,
            "style page exceeds request"
        );
        let mut seen = HashSet::new();
        list.iter()
            .map(|row| {
                let id = row.get_id()?.to_str()?;
                let title = row.get_title()?.to_str()?;
                ensure!(
                    !id.is_empty()
                        && id.len() <= 512
                        && !id.chars().any(char::is_control)
                        && !title.trim().is_empty()
                        && seen.insert(id),
                    "invalid style"
                );
                Ok(Style {
                    id: id.to_owned(),
                    title: title.to_owned(),
                    short: row.get_short()?.to_str()?.to_owned(),
                    category: row.get_category()?.to_str()?.to_owned(),
                })
            })
            .collect()
    }

    pub fn fragments(&self, bytes: &[u8]) -> Result<Vec<Fragment>> {
        let message = self.frame(bytes)?;
        let list = self
            .document_reply(&message, Operation::Segment)?
            .get_fragments()?;
        ensure!(list.len() as usize <= self.limit, "too many references");
        list.iter()
            .map(|row| {
                let source = row.get_source()?.to_str()?;
                ensure!(!source.trim().is_empty(), "empty reference");
                let record = if row.has_record() {
                    Some(record::metadata(row.get_record()?.get_edition()?)?)
                } else {
                    None
                };
                let cleaned_text = if row.has_query() {
                    let query = row.get_query()?;
                    if query.get_intent()? == wire::Intent::Citation {
                        let text = query.get_text()?.to_str()?.trim();
                        ensure!(text.chars().count() <= 8000, "oversized citation");
                        (!text.is_empty()).then(|| text.to_owned())
                    } else {
                        None
                    }
                } else {
                    None
                };
                Ok(Fragment {
                    source: source.to_owned(),
                    cleaned_text,
                    family: row.get_family()?.to_str()?.to_owned(),
                    record,
                })
            })
            .collect()
    }

    pub fn normalized(&self, bytes: &[u8]) -> Result<Normalized> {
        let message = self.frame(bytes)?;
        let p = self
            .document_reply(&message, Operation::Normalize)?
            .get_normalized()?;
        let bibtex = p.get_bibtex()?.to_str()?.to_owned();
        ensure!(
            p.get_count() == 0 || !bibtex.trim().is_empty(),
            "missing bibliography"
        );
        Ok(Normalized {
            count: p.get_count(),
            bibtex,
            left_out: issues(p.get_left_out()?)?,
            unread_dates: issues(p.get_unread_dates()?)?,
            without_parent: issues(p.get_without_parent()?)?,
        })
    }
}
