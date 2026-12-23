//! Stateless Streamable HTTP for remote clients.
//!
//! The current protocol revision is `2026-07-28`. That revision carries the
//! version on each request and has no initialize handshake. A client that
//! still opens with initialize is answered by the SDK, from `2024-11-05`
//! through `2025-11-25`. One POST per call, JSON in and JSON out, no session.
//! The legacy HTTP+SSE transport is not served. The hosted endpoint requires
//! a short-lived sign-in token. An API key is only for a copy you run yourself.

use std::future::{Future, IntoFuture};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::Router;
use http_body_util::{BodyExt, Limited};
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio_util::sync::CancellationToken;

use crate::inbound_auth::{oauth_bearer, Gate, GateDeny, HttpAuthMode};
use crate::oidc_resource::{OidcPolicy, OidcVerifier};
use crate::overrides::{OverrideStore, Transport};
use crate::server::Server;

type McpService = StreamableHttpService<Server, LocalSessionManager>;

/// How long calls that are under way may go on after the signal to stop.
/// Container engines kill a program ten seconds after it.
const STOP_GRACE: Duration = Duration::from_secs(8);

#[derive(Clone)]
struct OauthState {
    policy: OidcPolicy,
    verifier: Option<Arc<OidcVerifier>>,
}

#[derive(Clone)]
struct App {
    gate: Gate,
    service: McpService,
    oauth: Option<OauthState>,
}

impl App {
    fn new(
        gate: Gate,
        cancel: CancellationToken,
        oauth: Option<OauthState>,
    ) -> Result<Self, reqwest::Error> {
        // Decided once per process: a signed-in server may serve many users
        // and must not share a per-collection override file between them.
        let overrides = OverrideStore::for_transport(Transport::Http(gate.auth));
        // Bearer and OAuth both front many accounts, so no request here may
        // borrow the process key.
        let shared = matches!(gate.auth, HttpAuthMode::Bearer | HttpAuthMode::Oauth);
        let server = Server::try_new()?
            .with_overrides(overrides)
            .with_shared_http(shared);
        Ok(Self::with_server(server, gate, cancel, oauth))
    }

    fn with_server(
        server: Server,
        gate: Gate,
        cancel: CancellationToken,
        oauth: Option<OauthState>,
    ) -> Self {
        // The SDK's default host list is loopback only. The gate already
        // decided which public names are this server, and the tool call
        // has to use that same list or a listed name stops at the
        // streamable layer.
        let config = StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_sse_keep_alive(None)
            .with_allowed_hosts(gate.hosts.clone())
            .with_cancellation_token(cancel);
        let service: McpService = StreamableHttpService::new(
            move || Ok(server.clone()),
            Arc::new(LocalSessionManager::default()),
            config,
        );
        Self {
            gate,
            service,
            oauth,
        }
    }

    fn router(self) -> Router {
        Router::new()
            .route("/healthz", get(healthz))
            .fallback(dispatch)
            .with_state(self)
    }
}

/// The request with its body in memory, or `None` when the body is larger
/// than [`crate::constants::HTTP_BODY_LIMIT`].
async fn read_body(req: Request) -> Option<Request> {
    let limit = crate::constants::HTTP_BODY_LIMIT;
    let advertised = req
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok());
    if advertised.is_some_and(|len| len > limit) {
        return None;
    }
    let (parts, body) = req.into_parts();
    let body = Limited::new(body, limit).collect().await.ok()?.to_bytes();
    Some(Request::from_parts(parts, axum::body::Body::from(body)))
}

fn payload_too_large() -> axum::response::Response {
    (
        axum::http::StatusCode::PAYLOAD_TOO_LARGE,
        format!(
            "request body exceeds the limit of {} bytes",
            crate::constants::HTTP_BODY_LIMIT
        ),
    )
        .into_response()
}

async fn healthz() -> impl IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )],
        r#"{"status":"ok","transport":"streamable-http","stateful":false}"#,
    )
}

async fn dispatch(State(app): State<App>, mut req: Request) -> axum::response::Response {
    // `uri()` and `headers_mut()` borrow the same request.
    let path = req.uri().path().trim_end_matches('/').to_owned();
    if req.headers().get(axum::http::header::HOST).is_none() {
        if let Some(authority) = req.uri().authority() {
            if let Ok(value) = axum::http::HeaderValue::from_str(authority.as_str()) {
                req.headers_mut().insert(axum::http::header::HOST, value);
            }
        }
    }
    if is_metadata_path(&path) {
        return metadata_response(&app, req.method(), req.headers());
    }
    let wanted = app.gate.path.trim_end_matches('/');
    if path != wanted {
        return (
            axum::http::StatusCode::NOT_FOUND,
            "MCP endpoint is the configured path, default /mcp",
        )
            .into_response();
    }
    if req.method() != axum::http::Method::POST {
        return (
            axum::http::StatusCode::METHOD_NOT_ALLOWED,
            [(axum::http::header::ALLOW, "POST")],
            "Streamable HTTP in stateless mode accepts POST",
        )
            .into_response();
    }
    if app.gate.auth == HttpAuthMode::Oauth {
        if let Err(deny) = host_and_origin(&app, req.headers()) {
            return deny_response(&app, deny);
        }
        let Some(token) = oauth_bearer(req.headers()) else {
            return deny_response(&app, GateDeny::Unauthorized);
        };
        let accepted = match app.oauth.as_ref().and_then(|state| state.verifier.as_ref()) {
            Some(verifier) => verifier.verify(&token).await.is_ok(),
            None => false,
        };
        if !accepted {
            return deny_response(&app, GateDeny::Unauthorized);
        }
    } else if let Err(deny) = app.gate.decide(req.headers()) {
        return deny_response(&app, deny);
    }
    // Memory for a body is spent only on a caller that passed the checks.
    let Some(req) = read_body(req).await else {
        return payload_too_large();
    };
    let (parts, body) = app.service.handle(req).await.into_parts();
    axum::response::Response::from_parts(parts, axum::body::Body::new(body))
}

fn is_metadata_path(path: &str) -> bool {
    path == "/.well-known/oauth-protected-resource"
        || path.starts_with("/.well-known/oauth-protected-resource/")
}

fn metadata_response(
    app: &App,
    method: &axum::http::Method,
    headers: &axum::http::HeaderMap,
) -> axum::response::Response {
    if method != axum::http::Method::GET {
        return (
            axum::http::StatusCode::METHOD_NOT_ALLOWED,
            [(axum::http::header::ALLOW, "GET")],
        )
            .into_response();
    }
    if let Err(deny) = host_and_origin(app, headers) {
        return deny_response(app, deny);
    }
    let Some(policy) = app.oauth.as_ref().map(|state| &state.policy) else {
        return axum::http::StatusCode::NOT_FOUND.into_response();
    };
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )],
        policy.metadata().to_string(),
    )
        .into_response()
}

fn host_and_origin(app: &App, headers: &axum::http::HeaderMap) -> Result<(), GateDeny> {
    let mut open = app.gate.clone();
    open.auth = HttpAuthMode::None;
    open.decide(headers)
}

fn deny_response(app: &App, deny: GateDeny) -> axum::response::Response {
    let (status, body, challenge) = match deny {
        GateDeny::Unauthorized => (
            axum::http::StatusCode::UNAUTHORIZED,
            if app.gate.auth == HttpAuthMode::Oauth {
                "Sign in is required"
            } else {
                "Authorization: Bearer with an API key is required"
            },
            true,
        ),
        GateDeny::ForbiddenHost => (
            axum::http::StatusCode::FORBIDDEN,
            "Host is not in OOKCITE_MCP_ALLOWED_HOSTS",
            false,
        ),
        GateDeny::ForbiddenOrigin => (
            axum::http::StatusCode::FORBIDDEN,
            "Origin is not in OOKCITE_MCP_ALLOWED_ORIGINS",
            false,
        ),
    };
    let mut response = axum::response::Response::builder().status(status);
    if challenge {
        let value = app
            .oauth
            .as_ref()
            .map(|state| state.policy.challenge())
            .unwrap_or_else(|| "Bearer realm=\"ookcite\"".into());
        response = response.header(axum::http::header::WWW_AUTHENTICATE, value);
    }
    response
        .header(
            axum::http::header::CONTENT_TYPE,
            "text/plain; charset=utf-8",
        )
        .body(axum::body::Body::from(body))
        .unwrap_or_else(|_| axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

pub async fn serve(bind: &str) -> anyhow::Result<()> {
    let gate = Gate::from_env().map_err(|err| anyhow::anyhow!(err))?;
    let oauth = match gate.auth {
        HttpAuthMode::Oauth => {
            let verifier = Arc::new(OidcVerifier::from_env().map_err(|err| anyhow::anyhow!(err))?);
            if !verifier.policy().resource_is_address() {
                eprintln!(
                    "ookcite-mcp: set OOKCITE_MCP_RESOURCE to the public https address of this \
                     endpoint. The audience is not an address, so a client cannot look up where \
                     to sign in."
                );
            }
            Some(OauthState {
                policy: verifier.policy().clone(),
                verifier: Some(verifier),
            })
        }
        _ => None,
    };
    let stop = stop_signal()?;
    let cut = CancellationToken::new();
    let app = App::new(gate.clone(), cut.clone(), oauth)?;
    let listener = tokio::net::TcpListener::bind(bind).await?;
    let addr = listener.local_addr()?;
    eprintln!(
        "ookcite-mcp: streamable http http://{addr}{} auth={}",
        gate.path,
        match gate.auth {
            HttpAuthMode::Bearer => "bearer",
            HttpAuthMode::None => "none",
            HttpAuthMode::Oauth => "oauth",
        }
    );
    run(listener, app, cut, stop, STOP_GRACE).await?;
    Ok(())
}

/// Ends with the first signal to stop: SIGTERM, which service managers and
/// container engines send, or SIGINT from Ctrl-C.
///
/// Both are registered by this call, so one that arrives while the server
/// starts counts as well.
#[cfg(unix)]
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    use tokio::signal::unix::{signal, SignalKind};
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    Ok(async move {
        tokio::select! {
            _ = terminate.recv() => {}
            _ = interrupt.recv() => {}
        }
    })
}

/// Ends with Ctrl-C.
#[cfg(not(unix))]
fn stop_signal() -> std::io::Result<impl Future<Output = ()>> {
    Ok(async {
        if tokio::signal::ctrl_c().await.is_err() {
            // A signal that cannot be waited for must not end the server.
            std::future::pending::<()>().await;
        }
    })
}

/// Serves until `stop` ends. From then on no connection is accepted, and the
/// calls that are under way have `grace` to finish before `cut` ends them.
async fn run(
    listener: tokio::net::TcpListener,
    app: App,
    cut: CancellationToken,
    stop: impl Future<Output = ()>,
    grace: Duration,
) -> std::io::Result<()> {
    let stopping = CancellationToken::new();
    let server = axum::serve(listener, app.router())
        .with_graceful_shutdown(stopping.clone().cancelled_owned())
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        ended = &mut server => return ended,
        () = stop => stopping.cancel(),
    }
    if let Ok(ended) = tokio::time::timeout(grace, &mut server).await {
        return ended;
    }
    eprintln!("ookcite-mcp: stopped while calls were still under way");
    cut.cancel();
    // The clients of these calls still have to be told.
    let _ = tokio::time::timeout(Duration::from_secs(1), server).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use super::*;
    use crate::inbound_auth::HttpAuthMode;
    use crate::oidc_resource::OidcPolicy;

    const INIT_BODY: &str = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#;

    fn test_gate(auth: HttpAuthMode) -> Gate {
        Gate {
            auth,
            origins: vec!["https://chat.example".into()],
            hosts: Gate::loopback_hosts(),
            path: "/mcp".into(),
        }
    }

    async fn spawn(auth: HttpAuthMode) -> (String, CancellationToken) {
        let cancel = CancellationToken::new();
        let oauth = (auth == HttpAuthMode::Oauth).then(|| OauthState {
            policy: OidcPolicy {
                issuer: "https://id.example".into(),
                audience: "https://api.example".into(),
                extra: Vec::new(),
                scope: "openid".into(),
                resource: "https://api.example".into(),
            },
            verifier: None,
        });
        let app = App::new(test_gate(auth), cancel.clone(), oauth).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let shutdown = cancel.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app.router())
                .with_graceful_shutdown(async move { shutdown.cancelled().await })
                .await;
        });
        for _ in 0..50 {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        (format!("http://{addr}/mcp"), cancel)
    }

    fn client() -> reqwest::Client {
        reqwest::Client::new()
    }

    /// A running server and one call to it that waits for the API behind it.
    struct UnderWay {
        addr: SocketAddr,
        stop: CancellationToken,
        served: tokio::task::JoinHandle<std::io::Result<()>>,
        /// Status and body of the answer.
        call: tokio::task::JoinHandle<reqwest::Result<(u16, String)>>,
        _api: wiremock::MockServer,
    }

    /// `delay` is how long the API takes for its list of styles.
    async fn call_under_way(delay: Duration, grace: Duration) -> UnderWay {
        let api = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(
                wiremock::ResponseTemplate::new(200)
                    .set_delay(delay)
                    .set_body_json(serde_json::json!([
                        {"id": "ieee", "title": "IEEE", "category": "Numeric"}
                    ])),
            )
            .mount(&api)
            .await;
        let cut = CancellationToken::new();
        let app = App::with_server(
            Server::new_with_base(api.uri()),
            test_gate(HttpAuthMode::None),
            cut.clone(),
            None,
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        let served = tokio::spawn(run(
            listener,
            app,
            cut,
            stop.clone().cancelled_owned(),
            grace,
        ));
        let call = tokio::spawn(async move {
            let response = client()
                .post(format!("http://{addr}/mcp"))
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-06-18")
                .json(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {"name": "list_styles", "arguments": {}},
                }))
                .send()
                .await?;
            Ok((response.status().as_u16(), response.text().await?))
        });
        while api.received_requests().await.unwrap().is_empty() {
            assert!(!call.is_finished(), "the call never reached the API");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        UnderWay {
            addr,
            stop,
            served,
            call,
            _api: api,
        }
    }

    #[tokio::test]
    async fn a_call_under_way_at_the_stop_gets_its_answer() {
        let run = call_under_way(Duration::from_secs(1), Duration::from_secs(20)).await;
        run.stop.cancel();
        while tokio::net::TcpStream::connect(run.addr).await.is_ok() {
            assert!(
                !run.call.is_finished(),
                "connections are accepted after the stop"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let (status, body) = run.call.await.unwrap().unwrap();
        assert_eq!(status, 200, "{body}");
        assert!(body.contains("ID: ieee"), "{body}");
        tokio::time::timeout(Duration::from_secs(5), run.served)
            .await
            .expect("the server goes on without a call")
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn a_call_that_outlasts_the_grace_does_not_keep_the_server() {
        let run = call_under_way(Duration::from_secs(60), Duration::from_millis(100)).await;
        run.stop.cancel();
        tokio::time::timeout(Duration::from_secs(3), run.served)
            .await
            .expect("the server waits for the call")
            .unwrap()
            .unwrap();
        let (status, body) = run.call.await.unwrap().unwrap();
        assert_eq!(status, 500, "{body}");
    }

    #[tokio::test]
    async fn an_idle_connection_does_not_delay_the_stop() {
        let stop = CancellationToken::new();
        let cut = CancellationToken::new();
        let app = App::new(test_gate(HttpAuthMode::None), cut.clone(), None).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let served = tokio::spawn(run(
            listener,
            app,
            cut,
            stop.clone().cancelled_owned(),
            Duration::from_secs(20),
        ));
        let client = client();
        let health = client
            .get(format!("http://{addr}/healthz"))
            .send()
            .await
            .unwrap();
        assert_eq!(health.status(), 200);
        health.bytes().await.unwrap();
        stop.cancel();
        tokio::time::timeout(Duration::from_secs(5), served)
            .await
            .expect("the server waits for the idle connection")
            .unwrap()
            .unwrap();
        drop(client);
    }

    #[tokio::test]
    async fn a_request_body_over_the_limit_is_refused() {
        let (url, cancel) = spawn(HttpAuthMode::Bearer).await;
        let body = vec![b'a'; crate::constants::HTTP_BODY_LIMIT + 1];
        let response = client()
            .post(&url)
            .header("content-type", "application/json")
            .header("authorization", "Bearer ookc_test")
            .body(body)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 413);
        let text = response.text().await.unwrap();
        assert!(
            text.contains(&crate::constants::HTTP_BODY_LIMIT.to_string()),
            "{text}"
        );
        cancel.cancel();
    }

    #[tokio::test]
    async fn a_missing_key_is_refused_before_the_body_is_read() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (addr, cancel) = spawn_gate(test_gate(HttpAuthMode::Bearer)).await;
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        // The announced body never follows, so only a server that does not
        // wait for it can answer.
        stream
            .write_all(
                b"POST /mcp HTTP/1.1\r\nHost: localhost\r\ncontent-type: application/json\r\ncontent-length: 1000000\r\n\r\n",
            )
            .await
            .unwrap();
        let mut status = [0_u8; 12];
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stream.read_exact(&mut status),
        )
        .await
        .expect("the server waited for the body")
        .unwrap();
        assert_eq!(&status, b"HTTP/1.1 401");
        cancel.cancel();
    }

    #[tokio::test]
    async fn bearer_mode_rejects_a_missing_key() {
        let (url, cancel) = spawn(HttpAuthMode::Bearer).await;
        let response = client().post(&url).body(INIT_BODY).send().await.unwrap();
        assert_eq!(response.status(), 401);
        assert!(response
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .is_some());
        cancel.cancel();
    }

    #[tokio::test]
    async fn stateless_initialize_returns_json() {
        let (url, cancel) = spawn(HttpAuthMode::Bearer).await;
        let response = client()
            .post(&url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-protocol-version", "2025-03-26")
            .header("authorization", "Bearer ookc_test")
            .body(INIT_BODY)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let body = response.text().await.unwrap();
        assert_eq!(status, 200, "{body}");
        assert!(
            content_type.contains("application/json"),
            "content-type {content_type}, body {body}"
        );
        assert!(body.contains("\"result\""), "{body}");
        assert!(
            body.contains("\"protocolVersion\":\"2025-03-26\"")
                || body.contains("\"protocolVersion\": \"2025-03-26\""),
            "a legacy initialize is echoed, not replaced: {body}"
        );
        cancel.cancel();
    }

    /// An older client names its version in the header only. The current
    /// revision has no handshake and repeats the version in every request.
    #[tokio::test]
    async fn older_and_current_clients_list_the_tools_without_a_session() {
        let (url, cancel) = spawn(HttpAuthMode::Bearer).await;
        for (version, params, hinted) in [
            ("2025-06-18", serde_json::json!({}), false),
            (
                "2026-07-28",
                serde_json::json!({"_meta": {
                    "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                    "io.modelcontextprotocol/clientCapabilities": {},
                }}),
                true,
            ),
        ] {
            let response = client()
                .post(&url)
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", version)
                .header("mcp-method", "tools/list")
                .header("authorization", "Bearer ookc_test")
                .json(&serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/list",
                    "params": params,
                }))
                .send()
                .await
                .unwrap();
            let status = response.status();
            let body: serde_json::Value = response.json().await.unwrap();
            assert_eq!(status, 200, "{version}: {body}");
            let result = &body["result"];
            assert!(
                result["tools"]
                    .as_array()
                    .is_some_and(|tools| tools.iter().any(|tool| tool["name"] == "validate_doi")),
                "{version}: {body}"
            );
            // Cache hints belong to the current revision only.
            assert_eq!(result.get("ttlMs").is_some(), hinted, "{version}");
            assert_eq!(result.get("cacheScope").is_some(), hinted, "{version}");
        }
        cancel.cancel();
    }

    #[tokio::test]
    async fn a_listed_public_host_reaches_initialize() {
        let mut hosts = Gate::loopback_hosts();
        hosts.push("ookcite-api.example".into());
        let (addr, cancel) = spawn_gate(Gate {
            auth: HttpAuthMode::Bearer,
            origins: Vec::new(),
            hosts,
            path: "/mcp".into(),
        })
        .await;
        let listed = raw_post(addr, "ookcite-api.example", INIT_BODY).await;
        assert!(
            listed.starts_with("HTTP/1.1 200"),
            "public host was refused: {listed}"
        );
        assert!(
            listed.contains("protocolVersion") || listed.contains("\"result\""),
            "{listed}"
        );
        let other = raw_post(addr, "evil.example", INIT_BODY).await;
        assert!(
            other.starts_with("HTTP/1.1 403"),
            "unlisted host was accepted: {other}"
        );
        assert!(
            other.contains("Host is not in OOKCITE_MCP_ALLOWED_HOSTS"),
            "{other}"
        );
        cancel.cancel();
    }

    async fn spawn_gate(gate: Gate) -> (std::net::SocketAddr, CancellationToken) {
        let cancel = CancellationToken::new();
        let app = App::new(gate, cancel.clone(), None).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let shutdown = cancel.clone();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app.router())
                .with_graceful_shutdown(async move { shutdown.cancelled().await })
                .await;
        });
        for _ in 0..50 {
            if tokio::net::TcpStream::connect(addr).await.is_ok() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        (addr, cancel)
    }

    async fn raw_post(addr: std::net::SocketAddr, host: &str, body: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {host}\r\ncontent-type: application/json\r\naccept: application/json, text/event-stream\r\nmcp-protocol-version: 2025-03-26\r\nauthorization: Bearer ookc_test\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut buf = Vec::new();
        stream.read_to_end(&mut buf).await.unwrap();
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[tokio::test]
    async fn listed_origin_passes_and_other_origins_do_not() {
        let (url, cancel) = spawn(HttpAuthMode::None).await;
        let blocked = client()
            .post(&url)
            .header("origin", "https://evil.example")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(INIT_BODY)
            .send()
            .await
            .unwrap();
        assert_eq!(blocked.status(), 403);

        let allowed = client()
            .post(&url)
            .header("origin", "https://chat.example")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .body(INIT_BODY)
            .send()
            .await
            .unwrap();
        assert_eq!(allowed.status(), 200);
        cancel.cancel();
    }

    #[tokio::test]
    async fn get_is_not_the_legacy_sse_transport() {
        let (url, cancel) = spawn(HttpAuthMode::None).await;
        let response = client().get(&url).send().await.unwrap();
        assert_eq!(response.status(), 405);
        cancel.cancel();
    }

    #[tokio::test]
    async fn oauth_rejects_a_missing_token_and_an_api_key() {
        let (url, cancel) = spawn(HttpAuthMode::Oauth).await;
        let missing = client().post(&url).body(INIT_BODY).send().await.unwrap();
        assert_eq!(missing.status(), 401);
        let challenge = missing
            .headers()
            .get(reqwest::header::WWW_AUTHENTICATE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        assert!(challenge.contains("resource_metadata="), "{challenge}");

        let pasted = client()
            .post(&url)
            .header("authorization", "Bearer ookc_live")
            .body(INIT_BODY)
            .send()
            .await
            .unwrap();
        assert_eq!(pasted.status(), 401);

        let base = url.trim_end_matches("/mcp");
        let metadata = client()
            .get(format!("{base}/.well-known/oauth-protected-resource"))
            .send()
            .await
            .unwrap();
        assert_eq!(metadata.status(), 200);
        let body = metadata.text().await.unwrap();
        assert!(body.contains("authorization_servers"), "{body}");
        cancel.cancel();
    }
}
