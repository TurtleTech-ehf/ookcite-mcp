//! Doctor/health write-probe classification, bounded body readers, and
//! credential/token redaction for diagnostic summaries.

use crate::policy;

const PROBE_SUMMARY_CHARS: usize = 120;
const KNOWN_WRITE_REFUSAL: &str =
    "collection preconditions cannot be used; refusing collection writes";

/// The server refuses a write for its own state: its preconditions cannot be
/// used, its check of them has not ended, or the check could not reach the
/// store. It says so with either status.
fn response_refuses_collection_writes(status: reqwest::StatusCode, body: &str) -> bool {
    let lower = body.to_ascii_lowercase();
    matches!(status.as_u16(), 400 | 503)
        && [
            "collection preconditions cannot be used",
            "refusing collection writes",
            "have not been checked",
            "collection preconditions could not be checked",
        ]
        .iter()
        .any(|sentence| lower.contains(sentence))
}

/// The answer of the API for a collection that the caller does not have: a
/// problem document that says `not found`, or a text that names the
/// collection as missing. A gateway, or a server without the route, answers
/// 404 with another body, and that says nothing about the collections.
fn reports_absent_collection(status: reqwest::StatusCode, body: &str) -> bool {
    if status.as_u16() != 404 {
        return false;
    }
    let names_the_collection = |text: &str| {
        text.trim()
            .to_ascii_lowercase()
            .starts_with("collection not found")
    };
    match serde_json::from_str::<serde_json::Value>(body) {
        Ok(problem) => ["detail", "error", "message"].iter().any(|field| {
            problem[*field].as_str().is_some_and(|text| {
                text.eq_ignore_ascii_case("not found") || names_the_collection(text)
            })
        }),
        Err(_) => names_the_collection(body),
    }
}

/// What the removal of an entry from a collection that is not there tells
/// about writes. The server asks its write lock before it looks for the
/// collection, so a report of the missing collection means that the lock let
/// the request pass.
pub(super) fn classify_write_probe(status: reqwest::StatusCode, body: &str) -> String {
    let summary = redact_probe_summary(body);
    if response_refuses_collection_writes(status, body) {
        probe_status_line("refused", status, &summary)
    } else if reports_absent_collection(status, body) {
        probe_status_line("allowed", status, "")
    } else {
        probe_status_line("unchecked", status, &summary)
    }
}

fn probe_status_line(label: &str, status: reqwest::StatusCode, summary: &str) -> String {
    let summary = summary.trim();
    if summary.is_empty() {
        format!("collection writes: {label} ({status})")
    } else {
        format!("collection writes: {label} ({status} {summary})")
    }
}

/// Status plus a short summary. Bearer tokens, key assignments, URL
/// userinfo, and long hex or base64 runs are removed. The known refusal
/// sentence stays readable when the body contains it.
pub(super) fn redact_probe_summary(body: &str) -> String {
    let mut text = policy::redact_urls_in_text(body.trim());
    text = redact_bearer_tokens(&text);
    text = redact_key_assignments(&text);
    text = redact_ookc_keys(&text);
    text = redact_long_token_runs(&text);
    let mut summary: String = text.chars().take(PROBE_SUMMARY_CHARS).collect();
    if body.to_ascii_lowercase().contains(KNOWN_WRITE_REFUSAL)
        && !summary.to_ascii_lowercase().contains(KNOWN_WRITE_REFUSAL)
    {
        summary = KNOWN_WRITE_REFUSAL.to_string();
    }
    summary
}

fn redact_bearer_tokens(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if bearer_at(bytes, index) {
            let mut cursor = index + "bearer".len();
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            let token_start = cursor;
            while cursor < bytes.len() && is_secret_token_byte(bytes[cursor]) {
                cursor += 1;
            }
            if token_start > index + "bearer".len() && cursor > token_start {
                out.push_str("Bearer [redacted]");
                index = cursor;
                continue;
            }
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn bearer_at(bytes: &[u8], index: usize) -> bool {
    let word = b"bearer";
    if index + word.len() > bytes.len() || !bytes[index..].starts_with(word) {
        return false;
    }
    let before_ok = index == 0 || !bytes[index - 1].is_ascii_alphanumeric();
    let after = index + word.len();
    let after_ok = after == bytes.len() || !bytes[after].is_ascii_alphanumeric();
    before_ok && after_ok
}

fn is_secret_token_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'+' | b'/' | b'-' | b'=')
}

fn redact_key_assignments(text: &str) -> String {
    const KEYS: &[&[u8]] = &[
        b"access_token",
        b"access-token",
        b"api_key",
        b"api-key",
        b"apikey",
        b"password",
        b"secret",
        b"token",
        b"key",
    ];
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if let Some(end) = assignment_end(bytes, index, KEYS) {
            out.push_str("[redacted]");
            index = end;
            continue;
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn assignment_end(bytes: &[u8], index: usize, keys: &[&[u8]]) -> Option<usize> {
    if index > 0 && (bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_') {
        return None;
    }
    for key in keys {
        if index + key.len() > bytes.len() || !bytes[index..].starts_with(key) {
            continue;
        }
        let mut cursor = index + key.len();
        if cursor < bytes.len() && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_')
        {
            continue;
        }
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor >= bytes.len() || (bytes[cursor] != b'=' && bytes[cursor] != b':') {
            continue;
        }
        cursor += 1;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let value_start = cursor;
        while cursor < bytes.len() && !bytes[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        if cursor > value_start {
            return Some(cursor);
        }
    }
    None
}

fn redact_ookc_keys(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if let Some(end) = ookc_key_end(bytes, index) {
            out.push_str("[redacted]");
            index = end;
            continue;
        }
        let Some(ch) = text[index..].chars().next() else {
            break;
        };
        out.push(ch);
        index += ch.len_utf8();
    }
    out
}

fn ookc_key_end(bytes: &[u8], index: usize) -> Option<usize> {
    if index > 0 && (bytes[index - 1].is_ascii_alphanumeric() || bytes[index - 1] == b'_') {
        return None;
    }
    const PREFIX: &[u8] = b"ookc_";
    if index + PREFIX.len() > bytes.len() || !bytes[index..].starts_with(PREFIX) {
        return None;
    }
    let mut cursor = index + PREFIX.len();
    if cursor >= bytes.len() || !bytes[cursor].is_ascii_alphanumeric() {
        return None;
    }
    while cursor < bytes.len() && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_') {
        cursor += 1;
    }
    Some(cursor)
}

fn redact_long_token_runs(text: &str) -> String {
    const MIN_RUN: usize = 32;
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.chars().count() >= MIN_RUN {
            out.push_str("[redacted]");
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for ch in text.chars() {
        if is_token_run_char(ch) {
            run.push(ch);
        } else {
            flush(&mut run, &mut out);
            out.push(ch);
        }
    }
    flush(&mut run, &mut out);
    out
}

fn is_token_run_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || matches!(ch, '+' | '/' | '-' | '_' | '=')
}

pub(super) fn probe_collection_id() -> String {
    format!("ookcite-doctor-{}", uuid::Uuid::new_v4().simple())
}

pub(super) fn probe_entry_id() -> String {
    format!("ookcite-doctor-entry-{}", uuid::Uuid::new_v4().simple())
}

const PROBE_BODY_CAP: usize = 4096;

/// The first few kilobytes, or an error when the bytes are not UTF-8.
/// A lossy decode would keep a secret that sat in front of a bad byte.
pub(super) async fn read_probe_body(mut response: reqwest::Response) -> Result<String, ()> {
    let mut buf = Vec::new();
    let mut hit_cap = false;
    loop {
        if buf.len() >= PROBE_BODY_CAP {
            hit_cap = true;
            break;
        }
        match response.chunk().await {
            Ok(Some(chunk)) => {
                let room = PROBE_BODY_CAP - buf.len();
                if chunk.len() > room {
                    buf.extend_from_slice(&chunk[..room]);
                    hit_cap = true;
                    break;
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => return Err(()),
        }
    }
    match String::from_utf8(buf) {
        Ok(text) => Ok(text),
        Err(error) => {
            let utf8 = error.utf8_error();
            if hit_cap && utf8.error_len().is_none() {
                let valid = utf8.valid_up_to();
                let bytes = error.into_bytes();
                String::from_utf8(bytes[..valid].to_vec()).map_err(|_| ())
            } else {
                Err(())
            }
        }
    }
}
