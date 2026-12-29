//! The binary citation protocol. A candidate belongs to its input position.
//! Only an explicit selection with positive evidence can verify an edition.
use crate::citation_capnp as wire;
use anyhow::{ensure, Result};
use capnp::{message, serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use wire::{Intent, Operation};

mod control;
mod documents;
mod draft;
mod read;
mod record;
pub use control::{Coverage, Filters};
pub use documents::{Fragment, Issue, Normalized, Printed, Printing, Style};
pub use read::{Answer, Hit, Resolution};

pub const MIME: &str = "application/x-capnp";
pub const MAX_REPLY: usize = 1 << 20;
pub const MAX_REQUEST: usize = 256 << 10;
pub const MAX_BATCH: usize = 50;
const VERSION: u16 = 1;
static IDS: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub struct Query<'a> {
    pub intent: Intent,
    pub text: &'a str,
    pub title: &'a str,
    pub authors: Vec<&'a str>,
    pub venue: &'a str,
    pub volume: &'a str,
    pub locator: &'a str,
    pub identifier: &'a str,
    pub orcid: &'a str,
    pub affiliation: &'a str,
    pub kind: &'a str,
    pub year: u16,
    pub year_min: u16,
    pub year_max: u16,
    pub live: bool,
    pub filters: Option<Filters<'a>>,
}

impl<'a> Query<'a> {
    pub fn new(intent: Intent, text: &'a str) -> Self {
        Self {
            intent,
            text,
            title: "",
            authors: vec![],
            venue: "",
            volume: "",
            locator: "",
            identifier: "",
            orcid: "",
            affiliation: "",
            kind: "",
            year: 0,
            year_min: 0,
            year_max: 0,
            live: false,
            filters: None,
        }
    }

    fn write(&self, mut p: wire::query::Builder<'_>) -> Result<()> {
        let high = if self.year_max == 0 {
            9999
        } else {
            self.year_max
        };
        ensure!(
            self.intent != Intent::Unset && !self.text.trim().is_empty(),
            "missing citation query"
        );
        ensure!(
            self.year_min <= high
                && high <= 9999
                && (self.year == 0 || (self.year_min..=high).contains(&self.year)),
            "invalid publication window"
        );
        ensure!(self.authors.len() <= 64, "too many names");
        if let Some(f) = &self.filters {
            ensure!(self.intent == Intent::Topic, "expected a topic");
            f.write(p.reborrow().init_filters())?;
        }
        p.set_intent(self.intent);
        p.set_live(self.live);
        p.set_year(self.year);
        p.set_year_min(self.year_min);
        p.set_year_max(self.year_max);
        macro_rules! field {
            ($field:ident,$method:ident,$max:expr) => {
                if !self.$field.is_empty() {
                    ensure!(
                        !self.$field.trim().is_empty()
                            && self.$field.chars().count() <= $max
                            && !self.$field.contains('\0'),
                        "invalid citation field"
                    );
                    p.$method(self.$field);
                }
            };
        }
        field!(text, set_text, 8000);
        field!(title, set_title, 8000);
        field!(venue, set_venue, 1024);
        field!(volume, set_volume, 128);
        field!(locator, set_locator, 128);
        field!(identifier, set_identifier, 512);
        field!(orcid, set_orcid, 512);
        field!(affiliation, set_affiliation, 1024);
        field!(kind, set_kind, 128);
        if !self.authors.is_empty() {
            let mut names = p.init_authors(self.authors.len() as u32);
            for (i, &name) in self.authors.iter().enumerate() {
                ensure!(
                    !name.trim().is_empty() && name.chars().count() <= 512 && !name.contains('\0'),
                    "invalid author"
                );
                names.set(i as u32, name);
            }
        }
        Ok(())
    }
}

/// Reuse the same bytes for a bounded retry of a read.
#[derive(Debug)]
pub struct Call {
    id: u64,
    op: Operation,
    slots: usize,
    limit: usize,
    bytes: Vec<u8>,
}

impl Call {
    pub fn id(&self) -> u64 {
        self.id
    }
    pub fn operation(&self) -> Operation {
        self.op
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    fn encode(
        op: Operation,
        slots: usize,
        limit: usize,
        fill: impl FnOnce(wire::request::Builder<'_>) -> Result<()>,
    ) -> Result<Self> {
        let id = IDS.fetch_add(1, Ordering::Relaxed);
        ensure!(id != 0, "invalid request sequence");
        let mut message = message::Builder::new_default();
        let mut p = message.init_root::<wire::request::Builder<'_>>();
        p.set_version(VERSION);
        p.set_request_id(id);
        p.set_budget_ms(5000);
        fill(p)?;
        ensure!(
            serialize::compute_serialized_size_in_words(&message) <= MAX_REQUEST / 8
                && message.get_segments_for_output().len() <= 16,
            "citation request exceeds the size limit"
        );
        Ok(Self {
            id,
            op,
            slots,
            limit,
            bytes: serialize::write_message_to_words(&message),
        })
    }

    pub fn resolve(items: &[Query<'_>]) -> Result<Self> {
        ensure!(
            (1..=MAX_BATCH).contains(&items.len()),
            "expected 1 to 50 inputs"
        );
        Self::encode(Operation::Resolve, items.len(), MAX_BATCH, |p| {
            let mut q = p.init_resolve(items.len() as u32);
            for (i, item) in items.iter().enumerate() {
                ensure!(item.filters.is_none(), "filter on a resolution");
                item.write(q.reborrow().get(i as u32))?;
            }
            Ok(())
        })
    }

    pub fn search(item: &Query<'_>, limit: u16, cursor: &str) -> Result<Self> {
        ensure!(
            (1..=50).contains(&limit)
                && cursor.len() <= 512
                && !cursor.chars().any(char::is_control),
            "invalid result window"
        );
        Self::encode(Operation::Search, 1, limit as usize, |p| {
            let mut search = p.init_search();
            search.set_limit(limit);
            if !cursor.is_empty() {
                search.set_cursor(cursor);
            }
            item.write(search.init_query())
        })
    }

    pub fn attach(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        request
            .header(reqwest::header::ACCEPT, MIME)
            .header(reqwest::header::CONTENT_TYPE, MIME)
            .body(self.bytes.clone())
    }

    pub async fn receive(mut response: reqwest::Response) -> Result<Vec<u8>> {
        let mut media = response
            .headers()
            .get_all(reqwest::header::CONTENT_TYPE)
            .iter();
        let kind = media
            .next()
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split(';').next());
        ensure!(
            media.next().is_none() && kind.is_some_and(|s| s.trim().eq_ignore_ascii_case(MIME)),
            "expected a binary citation reply"
        );
        let size = response.content_length().unwrap_or_default();
        ensure!(
            size <= MAX_REPLY as u64,
            "citation reply exceeds {MAX_REPLY} bytes"
        );
        let mut body = Vec::with_capacity(size as usize);
        while let Some(chunk) = response.chunk().await? {
            ensure!(
                chunk.len() <= MAX_REPLY - body.len(),
                "citation reply exceeds {MAX_REPLY} bytes"
            );
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    pub fn decode(&self, bytes: &[u8]) -> Result<Answer> {
        let message = self.frame(bytes)?;
        read::answer(self, self.reply(&message)?)
    }

    fn frame(&self, bytes: &[u8]) -> Result<message::Reader<serialize::OwnedSegments>> {
        ensure!(
            (16..=MAX_REPLY).contains(&bytes.len()) && bytes.len().is_multiple_of(8),
            "invalid citation response size"
        );
        let segments = u32::from_le_bytes(bytes[..4].try_into()?);
        ensure!(
            segments < 16 && bytes[4..8] != [0; 4],
            "invalid segment count"
        );
        let mut rest = bytes;
        let mut options = message::ReaderOptions::new();
        options.nesting_limit(16);
        options.traversal_limit_in_words(Some((bytes.len() / 8).max(64)));
        let message = serialize::read_message(&mut rest, options)?;
        ensure!(rest.is_empty(), "unexpected trailing response");
        Ok(message)
    }

    fn reply<'a>(
        &self,
        message: &'a message::Reader<serialize::OwnedSegments>,
    ) -> Result<wire::reply::Reader<'a>> {
        let reply = message.get_root::<wire::reply::Reader<'_>>()?;
        ensure!(
            reply.get_version() == VERSION
                && reply.get_operation()? == self.op
                && reply.get_request_id() == self.id
                && reply.get_capabilities() == 0,
            "mismatched citation response"
        );
        Ok(reply)
    }
}
