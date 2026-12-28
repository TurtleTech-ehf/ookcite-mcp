//! Formatting, segmentation and normalization use bounded payloads.
use super::{
    exchange::{warnings, Use},
    Server,
};
use ookcite_mcp::citations::{Call, Fragment, Printing};
use serde_json::Value;

impl Server {
    pub(super) async fn document<T>(
        &self,
        request: anyhow::Result<Call>,
        label: &str,
        decode: fn(&Call, &[u8]) -> anyhow::Result<T>,
    ) -> Result<T, String> {
        let call = request.map_err(|e| format!("CLIENT ERROR: {e}"))?;
        let body = self.exchange(&call, Use::Read(label)).await?;
        decode(&call, &body).map_err(|e| format!("ERROR {label} : {e}"))
    }

    pub(super) async fn compose(
        &self,
        records: &[Value],
        style: &str,
        locale: &str,
        grouped: bool,
    ) -> Result<Printing, String> {
        self.document(
            Call::compose(
                &crate::entry_type::wire_entries(records),
                style,
                locale,
                grouped,
            ),
            "Format",
            Call::printing,
        )
        .await
    }

    pub(super) async fn segments(&self, text: &str) -> Result<Vec<Fragment>, String> {
        self.document(Call::segment(text), "Parse citations", Call::fragments)
            .await
    }

    pub(super) async fn styles(&self, text: &str, offset: u32, limit: u32) -> String {
        let Ok(limit) = u16::try_from(limit) else {
            return "CLIENT ERROR: invalid style limit".into();
        };
        let page = self
            .document(
                Call::styles(text, offset, limit),
                "List styles",
                Call::style_list,
            )
            .await;
        let items = match page {
            Ok(items) if items.is_empty() && text.is_empty() => {
                return format!("No styles at offset {offset}.")
            }
            Ok(items) if items.is_empty() => return "No styles found".into(),
            Ok(items) => items,
            Err(error) => return error,
        };
        let mut lines = Vec::new();
        for style in &items {
            let mut line = format!("ID: {} | Title: {}", style.id, style.title);
            if !style.category.is_empty() {
                line.push_str(&format!(" | Category: {}", style.category));
            }
            lines.push(line);
        }
        if text.is_empty() {
            lines.push(format!(
                "({} styles from offset {offset}. Next offset={})",
                items.len(),
                offset as usize + items.len()
            ));
        }
        lines.join("\n")
    }
}

pub(super) fn describe(i: usize, f: &Fragment) -> String {
    let mut text = format!("{}. {}", i + 1, f.source.trim());
    let mut hints = Vec::new();
    if let Some(m) = &f.record {
        for (label, field) in [
            ("title", &m["title"]),
            ("author", &m["authors"][0]["family"]),
            ("doi", &m["doi"]),
            ("isbn", &m["isbn"]),
        ] {
            if let Some(s) = field.as_str().filter(|s| !s.is_empty()) {
                hints.push(format!("{label}: {s}"));
            }
        }
        if let Some(year) = m["date"]["year"].as_u64() {
            hints.push(format!("year: {year}"));
        }
    }
    if !hints.is_empty() {
        text.push_str(&format!(
            "\n   Hints: {} (parser: {})",
            hints.join(", "),
            f.family
        ));
    }
    text
}

pub(super) fn notices(items: &[Value]) -> String {
    let mut text = String::new();
    for (i, entry) in items.iter().enumerate() {
        if entry["notice_current"].is_null() && entry["notices"].is_null() {
            continue;
        }
        let note = warnings(entry);
        if !note.is_empty() {
            text.push_str(&format!("\n[{}] {}", i + 1, note.trim()));
        }
    }
    text
}
