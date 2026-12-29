//! Validate a reply before making a single candidate available.
use super::{record, wire, Call, Operation, MAX_BATCH};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use wire::{Match, NoticeState, Outcome, Reason};

#[derive(Clone, Debug)]
pub struct Answer {
    pub generation: u64,
    pub policy: u32,
    pub outcome: Outcome,
    pub notice_state: NoticeState,
    pub sequence: u64,
    pub checked: u64,
    pub through: u64,
    pub cursor: String,
    pub rows: Vec<Resolution>,
}

impl Answer {
    pub fn current(&self) -> bool {
        self.outcome == Outcome::Ok
            && self.notice_state == NoticeState::Current
            && self.through > 0
            && self.checked >= self.through
    }
}

#[derive(Clone, Debug)]
pub struct Hit {
    pub key: String,
    pub revision: u64,
    pub origin: wire::Origin,
    pub evidence: u32,
    pub contradictions: u32,
    pub score: f64,
    pub calibrated: Option<f64>,
    pub metadata: Arc<Value>,
}

impl Hit {
    pub fn origin_name(&self) -> Option<&'static str> {
        use wire::Origin;
        Some(match self.origin {
            Origin::Unknown => return None,
            Origin::Crossref => "Crossref",
            Origin::DataCite => "DataCite",
            Origin::OpenAlex => "OpenAlex",
            Origin::Orcid => "ORCID",
            Origin::Catalog => "catalog",
            Origin::Lexical => "lexical index",
            Origin::Vector => "vector index",
            Origin::Repository => "repository",
            Origin::Journal => "citation journal",
        })
    }
}

#[derive(Clone, Debug)]
pub struct Resolution {
    pub decision: Match,
    pub reason: Reason,
    pub omitted: u32,
    pub candidates: Vec<Hit>,
    selected: Option<usize>,
}

impl Resolution {
    pub fn verified(&self) -> Option<&Hit> {
        self.selected
            .and_then(|i| self.candidates.get(i))
            .filter(|hit| {
                self.decision == Match::Verified
                    && self.omitted == 0
                    && hit.evidence != 0
                    && hit.contradictions == 0
            })
    }
}

pub(super) fn checked(p: wire::reply::Reader<'_>) -> Result<()> {
    ensure!(
        matches!(p.get_outcome()?, Outcome::Ok | Outcome::Incomplete),
        "citation service returned no result"
    );
    ensure!(
        !p.has_fault() && p.get_generation() > 0 && p.get_policy() > 0,
        "missing publication or policy"
    );
    ensure!(
        p.get_notice_state()? != NoticeState::Current
            || p.get_through() > 0 && p.get_checked() >= p.get_through(),
        "invalid notice coverage"
    );
    Ok(())
}

pub(super) fn answer(call: &Call, p: wire::reply::Reader<'_>) -> Result<Answer> {
    checked(p)?;
    let items = p.get_rows()?;
    let count = items.len() as usize;
    ensure!(
        match call.op {
            Operation::Resolve => count == call.slots,
            Operation::Search => count <= 1,
            _ => false,
        },
        "missing or unexpected citation results"
    );
    let editions = record::dictionary(p)?;
    let mut rows = Vec::with_capacity(count);
    for (index, r) in items.iter().enumerate() {
        let decision = r.get_decision()?;
        let reason = r.get_reason()?;
        ensure!(
            r.get_position() as usize == index && reason != Reason::Unset,
            "wrong result position"
        );
        ensure!(
            if call.op == Operation::Search {
                decision == Match::Ranked
            } else {
                matches!(
                    decision,
                    Match::Verified
                        | Match::Unresolved
                        | Match::Ambiguous
                        | Match::Partial
                        | Match::Failed
                )
            },
            "invalid resolution"
        );
        let key = r.get_selected()?.to_str()?;
        let hits = r.get_candidates()?;
        ensure!(
            hits.len() as usize <= call.limit.min(MAX_BATCH),
            "too many candidates"
        );
        let mut candidates = Vec::with_capacity(hits.len() as usize);
        let mut seen = HashSet::new();
        let mut selected = None;
        for hit in hits.iter() {
            let id = hit.get_key()?.to_str()?;
            ensure!(seen.insert(id), "duplicate candidate");
            let (revision, metadata) = editions
                .get(id)
                .ok_or_else(|| anyhow::anyhow!("missing edition"))?;
            let evidence = hit.get_evidence();
            let contradictions = hit.get_contradictions();
            ensure!(
                (evidence | contradictions) < 1024 && evidence & contradictions == 0,
                "invalid citation evidence"
            );
            let score = hit.get_raw_score();
            let calibrated = hit.get_has_calibration().then(|| hit.get_calibrated());
            ensure!(
                score.is_finite() && calibrated.is_none_or(|v| (0.0..=1.0).contains(&v)),
                "invalid score"
            );
            if id == key {
                selected = Some(candidates.len());
            }
            candidates.push(Hit {
                key: id.to_owned(),
                origin: hit.get_origin()?,
                revision: *revision,
                metadata: metadata.clone(),
                evidence,
                contradictions,
                score,
                calibrated,
            });
        }
        let row = Resolution {
            decision,
            reason,
            omitted: r.get_omitted(),
            candidates,
            selected,
        };
        if decision == Match::Verified {
            ensure!(
                matches!(reason, Reason::Identifier | Reason::Agreement)
                    && row.verified().is_some(),
                "unsupported verification"
            );
        } else {
            ensure!(key.is_empty() && selected.is_none(), "unexpected choice");
        }
        rows.push(row);
    }
    let cursor = p.get_cursor()?.to_str()?;
    ensure!(
        cursor.len() <= 512
            && !cursor.chars().any(char::is_control)
            && (cursor.is_empty() || call.op == Operation::Search),
        "invalid cursor"
    );
    if call.op == Operation::Resolve {
        call.check_identifiers(&rows)?;
    }
    Ok(Answer {
        generation: p.get_generation(),
        policy: p.get_policy(),
        outcome: p.get_outcome()?,
        notice_state: if p.get_notice_state()? == NoticeState::Current
            && editions.values().any(|(_, m)| m["notice_current"] != true)
        {
            NoticeState::Partial
        } else {
            p.get_notice_state()?
        },
        sequence: p.get_notice_sequence(),
        checked: p.get_checked(),
        through: p.get_through(),
        cursor: cursor.to_owned(),
        rows,
    })
}
