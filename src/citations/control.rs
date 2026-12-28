//! Bound a new search, invalidate a cached proof and classify a refusal.
use super::{read, wire, Call, Operation, Resolution};
use anyhow::{bail, ensure, Result};
use wire::{FaultKind, Intent, NoticeState, Outcome};

#[derive(Clone, Debug, Default)]
pub struct Filters<'a> {
    pub created_after: &'a str,
    pub published_after: &'a str,
    pub container: &'a str,
    pub doi_prefix: &'a str,
    pub newest: bool,
    pub offset: u16,
}

impl Filters<'_> {
    pub(super) fn write(&self, mut p: wire::filters::Builder<'_>) -> Result<()> {
        for date in [self.created_after, self.published_after] {
            ensure!(
                date.is_empty()
                    || ((4..=40).contains(&date.len())
                        && date
                            .bytes()
                            .all(|b| b.is_ascii_digit() || b"-+:.TZtz".contains(&b))),
                "invalid date"
            );
        }
        ensure!(self.offset <= 1000, "offset past search window");
        ensure!(
            self.container.is_empty()
                || (!self.container.trim().is_empty()
                    && self.container.chars().count() <= 1024
                    && !self.container.contains('\0')),
            "invalid container"
        );
        if !self.doi_prefix.is_empty() {
            ensure!(
                self.doi_prefix.len() <= 128
                    && self.doi_prefix.strip_prefix("10.").is_some_and(|s| s
                        .split('.')
                        .all(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))),
                "invalid DOI prefix"
            );
            p.set_doi_prefix(self.doi_prefix);
        }
        if !self.container.is_empty() {
            p.set_container(self.container);
        }
        if !self.created_after.is_empty() {
            p.set_created_after(self.created_after);
        }
        if !self.published_after.is_empty() {
            p.set_published_after(self.published_after);
        }
        p.set_offset(self.offset);
        p.set_newest(self.newest);
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Coverage {
    pub generation: u64,
    pub policy: u32,
    pub sequence: u64,
    pub checked: u64,
    pub through: u64,
    pub current: bool,
}

impl Coverage {
    pub fn covers(&self, generation: u64, policy: u32, sequence: u64) -> bool {
        self.current
            && self.generation == generation
            && self.policy == policy
            && self.sequence == sequence
    }
}

fn doi(text: &str) -> String {
    let lower = text.trim().to_ascii_lowercase();
    for prefix in [
        "doi:",
        "https://doi.org/",
        "http://doi.org/",
        "https://dx.doi.org/",
    ] {
        if let Some(id) = lower.strip_prefix(prefix) {
            return id.trim().to_owned();
        }
    }
    lower
}

fn isbn(text: &str) -> String {
    let raw: String = text
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .flat_map(char::to_uppercase)
        .collect();
    let raw = raw.strip_prefix("ISBN").unwrap_or(&raw);
    if raw.len() == 10 && raw.is_ascii() && raw[..9].bytes().all(|c| c.is_ascii_digit()) {
        let mut key = format!("978{}", &raw[..9]);
        let sum = key
            .bytes()
            .enumerate()
            .map(|(i, c)| u32::from(c - b'0') * if i % 2 == 0 { 1 } else { 3 })
            .sum::<u32>();
        key.push_str(&((10 - sum % 10) % 10).to_string());
        return key;
    }
    raw.to_owned()
}

impl Call {
    pub fn status() -> Result<Self> {
        Self::encode(Operation::Status, 0, 0, |mut p| {
            p.set_status(());
            Ok(())
        })
    }

    pub fn coverage(&self, body: &[u8]) -> Result<Coverage> {
        ensure!(self.op == Operation::Status, "expected status");
        let message = self.frame(body)?;
        let p = self.reply(&message)?;
        read::checked(p)?;
        ensure!(
            p.get_rows()?.is_empty() && p.get_editions()?.is_empty() && p.get_notices()?.is_empty(),
            "unexpected data on a status check"
        );
        Ok(Coverage {
            generation: p.get_generation(),
            policy: p.get_policy(),
            sequence: p.get_notice_sequence(),
            checked: p.get_checked(),
            through: p.get_through(),
            current: p.get_outcome()? == Outcome::Ok
                && p.get_notice_state()? == NoticeState::Current,
        })
    }

    pub fn refusal(&self, body: &[u8]) -> Result<String> {
        let message = self.frame(body)?;
        let p = self.reply(&message)?;
        let outcome = p.get_outcome()?;
        ensure!(
            !matches!(
                outcome,
                Outcome::Unset | Outcome::Ok | Outcome::Incomplete | Outcome::Accepted
            ) && p.get_rows()?.is_empty()
                && p.get_editions()?.is_empty(),
            "unexpected refusal"
        );
        if !p.has_fault() {
            return Ok(format!("{outcome:?}"));
        }
        let f = p.get_fault()?;
        Ok(match (outcome, f.get_kind()?) {
            (Outcome::Quota, FaultKind::Allowance | FaultKind::Credits) => format!(
                "{} of {} remaining. Resets in {} seconds.",
                f.get_remaining(),
                f.get_limit(),
                f.get_reset_seconds()
            ),
            (Outcome::Denied, FaultKind::Plan) => {
                "The current plan does not allow this operation.".into()
            }
            (Outcome::Invalid, FaultKind::TooLarge) => "Request too large.".into(),
            (Outcome::Invalid, FaultKind::Query | FaultKind::Year) => {
                "Invalid citation query.".into()
            }
            _ => bail!("inconsistent refusal"),
        })
    }

    pub(super) fn check_identifiers(&self, rows: &[Resolution]) -> Result<()> {
        let message = self.frame(self.bytes())?;
        let input = message.get_root::<wire::request::Reader<'_>>()?;
        let wire::request::Resolve(inputs) = input.which()? else {
            bail!("expected resolve")
        };
        let queries = inputs?;
        for (row, query) in rows.iter().zip(queries.iter()) {
            let Some(hit) = row.verified() else { continue };
            let record = hit.metadata.as_ref();
            match query.get_intent()? {
                Intent::Doi => {
                    let wanted = doi(query.get_text()?.to_str()?);
                    ensure!(
                        hit.evidence & 1 != 0
                            && record["doi"].as_str().is_some_and(|v| doi(v) == wanted),
                        "mismatched DOI in verified result"
                    );
                }
                Intent::Isbn => {
                    let wanted = isbn(query.get_text()?.to_str()?);
                    ensure!(
                        hit.evidence & 1 != 0
                            && record["isbn"].as_str().is_some_and(|v| isbn(v) == wanted),
                        "mismatched ISBN in verified result"
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }
}
