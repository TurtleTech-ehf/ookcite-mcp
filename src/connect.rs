use std::fmt;

use base64::Engine as _;
use rand::RngCore as _;
use secrecy::ExposeSecret as _;
use secrecy::SecretString;
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::credentials::{CredentialReference, CredentialSink};

#[derive(Clone)]
pub struct ConnectSecrets {
    pub state: String,
    pub verifier: String,
    pub authorization_code: Option<String>,
}

impl fmt::Debug for ConnectSecrets {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ConnectSecrets")
            .field("state", &"[redacted]")
            .field("verifier", &"[redacted]")
            .field(
                "authorization_code",
                &self.authorization_code.as_ref().map(|_| "[redacted]"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pkce {
    pub verifier: String,
    pub challenge: String,
}

impl Pkce {
    pub fn from_verifier(verifier: impl Into<String>) -> Self {
        let verifier = verifier.into();
        Self {
            challenge: base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(Sha256::digest(verifier.as_bytes())),
            verifier,
        }
    }
}

pub fn callback_state_matches(expected: &str, received: &str) -> bool {
    if expected.len() != received.len() {
        return false;
    }
    expected
        .bytes()
        .zip(received.bytes())
        .fold(0_u8, |difference, (left, right)| {
            difference | (left ^ right)
        })
        == 0
}

pub struct LoopbackListener {
    listener: tokio::net::TcpListener,
}

impl LoopbackListener {
    pub async fn bind(port: u16) -> anyhow::Result<Self> {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        Ok(Self { listener })
    }

    pub fn local_addr(&self) -> anyhow::Result<std::net::SocketAddr> {
        Ok(self.listener.local_addr()?)
    }

    pub async fn wait_for_callback(
        &self,
        expected_state: &str,
        timeout: std::time::Duration,
    ) -> Result<String, ConnectError> {
        let (mut stream, peer) = tokio::time::timeout(timeout, self.listener.accept())
            .await
            .map_err(|_| ConnectError::Expired)?
            .map_err(|_| ConnectError::Unavailable)?;
        if !peer.ip().is_loopback() {
            return Err(ConnectError::InvalidResponse);
        }

        use tokio::io::AsyncReadExt as _;
        let mut request = Vec::with_capacity(1024);
        loop {
            let mut chunk = [0_u8; 1024];
            let read = tokio::time::timeout(timeout, stream.read(&mut chunk))
                .await
                .map_err(|_| ConnectError::Expired)?
                .map_err(|_| ConnectError::InvalidResponse)?;
            if read == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..read]);
            if request.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
            if request.len() > 8192 {
                return Err(ConnectError::InvalidResponse);
            }
        }
        let request = std::str::from_utf8(&request).map_err(|_| ConnectError::InvalidResponse)?;
        let first_line = request
            .lines()
            .next()
            .ok_or(ConnectError::InvalidResponse)?;
        let mut parts = first_line.split_whitespace();
        if parts.next() != Some("GET") {
            return Err(ConnectError::InvalidResponse);
        }
        let target = parts.next().ok_or(ConnectError::InvalidResponse)?;
        let url = url::Url::parse(&format!("http://127.0.0.1{target}"))
            .map_err(|_| ConnectError::InvalidResponse)?;
        if url.path() != "/callback" {
            return Err(ConnectError::InvalidResponse);
        }
        let parameter = |name: &str| {
            url.query_pairs()
                .find_map(|(key, value)| (key == name).then(|| value.into_owned()))
        };
        let received_state = parameter("state").ok_or(ConnectError::InvalidState)?;
        if !callback_state_matches(expected_state, &received_state) {
            let _ = write_callback_response(&mut stream, "400 Bad Request", "").await;
            return Err(ConnectError::InvalidState);
        }
        if let Some(error) = parameter("error") {
            let _ = write_callback_response(
                &mut stream,
                "200 OK",
                "Connection declined. Return to terminal.",
            )
            .await;
            return Err(match error.as_str() {
                "access_denied" => ConnectError::Denied,
                "cancelled" => ConnectError::Cancelled,
                _ => ConnectError::InvalidResponse,
            });
        }
        let code = parameter("code").ok_or(ConnectError::InvalidResponse)?;
        write_callback_response(
            &mut stream,
            "200 OK",
            "OokCite connected. Return to your terminal.",
        )
        .await?;
        Ok(code)
    }
}

pub trait BrowserOpener {
    fn open(&self, url: &str) -> anyhow::Result<()>;
}

pub struct SystemBrowser;

impl BrowserOpener for SystemBrowser {
    fn open(&self, url: &str) -> anyhow::Result<()> {
        webbrowser::open(url)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectMode {
    Browser,
    Device,
}

pub fn open_browser_or_device(opener: &impl BrowserOpener, url: &str) -> ConnectMode {
    if opener.open(url).is_ok() {
        ConnectMode::Browser
    } else {
        ConnectMode::Device
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectError {
    InvalidState,
    Expired,
    Denied,
    Cancelled,
    AlreadyConsumed,
    Unavailable,
    InvalidResponse,
}

impl fmt::Display for ConnectError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::InvalidState => "connection state did not match",
            Self::Expired => "connection request expired",
            Self::Denied => "connection request was denied",
            Self::Cancelled => "connection request was cancelled",
            Self::AlreadyConsumed => "connection request was already used",
            Self::Unavailable => "connection service is unavailable",
            Self::InvalidResponse => "connection service returned an invalid response",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for ConnectError {}

#[derive(Debug, Clone, Serialize)]
pub struct StartBrowserRequest<'a> {
    pub journey_id: &'a str,
    pub code_challenge: &'a str,
    pub code_challenge_method: &'static str,
    pub state: &'a str,
    pub callback_port: u16,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartBrowserResponse {
    pub authorization_id: String,
    pub authorization_url: String,
    pub expires_in: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct StartDeviceRequest<'a> {
    pub journey_id: &'a str,
    pub code_challenge: &'a str,
    pub code_challenge_method: &'static str,
    pub state: &'a str,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartDeviceResponse {
    pub device_code: String,
    pub user_code: String,
    pub verification_uri: String,
    pub expires_in: u64,
    pub interval: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DevicePoll {
    Pending,
    AuthorizationCode(String),
}

pub struct ExchangeResult {
    pub credential: SecretString,
    pub installation_receipt: String,
    pub plan: String,
}

impl fmt::Debug for ExchangeResult {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExchangeResult")
            .field("credential", &"[redacted]")
            .field("installation_receipt", &"[redacted]")
            .field("plan", &self.plan)
            .finish()
    }
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Readiness {
    pub authenticated: bool,
    pub plan: String,
    pub lookups_remaining: u64,
    pub lookups_limit: u64,
}

/// The dashboard that issues keys, unless `OOKCITE_DASHBOARD_API` names
/// another one.
pub const DASHBOARD_API: &str = "https://dashboard-api.turtletech.us/api/v1";

/// The dashboard address to use: `configured` when it is set, otherwise
/// [`DASHBOARD_API`].
///
/// Sign-in codes and keys are sent there, so it has to be an `https` address.
/// Plain `http` is accepted for this machine only.
pub fn dashboard_base(configured: Option<&str>) -> Result<String, String> {
    let address = configured.unwrap_or_default().trim().trim_end_matches('/');
    if address.is_empty() {
        return Ok(DASHBOARD_API.into());
    }
    let accepted = url::Url::parse(address).is_ok_and(|url| {
        let private = url.scheme() == "https" || (url.scheme() == "http" && is_this_machine(&url));
        private
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    if !accepted {
        return Err(
            "OOKCITE_DASHBOARD_API has to be an https address without a user name or a query \
             (http is accepted for this machine only)"
                .into(),
        );
    }
    Ok(address.into())
}

fn is_this_machine(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => name == "localhost",
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

/// Client for requests that carry a sign-in code, its verifier or a key. They
/// go to the configured address and to no other: a redirect is not followed.
/// `None` when the TLS setup fails.
fn direct_client() -> Option<reqwest::Client> {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .ok()
}

#[derive(Clone)]
pub struct DashboardClient {
    base_url: String,
    client: Option<reqwest::Client>,
}

impl DashboardClient {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            client: direct_client(),
        }
    }

    fn post(&self, path: &str) -> Result<reqwest::RequestBuilder, ConnectError> {
        let client = self.client.as_ref().ok_or(ConnectError::Unavailable)?;
        Ok(client.post(format!("{}{path}", self.base_url.trim_end_matches('/'))))
    }

    pub async fn start_browser(
        &self,
        request: StartBrowserRequest<'_>,
    ) -> Result<StartBrowserResponse, ConnectError> {
        decode_response(
            self.post("/mcp/ookcite/authorize")?
                .json(&request)
                .send()
                .await
                .map_err(|_| ConnectError::Unavailable)?,
        )
        .await
    }

    pub async fn start_device(
        &self,
        request: StartDeviceRequest<'_>,
    ) -> Result<StartDeviceResponse, ConnectError> {
        decode_response(
            self.post("/mcp/ookcite/device")?
                .json(&request)
                .send()
                .await
                .map_err(|_| ConnectError::Unavailable)?,
        )
        .await
    }

    pub async fn poll_device(
        &self,
        device_code: &str,
        state: &str,
    ) -> Result<DevicePoll, ConnectError> {
        #[derive(Serialize)]
        struct Request<'a> {
            device_code: &'a str,
            state: &'a str,
        }
        #[derive(Deserialize)]
        struct Response {
            status: String,
            code: Option<String>,
        }
        let response: Response = decode_response(
            self.post("/mcp/ookcite/device/poll")?
                .json(&Request { device_code, state })
                .send()
                .await
                .map_err(|_| ConnectError::Unavailable)?,
        )
        .await?;
        match response.status.as_str() {
            "pending" => Ok(DevicePoll::Pending),
            "authorization_code" => response
                .code
                .map(DevicePoll::AuthorizationCode)
                .ok_or(ConnectError::InvalidResponse),
            _ => Err(ConnectError::InvalidResponse),
        }
    }

    pub async fn exchange(
        &self,
        code: &str,
        verifier: &str,
        state: &str,
    ) -> Result<ExchangeResult, ConnectError> {
        #[derive(Serialize)]
        struct Request<'a> {
            code: &'a str,
            verifier: &'a str,
            state: &'a str,
        }
        #[derive(Deserialize)]
        struct Response {
            api_key: String,
            installation_receipt: String,
            plan: String,
        }
        let response: Response = decode_response(
            self.post("/mcp/ookcite/exchange")?
                .json(&Request {
                    code,
                    verifier,
                    state,
                })
                .send()
                .await
                .map_err(|_| ConnectError::Unavailable)?,
        )
        .await?;
        Ok(ExchangeResult {
            credential: SecretString::new(response.api_key),
            installation_receipt: response.installation_receipt,
            plan: response.plan,
        })
    }

    pub async fn redeem_receipt(&self, receipt: &str) -> Result<(), ConnectError> {
        let response = self
            .post("/mcp/ookcite/receipt")?
            .json(&serde_json::json!({ "receipt": receipt }))
            .send()
            .await
            .map_err(|_| ConnectError::Unavailable)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(response_error(response).await)
        }
    }

    pub async fn cancel(&self, authorization_id: &str, state: &str) -> Result<(), ConnectError> {
        let response = self
            .post(&format!(
                "/mcp/ookcite/authorizations/{authorization_id}/cancel"
            ))?
            .json(&serde_json::json!({ "state": state }))
            .send()
            .await
            .map_err(|_| ConnectError::Unavailable)?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(response_error(response).await)
        }
    }
}

pub async fn verify_readiness(
    api_base: &str,
    credential: &SecretString,
) -> Result<Readiness, ConnectError> {
    decode_response(
        direct_client()
            .ok_or(ConnectError::Unavailable)?
            .get(format!("{}/api/v1/me", api_base.trim_end_matches('/')))
            .header("origin", "https://ookcite.turtletech.us")
            .bearer_auth(credential.expose_secret())
            .send()
            .await
            .map_err(|_| ConnectError::Unavailable)?,
    )
    .await
}

pub fn device_poll_delay(interval_seconds: u64) -> std::time::Duration {
    std::time::Duration::from_secs(interval_seconds)
}

pub async fn poll_device_until_authorized(
    client: &DashboardClient,
    started: &StartDeviceResponse,
    state: &str,
) -> Result<String, ConnectError> {
    let deadline = tokio::time::Instant::now()
        .checked_add(std::time::Duration::from_secs(started.expires_in))
        .ok_or(ConnectError::Expired)?;
    loop {
        if tokio::time::Instant::now() >= deadline {
            return Err(ConnectError::Expired);
        }
        match client.poll_device(&started.device_code, state).await? {
            DevicePoll::AuthorizationCode(code) => return Ok(code),
            DevicePoll::Pending => {
                let delay = device_poll_delay(started.interval);
                if tokio::time::Instant::now() + delay >= deadline {
                    return Err(ConnectError::Expired);
                }
                tokio::time::sleep(delay).await;
            }
        }
    }
}

pub fn connection_config_env(
    reference: &CredentialReference,
    journey_id: &str,
) -> Vec<(String, String)> {
    let mut environment = reference.config_env();
    environment.push(("OOKCITE_JOURNEY_ID".into(), journey_id.into()));
    environment
}

pub async fn finalize_installation<S, F>(
    dashboard: &DashboardClient,
    api_base: &str,
    exchange: &ExchangeResult,
    sink: &S,
    configure: F,
) -> anyhow::Result<CredentialReference>
where
    S: CredentialSink + ?Sized,
    F: FnOnce(&CredentialReference) -> anyhow::Result<()>,
{
    let reference = sink.store(&exchange.credential)?;
    let readiness = match verify_readiness(api_base, &exchange.credential).await {
        Ok(readiness) if readiness.authenticated => readiness,
        Ok(_) => {
            let _ = sink.cleanup(&reference);
            anyhow::bail!("connected credential was not accepted")
        }
        Err(_) => {
            let _ = sink.cleanup(&reference);
            anyhow::bail!("connected credential readiness check failed")
        }
    };
    let _ = readiness;
    if let Err(error) = configure(&reference) {
        let _ = sink.cleanup(&reference);
        anyhow::bail!("client configuration failed: {error}")
    }
    dashboard
        .redeem_receipt(&exchange.installation_receipt)
        .await
        .map_err(|_| anyhow::anyhow!("credential installation receipt could not be recorded"))?;
    Ok(reference)
}

pub fn generate_pkce() -> Pkce {
    Pkce::from_verifier(random_token())
}

pub fn random_token() -> String {
    let mut bytes = [0_u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub fn random_journey_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Largest 2xx JSON response body read from the connect dashboard or `/me` (1 MiB).
const CONNECT_BODY_LIMIT: usize = 1024 * 1024;
/// Largest non-2xx error body parsed for a structured connect error code (64 KiB).
const CONNECT_ERROR_BODY_LIMIT: usize = 64 * 1024;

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
async fn read_capped_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<T, ConnectError> {
    let declared_length = declared_content_length(&response);
    if declared_length.is_some_and(|len| u64::try_from(max_bytes).is_ok_and(|limit| len > limit)) {
        return Err(ConnectError::InvalidResponse);
    }
    let initial_capacity = declared_length
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(max_bytes).min(64 * 1024));
    let mut buf = Vec::with_capacity(initial_capacity);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| ConnectError::InvalidResponse)?
    {
        if buf
            .len()
            .checked_add(chunk.len())
            .is_none_or(|next_len| next_len > max_bytes)
        {
            return Err(ConnectError::InvalidResponse);
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf).map_err(|_| ConnectError::InvalidResponse)
}

async fn decode_response<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, ConnectError> {
    if !response.status().is_success() {
        return Err(response_error(response).await);
    }
    read_capped_json(response, CONNECT_BODY_LIMIT).await
}

async fn response_error(response: reqwest::Response) -> ConnectError {
    #[derive(Deserialize)]
    struct ErrorBody {
        error: Option<String>,
    }
    let status = response.status();
    let code = read_capped_json::<ErrorBody>(response, CONNECT_ERROR_BODY_LIMIT)
        .await
        .ok()
        .and_then(|body| body.error);
    match code.as_deref() {
        Some("invalid_state") => ConnectError::InvalidState,
        Some("expired") => ConnectError::Expired,
        Some("access_denied") => ConnectError::Denied,
        Some("cancelled") => ConnectError::Cancelled,
        Some("already_consumed") => ConnectError::AlreadyConsumed,
        _ if status == reqwest::StatusCode::GONE => ConnectError::Expired,
        _ if status == reqwest::StatusCode::FORBIDDEN => ConnectError::Denied,
        _ if status == reqwest::StatusCode::CONFLICT => ConnectError::AlreadyConsumed,
        _ => ConnectError::Unavailable,
    }
}

async fn write_callback_response(
    stream: &mut tokio::net::TcpStream,
    status: &str,
    body: &str,
) -> Result<(), ConnectError> {
    use tokio::io::AsyncWriteExt as _;
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .await
        .map_err(|_| ConnectError::Unavailable)
}

pub fn redact_diagnostic(message: &str, secrets: &ConnectSecrets) -> String {
    let mut redacted = message.to_string();
    for secret in [
        Some(secrets.state.as_str()),
        Some(secrets.verifier.as_str()),
        secrets.authorization_code.as_deref(),
    ]
    .into_iter()
    .flatten()
    {
        redacted = redacted.replace(secret, "[redacted]");
    }
    redacted
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::*;

    #[tokio::test]
    async fn read_capped_json_accepts_valid_json_at_exact_cap() {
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
        let readiness: Readiness = read_capped_json(resp, body.len())
            .await
            .expect("valid JSON at the exact byte cap should succeed");
        assert!(readiness.authenticated);
        assert_eq!(readiness.plan, "Free");
        assert_eq!(readiness.lookups_remaining, 60);
        assert_eq!(readiness.lookups_limit, 60);
    }

    #[tokio::test]
    async fn read_capped_json_rejects_oversized_content_length_without_reading_body() {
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
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            read_capped_json::<serde_json::Value>(resp, 1024),
        )
        .await
        .expect("read_capped_json should reject oversized Content-Length immediately");
        let _ = done_tx.send(());

        assert_eq!(result, Err(ConnectError::InvalidResponse));
    }

    #[tokio::test]
    async fn read_capped_json_rejects_oversized_chunked_stream_without_oom() {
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
        let result = tokio::time::timeout(
            Duration::from_secs(5),
            read_capped_json::<serde_json::Value>(resp, 4096),
        )
        .await
        .expect("read_capped_json should abort an oversized chunked stream");

        assert_eq!(result, Err(ConnectError::InvalidResponse));
    }

    #[tokio::test]
    async fn response_error_falls_back_to_status_when_error_body_exceeds_cap() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await;
            let head = "HTTP/1.1 403 Forbidden\r\ncontent-type: application/json\r\ntransfer-encoding: chunked\r\n\r\n";
            if socket.write_all(head.as_bytes()).await.is_err() {
                return;
            }
            let chunk = format!("400\r\n{}\r\n", "x".repeat(1024));
            while socket.write_all(chunk.as_bytes()).await.is_ok() {}
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let resp = client.get(format!("http://{addr}/")).send().await.unwrap();
        let error = tokio::time::timeout(Duration::from_secs(5), response_error(resp))
            .await
            .expect("response_error should abort an oversized error stream");

        assert_eq!(error, ConnectError::Denied);
    }
}
