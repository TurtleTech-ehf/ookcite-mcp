//! Reverse-lookup and free-text resolve helpers.

use crate::http_error::failure_rank;
use tokio::time::{sleep, Duration};

pub(crate) fn format_author_list(meta: &serde_json::Value) -> String {
    let Some(authors) = meta.get("authors").and_then(|a| a.as_array()) else {
        return "Unknown author".into();
    };
    let names: Vec<String> = authors
        .iter()
        .take(3)
        .map(|a| {
            let given = a["given"].as_str().unwrap_or("").trim();
            let family = a["family"].as_str().unwrap_or("").trim();
            format!("{given} {family}").trim().to_string()
        })
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() {
        "Unknown author".into()
    } else {
        names.join("; ")
    }
}

/// Characters of a citation repeated in the line that calls it unresolved.
const EXCERPT_CHARS: usize = 60;

/// The start of a citation for an error line, cut between two characters.
/// Counted in bytes, the cut falls inside a letter as soon as a name before
/// it has an accent, and slicing there panics.
pub fn excerpt(citation: &str) -> &str {
    citation
        .char_indices()
        .nth(EXCERPT_CHARS)
        .map_or(citation, |(end, _)| &citation[..end])
}

/// The DOI a metadata object names, lowercased and bare.
pub fn metadata_doi(metadata: &serde_json::Value) -> Option<String> {
    metadata
        .get("doi")
        .and_then(|value| value.as_str())
        .map(|doi| {
            doi.trim()
                .to_ascii_lowercase()
                .trim_start_matches("doi:")
                .to_string()
        })
        .filter(|doi| !doi.is_empty())
}

/// The record for one citation of a batch.
#[derive(Debug)]
pub struct BatchItem {
    pub record: serde_json::Value,
    /// What the record puts differently than the citation.
    pub doubt: Option<String>,
}

impl From<serde_json::Value> for BatchItem {
    fn from(record: serde_json::Value) -> Self {
        Self {
            record,
            doubt: None,
        }
    }
}

/// What a batch of citations came to, in the order the caller gave them.
#[derive(Debug, Default)]
pub struct BatchOutcome {
    pub entries: Vec<serde_json::Value>,
    pub doubts: Vec<String>,
    /// A throttle or an outage comes before a citation that has no record.
    pub errors: Vec<String>,
}

impl BatchOutcome {
    pub fn of(items: impl IntoIterator<Item = Result<BatchItem, String>>) -> Self {
        let mut outcome = Self::default();
        for item in items {
            match item {
                Ok(BatchItem { record, doubt }) => {
                    outcome.entries.push(record);
                    outcome.doubts.extend(doubt);
                }
                Err(error) => outcome.errors.push(error),
            }
        }
        outcome.errors.sort_by_key(|error| failure_rank(error));
        outcome
    }
}

fn is_retryable_lookup_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 502..=504)
}

/// Retry a citation search once under server pressure or a gateway timeout.
pub fn is_reverse_pressure_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 503 | 504)
}

const DEFAULT_REVERSE_RETRY_SECS: u64 = 2;
const REVERSE_RETRY_CAP: Duration = Duration::from_secs(5);

/// Wait `Retry-After` seconds when that header is a delay, otherwise 2s,
/// without letting an upstream hold the tool call longer than five seconds.
pub fn reverse_retry_delay(retry_after: Option<&reqwest::header::HeaderValue>) -> Duration {
    retry_after
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .map(Duration::from_secs)
        .unwrap_or(Duration::from_secs(DEFAULT_REVERSE_RETRY_SECS))
        .min(REVERSE_RETRY_CAP)
}

/// Attempts a repeatable request gets before its 502/503/504 is reported.
const IDEMPOTENT_READ_ATTEMPTS: u8 = 3;
/// Longest wait between two attempts, whatever `Retry-After` asks for.
const IDEMPOTENT_RETRY_CAP: Duration = Duration::from_secs(5);

/// Delay before the next attempt of a repeatable request.
pub fn idempotent_retry_delay(retry_after: Option<&reqwest::header::HeaderValue>) -> Duration {
    reverse_retry_delay(retry_after).min(IDEMPOTENT_RETRY_CAP)
}

/// Send a request that is safe to repeat, again after 502/503/504.
///
/// A restart of the API answers every route with 503 for about a minute and
/// a half, so one refusal says nothing about the store behind the route.
/// Callers pass a read, or a write the server itself treats as a duplicate.
pub async fn send_idempotent_with_retry<F>(make: F) -> Result<reqwest::Response, reqwest::Error>
where
    F: Fn() -> reqwest::RequestBuilder,
{
    let mut attempt = 1u8;
    loop {
        let response = make().send().await?;
        if attempt >= IDEMPOTENT_READ_ATTEMPTS || !is_retryable_lookup_status(response.status()) {
            return Ok(response);
        }
        attempt += 1;
        sleep(idempotent_retry_delay(
            response.headers().get(reqwest::header::RETRY_AFTER),
        ))
        .await;
    }
}

#[cfg(test)]
mod tests {
    use super::is_retryable_lookup_status;
    use reqwest::StatusCode;

    #[test]
    fn idempotent_retry_delay_is_capped() {
        let long = reqwest::header::HeaderValue::from_static("120");
        assert_eq!(
            super::idempotent_retry_delay(Some(&long)),
            std::time::Duration::from_secs(5)
        );
        assert_eq!(
            super::idempotent_retry_delay(None),
            std::time::Duration::from_secs(2)
        );
    }

    #[test]
    fn reverse_retry_delay_is_capped() {
        let long = reqwest::header::HeaderValue::from_static("120");
        assert_eq!(
            super::reverse_retry_delay(Some(&long)),
            std::time::Duration::from_secs(5)
        );
    }

    #[test]
    fn lookup_retry_policy_stops_on_rate_limit() {
        assert!(!is_retryable_lookup_status(StatusCode::TOO_MANY_REQUESTS));
    }

    #[test]
    fn lookup_retry_policy_keeps_transient_gateway_retries() {
        for status in [
            StatusCode::BAD_GATEWAY,
            StatusCode::SERVICE_UNAVAILABLE,
            StatusCode::GATEWAY_TIMEOUT,
        ] {
            assert!(is_retryable_lookup_status(status), "status {status}");
        }
    }

    #[test]
    fn reverse_retry_policy_is_pressure_and_timeout_only() {
        use super::is_reverse_pressure_status;
        assert!(is_reverse_pressure_status(StatusCode::SERVICE_UNAVAILABLE));
        assert!(is_reverse_pressure_status(StatusCode::GATEWAY_TIMEOUT));
        assert!(!is_reverse_pressure_status(StatusCode::BAD_GATEWAY));
        assert!(!is_reverse_pressure_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(!is_reverse_pressure_status(StatusCode::REQUEST_TIMEOUT));
    }

    #[test]
    fn reverse_retry_delay_uses_retry_after_seconds_else_two() {
        use super::reverse_retry_delay;
        use reqwest::header::HeaderValue;
        use tokio::time::Duration;

        assert_eq!(reverse_retry_delay(None), Duration::from_secs(2));
        let zero = HeaderValue::from_static("0");
        assert_eq!(reverse_retry_delay(Some(&zero)), Duration::from_secs(0));
        let five = HeaderValue::from_static("5");
        assert_eq!(reverse_retry_delay(Some(&five)), Duration::from_secs(5));
        let padded = HeaderValue::from_static(" 3 ");
        assert_eq!(reverse_retry_delay(Some(&padded)), Duration::from_secs(3));
        let http_date = HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT");
        assert_eq!(
            reverse_retry_delay(Some(&http_date)),
            Duration::from_secs(2)
        );
    }
}
