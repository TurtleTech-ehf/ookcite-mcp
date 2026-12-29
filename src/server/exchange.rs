//! Citation reads share one transport. Only hosted, single lookups
//! can carry the optional installation measurement.
use super::{endpoints, inbound_auth, policy, Server};
use crate::bib_audit::{clean_doi, NoticeKind, PublisherNotice};
use crate::constants::rate_limit_hint;
use crate::http_error::{citation_label, error_detail, one_line, retry_after_header};
use crate::named_record::{decide, TextMatch};
use crate::resolve_helpers::{is_reverse_pressure_status, reverse_retry_delay};
use ookcite_mcp::citation_capnp::{Intent, Match};
use ookcite_mcp::citations::{Answer, Call, Query, Resolution, MAX_BATCH, MIME};
use serde_json::Value;
use std::collections::HashMap;

pub(super) type Lookup = Result<Option<Value>, String>;

#[derive(Clone, Copy)]
pub(super) enum Use<'a> {
    Lookup(&'a str),
    Reverse,
    Read(&'a str),
}

impl Use<'_> {
    fn label(self) -> String {
        match self {
            Self::Lookup(id) => one_line(id),
            Self::Reverse => "Reverse lookup".into(),
            Self::Read(label) => label.to_string(),
        }
    }

    fn error(self, status: u16, detail: &str) -> String {
        let scope = match self {
            Self::Lookup(id) => format!(" {} ", citation_label(id)),
            _ => String::new(),
        };
        let why = match status {
            401 | 403 => "ACCESS DENIED",
            402 => "PAYMENT REQUIRED",
            408 | 504 => "TIMEOUT",
            429 => "RATE LIMITED",
            500..=599 => "TEMPORARY ERROR",
            _ => "CLIENT ERROR",
        };
        let hint = if status == 429 {
            format!("\n{}", rate_limit_hint())
        } else {
            String::new()
        };
        let advice = if status == 401 && matches!(self, Self::Read("Enhanced search")) {
            " Rotate OOKCITE_API_KEY (or unset the revoked key to use anonymous search) and run doctor."
        } else {
            ""
        };
        if let Self::Read(label) = self {
            if matches!(status, 400 | 404 | 409 | 413 | 415 | 422) {
                return format!("{label} failed: {detail}");
            }
        }
        let mut message = format!("{why}{scope}: {detail}{hint}{advice}");
        if status == 401 && matches!(self, Self::Lookup(_)) {
            message.push(' ');
            message.push_str(inbound_auth::auth_required_text());
        }
        message
    }
}

pub(super) fn query(text: &str, live: bool) -> Query<'_> {
    let text = text.trim();
    let intent =
        if text.starts_with("10.") && text.contains('/') && !text.contains(char::is_whitespace) {
            Intent::Doi
        } else {
            Intent::Citation
        };
    let mut query = Query::new(intent, text);
    query.live = live;
    query
}

pub(super) fn choice(text: &str, row: &Resolution) -> TextMatch {
    decide(
        text,
        row.verified().map(|hit| hit.metadata.as_ref()),
        row.candidates.iter().map(|hit| hit.metadata.as_ref()),
    )
}

pub(super) fn issue(row: &Resolution) -> Option<String> {
    matches!(row.decision, Match::Failed | Match::Partial)
        .then(|| format!("ERROR: citation check incomplete ({:?})", row.reason))
}

/// Keep only current, explicit notice withdrawals. Incomplete snapshots
/// still carry positive warnings.
pub(super) fn notices(record: &Value) -> Option<Vec<PublisherNotice>> {
    let mut found = Vec::new();
    for n in record["notices"].as_array().into_iter().flatten() {
        if n["superseded"] == true && record["notice_current"] == true {
            continue;
        }
        let kind = match n["kind"].as_str() {
            Some("withdrawal") => NoticeKind::Withdrawal,
            Some("retraction") => NoticeKind::Retraction,
            Some("concern") => NoticeKind::Concern,
            Some("correction") => NoticeKind::Correction,
            Some("reinstatement") => continue,
            Some("unknown") => continue,
            _ => return None,
        };
        let source = n["source"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("ookcite-corpus");
        found.push(PublisherNotice {
            kind,
            doi: n["doi"].as_str().and_then(clean_doi),
            date: n["effective"]
                .as_i64()
                .filter(|&seconds| seconds > 0)
                .and_then(|time| chrono::DateTime::from_timestamp(time, 0))
                .map(|instant| instant.date_naive().to_string()),
            from_title: false,
            source: source.to_string(),
        });
    }
    (!found.is_empty() || record["notice_current"] == true).then_some(found)
}

pub(super) fn warnings(record: &Value) -> String {
    let mut out = String::new();
    for n in notices(record).into_iter().flatten() {
        out.push_str(&format!("\nNotice: {}", n.line()));
    }
    if record["notice_current"] != true {
        out.push_str("\nNotice status unchecked. Known warnings still apply.");
    }
    out
}

fn exact(doi: &str, response: &Answer, row: &Resolution) -> Lookup {
    if let Some(e) = issue(row) {
        return Err(format!("ERROR {doi} : {e}"));
    }
    if let Some(hit) = row.verified() {
        let mut metadata = hit.metadata.as_ref().clone();
        metadata["revision"] = hit.revision.into();
        metadata["generation"] = response.generation.into();
        metadata["policy"] = response.policy.into();
        metadata["notice_sequence"] = response.sequence.into();
        metadata["notice_current"] = response.current().into();
        metadata["notice_through"] = response.through.into();
        if let Some(active) = notices(&metadata) {
            if !active.is_empty() {
                metadata["retraction"] = metadata["notices"].clone();
            }
        }
        return Ok(Some(metadata));
    }
    if row.decision == Match::Unresolved && row.candidates.is_empty() && row.omitted == 0 {
        return Ok(None);
    }
    Err(format!(
        "ERROR {doi} : identifier ownership was not verified"
    ))
}

impl Server {
    pub(super) async fn exchange(&self, call: &Call, mode: Use<'_>) -> Result<Vec<u8>, String> {
        let make = || {
            let route = endpoints::CITATIONS;
            let builder = call.attach(self.http.post(route.url(&self.api_base, &[])));
            match mode {
                Use::Lookup(_) | Use::Reverse => {
                    inbound_auth::apply_api_bearer(builder, &self.api_base, route)
                }
                Use::Read(_) => inbound_auth::apply_bearer(builder),
            }
        };
        let response = if matches!(mode, Use::Reverse) {
            match make().send().await {
                Ok(resp) if is_reverse_pressure_status(resp.status()) => {
                    let wait =
                        reverse_retry_delay(resp.headers().get(reqwest::header::RETRY_AFTER));
                    drop(resp);
                    tokio::time::sleep(wait).await;
                    make().send().await
                }
                result => result,
            }
        } else {
            self.send_read(make).await
        }
        .map_err(|e| format!("ERROR {} : {}", mode.label(), policy::scrub_error(&e)))?;
        if !response.status().is_success() {
            let code = response.status().as_u16();
            let binary = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.split(';').next())
                .is_some_and(|s| s.trim().eq_ignore_ascii_case(MIME));
            let message = if binary {
                let status = response.status();
                let wait = retry_after_header(response.headers())
                    .map(|wait| format!(" (Retry-After: {wait})"))
                    .unwrap_or_default();
                let detail = Call::receive(response)
                    .await
                    .and_then(|b| call.refusal(&b))
                    .unwrap_or_else(|_| "unreadable refusal".into());
                format!("{status}: {detail}{wait}")
            } else {
                error_detail(response).await
            };
            return Err(mode.error(code, &message));
        }
        Call::receive(response)
            .await
            .map_err(|e| format!("ERROR {} : {e}", mode.label()))
    }

    pub(super) async fn answer(
        &self,
        call: anyhow::Result<Call>,
        mode: Use<'_>,
    ) -> Result<Answer, String> {
        let call = call.map_err(|e| format!("CLIENT ERROR: {e}"))?;
        let body = self.exchange(&call, mode).await?;
        call.decode(&body)
            .map_err(|e| format!("ERROR {} : {e}", mode.label()))
    }

    pub(super) async fn lookup(&self, doi: &str) -> Lookup {
        let q = Query::new(Intent::Doi, doi);
        let answer = self.answer(Call::resolve(&[q]), Use::Lookup(doi)).await?;
        exact(doi, &answer, &answer.rows[0])
    }

    pub(super) async fn audit_records(&self, dois: &[String]) -> HashMap<String, Lookup> {
        let mut results = HashMap::new();
        for chunk in dois.chunks(MAX_BATCH) {
            let ids: Vec<_> = chunk.iter().filter_map(|doi| clean_doi(doi)).collect();
            if ids.is_empty() {
                continue;
            }
            let queries: Vec<_> = ids.iter().map(|id| Query::new(Intent::Doi, id)).collect();
            let answer = self
                .answer(Call::resolve(&queries), Use::Read("bibliography"))
                .await;
            for (i, id) in ids.into_iter().enumerate() {
                let found = match &answer {
                    Ok(answer) => exact(&id, answer, &answer.rows[i]),
                    Err(error) => Err(error.clone()),
                };
                results.insert(id, found);
            }
        }
        results
    }

    pub(super) async fn current_cache(&self, record: &Value) -> Result<bool, String> {
        let (Some(generation), Some(policy), Some(sequence)) = (
            record["generation"].as_u64(),
            record["policy"]
                .as_u64()
                .and_then(|v| u32::try_from(v).ok()),
            record["notice_sequence"].as_u64(),
        ) else {
            return Ok(false);
        };
        if record["notice_current"] != true {
            return Ok(false);
        }
        let call = Call::status().map_err(|e| format!("ERROR: {e}"))?;
        let body = self.exchange(&call, Use::Read("status")).await?;
        let coverage = call.coverage(&body).map_err(|e| format!("ERROR: {e}"))?;
        if coverage.sequence < sequence {
            return Err("ERROR: warning history moved backwards".into());
        }
        Ok(coverage.covers(generation, policy, sequence))
    }
}

pub(super) fn no_results(answer: &Answer) -> String {
    if answer.outcome == ookcite_mcp::citation_capnp::Outcome::Incomplete
        || answer
            .rows
            .iter()
            .any(|row| issue(row).is_some() || row.omitted > 0)
    {
        return "ERROR: search incomplete. No candidates are available.".into();
    }
    "No matches found".into()
}

fn fields(mask: u32) -> String {
    let labels = [
        "identifier",
        "title",
        "author",
        "year",
        "venue",
        "volume",
        "locator",
        "ORCID",
        "kind",
        "affiliation",
    ];
    let found: Vec<_> = labels
        .iter()
        .enumerate()
        .filter(|(i, _)| mask & (1 << i) != 0)
        .map(|(_, label)| *label)
        .collect();
    if found.is_empty() {
        "none".into()
    } else {
        found.join(", ")
    }
}

pub(super) fn ranked(text: &str, answer: &Answer, row: &Resolution, debug: bool) -> String {
    let mut lines = Vec::new();
    if debug {
        lines.push(format!(
            "Generation {}, policy {}, decision {:?}, reason {:?}.",
            answer.generation, answer.policy, row.decision, row.reason
        ));
        lines.push(format!(
            "{} candidates omitted. Notices {:?}, through {}.",
            row.omitted, answer.notice_state, answer.through
        ));
    }
    match choice(text, row) {
        TextMatch::Named(_) => {
            if let Some(index) = row.candidates.iter().position(|hit| {
                row.verified()
                    .is_some_and(|selected| hit.key == selected.key)
            }) {
                lines.push(format!("Verified selection: {}.", index + 1));
            }
        }
        TextMatch::Closest(_) => {
            lines.push("Candidates for review. Verify the edition before citing.".into())
        }
        TextMatch::Missing => lines.push(no_results(answer)),
    }
    if !answer.current() {
        lines.push("Notice status unchecked.".into());
    }
    if answer.outcome == ookcite_mcp::citation_capnp::Outcome::Incomplete {
        lines.push("Incomplete search. Some results may be missing.".into());
    }
    for (i, hit) in row.candidates.iter().enumerate() {
        let record = hit.metadata.as_ref();
        let title = record["title"].as_str().unwrap_or("?");
        let doi = record["doi"].as_str().unwrap_or("?");
        let venue = record["journal"].as_str().unwrap_or("N/A");
        let authors = crate::resolve_helpers::format_author_list(record);
        let mut line = format!(
            "{}. [score:{:.2}] title: {} | {} | {} (doi:{})",
            i + 1,
            hit.score,
            one_line(title),
            one_line(&authors),
            one_line(venue),
            one_line(doi)
        );
        if let Some(v) = hit.calibrated {
            line.push_str(&format!(" [calibrated:{v:.3}]"));
        }
        if debug {
            line.push_str(&format!(
                " | edition {} revision {} | agrees: {} | conflicts: {}",
                hit.key,
                hit.revision,
                fields(hit.evidence),
                fields(hit.contradictions)
            ));
        }
        for n in notices(record).into_iter().flatten() {
            line.push_str(&format!("\nNotice: {}", n.line()));
        }
        lines.push(line);
    }
    lines.join("\n")
}

pub(super) fn batch_lines(text: &[String], answer: &Answer) -> String {
    text.iter()
        .zip(&answer.rows)
        .enumerate()
        .map(|(i, (t, row))| {
            let n = i + 1;
            if let Some(error) = issue(row) {
                return format!("{n}. ERROR | {t} | {error}");
            }
            match choice(t, row) {
                TextMatch::Named(meta) => {
                    let title = meta["title"].as_str().unwrap_or("?");
                    let doi = meta["doi"].as_str().unwrap_or("?");
                    let journal = meta["journal"].as_str().unwrap_or("N/A");
                    let year = meta["date"]["year"]
                        .as_i64()
                        .map(|v| format!(" ({v})"))
                        .unwrap_or_default();
                    let authors = crate::resolve_helpers::format_author_list(&meta);
                    format!(
                        "{n}. RESOLVED | {title}{year} | {authors} | {journal} | doi:{doi}{}",
                        warnings(&meta)
                    )
                }
                TextMatch::Closest(record) => format!(
                    "{n}. NO CONFIDENT MATCH | {t} | closest record: {}",
                    crate::named_record::describe(&record)
                ),
                TextMatch::Missing => format!("{n}. NO CONFIDENT MATCH | {t}"),
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}
