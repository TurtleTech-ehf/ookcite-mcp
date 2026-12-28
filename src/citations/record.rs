//! Convert printed fields once per distinct edition. Warnings remain a
//! separate time series and a count is present only when its source knows it.
use super::wire;
use anyhow::{bail, ensure, Result};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};
use wire::{NoticeKind, NoticeState};

fn put(m: &mut Value, field: &str, text: capnp::text::Reader<'_>) -> Result<()> {
    let value = text.to_str()?;
    if !value.is_empty() {
        m[field] = Value::String(value.to_owned());
    }
    Ok(())
}

fn names(p: capnp::struct_list::Reader<'_, wire::name::Owned>) -> Result<Vec<Value>> {
    ensure!(p.len() <= 1024, "too many names");
    p.iter()
        .map(|n| {
            let mut record = json!({});
            put(&mut record, "family", n.get_family()?)?;
            put(&mut record, "given", n.get_given()?)?;
            put(&mut record, "literal", n.get_literal()?)?;
            put(&mut record, "orcid", n.get_orcid()?)?;
            put(&mut record, "prefix", n.get_prefix()?)?;
            put(&mut record, "suffix", n.get_suffix()?)?;
            if record["family"].is_null() && !record["literal"].is_null() {
                record["family"] = record["literal"].clone();
            }
            Ok(record)
        })
        .collect()
}

pub(super) fn metadata(e: wire::edition::Reader<'_>) -> Result<Value> {
    let key = e.get_key()?.to_str()?;
    ensure!(
        !key.is_empty()
            && key.len() <= 512
            && !key.chars().any(char::is_control)
            && e.get_revision() > 0,
        "invalid edition identity"
    );
    let mut record =
        json!({"id":key,"title":e.get_title()?.to_str()?,"authors":names(e.get_authors()?)?});
    let editors = names(e.get_editors()?)?;
    if !editors.is_empty() {
        record["editors"] = Value::Array(editors);
    }
    let year = e.get_year();
    if year > 0 {
        ensure!(
            year <= 9999 && e.get_month() <= 12 && e.get_day() <= 31,
            "invalid date"
        );
        record["date"] = json!({"year":year});
        if e.get_month() > 0 {
            record["date"]["month"] = e.get_month().into();
        }
        if e.get_day() > 0 {
            record["date"]["day"] = e.get_day().into();
        }
    }
    for (field, text) in [
        ("journal", e.get_venue()?),
        ("volume", e.get_volume()?),
        ("issue", e.get_issue()?),
        ("booktitle", e.get_container()?),
        ("publisher", e.get_publisher()?),
        ("entry_type", e.get_kind()?),
        ("url", e.get_url()?),
        ("language", e.get_language()?),
        ("version", e.get_version()?),
        ("edition", e.get_printing()?),
        ("series", e.get_series()?),
        ("chapter", e.get_chapter()?),
        ("institution", e.get_institution()?),
        ("work", e.get_work()?),
    ] {
        put(&mut record, field, text)?;
    }
    match e.which()? {
        wire::edition::Pages(v) => put(&mut record, "pages", v?)?,
        wire::edition::Article(v) => put(&mut record, "eid", v?)?,
        wire::edition::Unspecified(()) => {}
    }
    let ids = e.get_ids()?;
    ensure!(ids.len() <= 64, "too many identifiers");
    let mut extra = Vec::new();
    for id in ids.iter() {
        let scheme = id.get_scheme()?.to_str()?;
        let value = id.get_value()?.to_str()?;
        ensure!(
            !value.is_empty() && value.len() <= 512,
            "invalid identifier"
        );
        match scheme {
            "doi" | "isbn" | "pmid" | "arxiv" | "issn" if record.get(scheme).is_none() => {
                record[scheme] = value.into()
            }
            "doi" if record["doi"] != value => bail!("conflicting primary identifiers"),
            "container-isbn" => record["container_isbn"] = value.into(),
            _ => extra.push(json!({"kind":scheme,"value":value})),
        }
    }
    if !extra.is_empty() {
        record["alternative_ids"] = extra.into();
    }
    let titles = e.get_titles()?;
    ensure!(titles.len() <= 64, "too many alternative titles");
    if !titles.is_empty() {
        let mut other = Vec::new();
        for title in titles.iter() {
            other.push(json!({"text":title.get_text()?.to_str()?,"language":title.get_language()?.to_str()?}));
        }
        record["titles"] = other.into();
    }
    Ok(record)
}

type Dictionary = HashMap<String, (u64, Arc<Value>)>;

pub(super) fn dictionary(p: wire::reply::Reader<'_>) -> Result<Dictionary> {
    let records = p.get_editions()?;
    let notices = p.get_notices()?;
    let metrics = p.get_metrics()?;
    ensure!(
        records.len() <= 4096 && notices.len() <= 4096 && metrics.len() <= 4096,
        "oversize result set"
    );
    let mut result = HashMap::new();
    for e in records.iter() {
        let mut record = metadata(e)?;
        record["notice_current"] = (p.get_outcome()? == wire::Outcome::Ok
            && p.get_notice_state()? == NoticeState::Current)
            .into();
        let key = record["id"].as_str().unwrap_or_default().to_owned();
        ensure!(
            result.insert(key, (e.get_revision(), record)).is_none(),
            "duplicate edition"
        );
    }
    let mut seen = HashSet::new();
    let mut warnings = HashMap::<&str, Vec<Value>>::new();
    let mut understood = true;
    for n in notices.iter() {
        let key = n.get_target()?.to_str()?;
        let kind = match n.get_kind().unwrap_or(NoticeKind::Unset) {
            NoticeKind::Correction => "correction",
            NoticeKind::Retraction => "retraction",
            NoticeKind::Withdrawal => "withdrawal",
            NoticeKind::Concern => "concern",
            NoticeKind::Reinstatement => "reinstatement",
            NoticeKind::Unset => {
                understood = false;
                "unknown"
            }
        };
        let id = n.get_id()?.to_str()?;
        ensure!(
            result.contains_key(key)
                && !id.is_empty()
                && seen.insert(id)
                && n.get_sequence() <= p.get_notice_sequence(),
            "unknown or duplicate notice"
        );
        let supersedes = n.get_supersedes()?.to_str()?;
        ensure!(id != supersedes, "self-replacing notice");
        warnings.entry(key).or_default().push(json!({"id":id,"doi":n.get_doi()?.to_str()?,"kind":kind,"source":n.get_source()?.to_str()?,
            "effective":n.get_effective(),"observed":n.get_observed(),"supersedes":supersedes,"sequence":n.get_sequence()}));
    }
    // An unfamiliar event may carry an active warning. It cannot clear one.
    if !understood {
        for (_, record) in result.values_mut() {
            record["notice_current"] = false.into();
        }
    }
    for (id, mut history) in warnings {
        let Some((_, record)) = result.get_mut(id) else {
            bail!("unknown notice subject")
        };
        let mut replaced = HashSet::new();
        if understood
            && p.get_outcome()? == wire::Outcome::Ok
            && p.get_notice_state()? == NoticeState::Current
        {
            for n in &history {
                if let Some(key) = n["supersedes"].as_str().filter(|s| !s.is_empty()) {
                    replaced.insert(key.to_owned());
                }
            }
        }
        let mut retracted = false;
        for n in &mut history {
            let old = replaced.contains(n["id"].as_str().unwrap_or_default());
            n["superseded"] = old.into();
            retracted |= !old && matches!(n["kind"].as_str(), Some("retraction" | "withdrawal"));
        }
        record["notices"] = history.into();
        if retracted {
            record["retracted"] = true.into();
        }
    }
    let indexed = p.get_indexed()?;
    ensure!(
        indexed.len() <= 50
            && (indexed.is_empty() || p.get_operation()? == wire::Operation::Search),
        "unexpected discovery facts"
    );
    let mut subjects = HashSet::new();
    for fact in indexed.iter() {
        let key = fact.get_key()?.to_str()?;
        ensure!(subjects.insert(key), "duplicate discovery facts");
        let Some((_, record)) = result.get_mut(key) else {
            bail!("unknown discovery subject");
        };
        if fact.get_registered_ms() > 0 {
            record["registered_ms"] = fact.get_registered_ms().into();
        }
        let terms = fact.get_topics()?;
        ensure!(terms.len() <= 64, "too many topics");
        let mut topics = Vec::new();
        for t in terms.iter() {
            let name = t?.to_str()?;
            ensure!(
                !name.is_empty() && name.len() <= 512 && !name.chars().any(char::is_control),
                "invalid topic"
            );
            topics.push(name);
        }
        record["topics"] = topics.into();
    }
    for m in metrics.iter() {
        let key = m.get_key()?.to_str()?;
        let Some((_, record)) = result.get_mut(key) else {
            bail!("unknown metric subject")
        };
        if let wire::metric::Count(count) = m.which()? {
            if m.get_name()?.to_str()? == "cited-by" {
                record["cited_by_count"] = count.into();
                record["cited_by_source"] = m.get_source()?.to_str()?.into();
                record["cited_by_observed"] = m.get_observed().into();
            }
        }
    }
    Ok(result
        .into_iter()
        .map(|(k, (revision, m))| (k, (revision, Arc::new(m))))
        .collect())
}
