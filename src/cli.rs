//! Startup probes: API key validation and update check.

use serde::Deserialize;

use ookcite_mcp::endpoints;

use crate::constants::ANON_DAILY_LOOKUPS;

/// Largest `/api/v1/me` JSON response body read by startup and setup probes (64 KiB).
pub(crate) const ME_BODY_LIMIT: usize = 64 * 1024;
/// Largest npm registry metadata JSON response read by the update check (1 MiB).
const NPM_PACKAGE_BODY_LIMIT: usize = 1024 * 1024;

fn declared_content_length(response: &reqwest::Response) -> Option<u64> {
    response.content_length().or_else(|| {
        response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
    })
}

/// Read and deserialize an HTTP JSON body while enforcing a hard byte cap.
///
/// Rejects responses whose declared `Content-Length` exceeds `max_bytes`
/// before reading any body bytes, and aborts streaming as soon as received
/// chunks would cross `max_bytes`.
pub(crate) async fn read_capped_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<T, String> {
    let declared_length = declared_content_length(&response);
    if declared_length.is_some_and(|len| u64::try_from(max_bytes).is_ok_and(|limit| len > limit)) {
        return Err(format!("response body exceeded {max_bytes} bytes"));
    }
    let initial_capacity = declared_length
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(max_bytes).min(64 * 1024));
    let mut buf = Vec::with_capacity(initial_capacity);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|err| crate::policy::scrub_error(&err))?
    {
        if buf
            .len()
            .checked_add(chunk.len())
            .is_none_or(|next_len| next_len > max_bytes)
        {
            return Err(format!("response body exceeded {max_bytes} bytes"));
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf).map_err(|err| format!("response was not valid JSON: {err}"))
}

/// The `/me` fields the startup line reads. The counts are `u64` so a limit
/// above `u32::MAX` still decodes and reads as unlimited.
#[derive(Deserialize)]
struct MeResponse {
    authenticated: bool,
    plan: String,
    lookups_remaining: u64,
    lookups_limit: u64,
}

pub async fn load_configured_auth() -> anyhow::Result<bool> {
    use ookcite_mcp::credentials::{load_credential, CredentialConfig, SystemKeyring};
    use secrecy::ExposeSecret as _;

    let config = CredentialConfig::from_environment();
    let Some(credential) = load_credential(&config, &SystemKeyring).await? else {
        return Ok(false);
    };
    std::env::set_var("OOKCITE_API_KEY", credential.expose_secret());
    Ok(true)
}

/// Print what the API at `api_base` knows about the configured key.
pub async fn validate_auth(api_base: &str) {
    let status = match std::env::var("OOKCITE_API_KEY") {
        Ok(key) if !key.is_empty() => key_status(api_base, &key).await,
        _ => format!(
            "anonymous mode ({ANON_DAILY_LOOKUPS} lookups/day). \
             Set OOKCITE_API_KEY for more."
        ),
    };
    eprintln!("ookcite-mcp: {status}");
}

async fn key_status(api_base: &str, api_key: &str) -> String {
    let client = match crate::constants::build_api_client(5, reqwest::header::HeaderMap::new()) {
        Ok(client) => client,
        Err(err) => return format!("WARNING: could not build HTTP client: {err}"),
    };
    let resp = client
        .get(endpoints::ME.url(api_base, &[]))
        .header("origin", "https://ookcite.turtletech.us")
        .header("authorization", format!("Bearer {api_key}"))
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => {
            match read_capped_json::<MeResponse>(r, ME_BODY_LIMIT).await {
                Ok(me) if me.authenticated => {
                    if crate::constants::is_unlimited_limit(me.lookups_limit) {
                        format!("{} plan, unlimited lookups", me.plan)
                    } else {
                        format!(
                            "{} plan, {}/{} lookups remaining",
                            me.plan, me.lookups_remaining, me.lookups_limit
                        )
                    }
                }
                _ => "WARNING: API key not recognized".into(),
            }
        }
        _ => "WARNING: could not reach API for key validation".into(),
    }
}

pub async fn check_for_updates() {
    let current = env!("CARGO_PKG_VERSION");
    let client = match crate::constants::build_api_client(3, reqwest::header::HeaderMap::new()) {
        Ok(client) => client,
        Err(_) => return,
    };

    #[derive(Deserialize)]
    struct NpmPackage {
        #[serde(rename = "dist-tags")]
        dist_tags: std::collections::HashMap<String, String>,
    }

    let resp = client
        .get("https://registry.npmjs.org/@turtletech/ookcite-mcp")
        .header("accept", "application/vnd.npm.install-v1+json")
        .send()
        .await;

    let latest = match resp {
        Ok(r) if r.status().is_success() => {
            read_capped_json::<NpmPackage>(r, NPM_PACKAGE_BODY_LIMIT)
                .await
                .ok()
                .and_then(|p| p.dist_tags.get("latest").cloned())
        }
        _ => None,
    };

    if let Some(ref latest) = latest {
        if latest != current {
            eprintln!(
                "ookcite-mcp: UPDATE AVAILABLE: v{current} -> v{latest}. \
                 Run: npx @turtletech/ookcite-mcp@latest setup"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[tokio::test]
    async fn the_startup_check_asks_the_configured_api() {
        let api = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/v1/me"))
            .and(header("authorization", "Bearer ookc_test"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "authenticated": true,
                "plan": "academic",
                "lookups_remaining": 12,
                "lookups_limit": 20_000
            })))
            .expect(1)
            .mount(&api)
            .await;
        assert_eq!(
            key_status(&api.uri(), "ookc_test").await,
            "academic plan, 12/20000 lookups remaining"
        );
    }

    #[test]
    fn a_limit_above_u32_decodes_and_reads_as_unlimited() {
        let me: MeResponse = serde_json::from_value(serde_json::json!({
            "authenticated": true,
            "plan": "operator",
            "lookups_remaining": 5_000_000_000u64,
            "lookups_limit": 5_000_000_000u64
        }))
        .unwrap();
        assert!(crate::constants::is_unlimited_limit(me.lookups_limit));
        assert_eq!(me.lookups_remaining, 5_000_000_000);
    }

    #[tokio::test]
    async fn read_capped_json_accepts_valid_me_response_at_exact_cap() {
        let body =
            r#"{"authenticated":true,"plan":"Free","lookups_remaining":60,"lookups_limit":60}"#;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let response_bytes = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let _ = socket.write_all(&response_bytes).await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client.get(format!("http://{addr}/")).send().await.unwrap();
        let me: MeResponse = read_capped_json(resp, body.len())
            .await
            .expect("valid JSON at the exact byte cap should succeed");
        assert!(me.authenticated);
        assert_eq!(me.plan, "Free");
        assert_eq!(me.lookups_remaining, 60);
        assert_eq!(me.lookups_limit, 60);
    }

    #[tokio::test]
    async fn read_capped_json_rejects_oversized_content_length() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 999999999\r\n\r\n";
            if socket.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            let _ = done_rx.await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client.get(format!("http://{addr}/")).send().await.unwrap();
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            read_capped_json::<serde_json::Value>(resp, 1024),
        )
        .await
        .expect("read_capped_json should reject oversized Content-Length immediately")
        .expect_err("oversized Content-Length should fail");
        let _ = done_tx.send(());

        assert!(err.contains("exceeded 1024 bytes"), "{err}");
    }

    #[tokio::test]
    async fn read_capped_json_rejects_oversized_chunked_stream() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let head = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n";
            if socket.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            let chunk = format!("400\r\n{}\r\n", "a".repeat(1024));
            while socket.write_all(chunk.as_bytes()).await.is_ok() {}
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client.get(format!("http://{addr}/")).send().await.unwrap();
        let err = tokio::time::timeout(
            Duration::from_secs(5),
            read_capped_json::<serde_json::Value>(resp, 4096),
        )
        .await
        .expect("read_capped_json should abort an oversized chunked stream")
        .expect_err("oversized chunked stream should fail");

        assert!(err.contains("exceeded 4096 bytes"), "{err}");
    }
}
