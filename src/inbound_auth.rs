//! Credential for one OokCite API call.
//!
//! Stdio reads `OOKCITE_API_KEY` from the process. Streamable HTTP sets a
//! task-local for the request and does not fall through to that variable, so a
//! key loaded on the server cannot authenticate someone else's request.

use std::future::Future;

use reqwest::header::{HeaderMap, HeaderValue, AUTHORIZATION};
use sha2::{Digest, Sha256};

tokio::task_local! {
    static HTTP_BEARER: Option<String>;
}

pub fn process_api_key() -> Option<String> {
    std::env::var("OOKCITE_API_KEY")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

pub fn in_http_scope() -> bool {
    HTTP_BEARER.try_with(|_| ()).is_ok()
}

pub fn has_api_key() -> bool {
    api_key().is_some()
}

/// Scope key isolating the process-local DOI cache per caller credential.
///
/// - Stdio (`!in_http_scope()`): single-user process scope `"stdio"`.
/// - Authenticated HTTP (`in_http_scope()` with a bearer/API key): salted
///   SHA-256 fingerprint of the credential so each caller reuses only its own
///   warm entries without storing raw secrets as map keys.
/// - Unauthenticated HTTP (`in_http_scope()` with no key): `None`, keeping
///   anonymous requests uncached so callers cannot observe one another.
pub fn cache_scope_key() -> Option<String> {
    if !in_http_scope() {
        return Some("stdio".to_string());
    }
    let key = api_key()?;
    let mut hasher = Sha256::new();
    hasher.update(b"ookcite-mcp-doi-cache-v1:");
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(5 + digest.len() * 2);
    hex.push_str("http:");
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    Some(hex)
}

/// Key for the OokCite API on this task. Inside an HTTP request the value is
/// only the inbound credential, including "absent".
pub fn api_key() -> Option<String> {
    match HTTP_BEARER.try_with(|key| key.clone()) {
        Ok(key) => key.filter(|value| !value.is_empty()),
        Err(_) => process_api_key(),
    }
}

pub async fn with_http_bearer<T>(key: Option<String>, fut: impl Future<Output = T>) -> T {
    HTTP_BEARER.scope(key, fut).await
}

/// Only a local, explicitly opted-in installation can supply this binding.
/// HTTP workers and administrative commands never initialize it.
static DEVICE_JOURNEY: std::sync::OnceLock<uuid::Uuid> = std::sync::OnceLock::new();

fn installation_id(raw: &str) -> Option<uuid::Uuid> {
    let id = uuid::Uuid::parse_str(raw).ok()?;
    (id.get_version_num() == 4
        && id.get_variant() == uuid::Variant::RFC4122
        && id.to_string() == raw)
        .then_some(id)
}

pub fn enable_device_measurement() {
    if let Some(id) = std::env::var("OOKCITE_JOURNEY_ID")
        .ok()
        .as_deref()
        .and_then(installation_id)
    {
        let _ = DEVICE_JOURNEY.set(id);
    }
}

pub fn apply_api_bearer(
    builder: reqwest::RequestBuilder,
    base: &str,
    endpoint: ookcite_mcp::endpoints::Endpoint,
) -> reqwest::RequestBuilder {
    let journey = DEVICE_JOURNEY
        .get()
        .copied()
        .filter(|_| measures_lookup(base, endpoint));
    authorize(builder, api_key(), journey)
}

fn measures_lookup(base: &str, endpoint: ookcite_mcp::endpoints::Endpoint) -> bool {
    use ookcite_mcp::endpoints::{LOOKUP_DOI, LOOKUP_ISBN, RESOLVE, REVERSE};
    !in_http_scope()
        && base == crate::constants::API
        && endpoint.method == "POST"
        && [LOOKUP_DOI, LOOKUP_ISBN, RESOLVE, REVERSE]
            .iter()
            .any(|allowed| allowed.path == endpoint.path)
}

pub fn apply_bearer(builder: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
    authorize(builder, api_key(), None)
}

fn authorize(
    builder: reqwest::RequestBuilder,
    key: Option<String>,
    journey: Option<uuid::Uuid>,
) -> reqwest::RequestBuilder {
    let Some(key) = key.filter(|key| !key.trim().is_empty()) else {
        return builder;
    };
    let Ok(mut value) = format!("Bearer {key}").parse::<HeaderValue>() else {
        return builder;
    };
    value.set_sensitive(true);
    let request = builder.header(AUTHORIZATION, value);
    let Some(journey) = journey else {
        return request;
    };
    let mut id = journey
        .to_string()
        .parse::<HeaderValue>()
        .expect("canonical UUID");
    id.set_sensitive(true);
    request
        .header("x-ookcite-client", "mcp")
        .header("x-ookcite-journey", id)
}

pub fn auth_required_text() -> &'static str {
    if in_http_scope() {
        if std::env::var("OOKCITE_MCP_HTTP_AUTH")
            .ok()
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("oauth"))
        {
            "Sign in is required."
        } else {
            "Authentication required. Send Authorization: Bearer with an OokCite API key."
        }
    } else {
        "Authentication required. Set OOKCITE_API_KEY."
    }
}

/// An API key is short. A sign-in access token is a JWT and is longer
/// than 512 characters, so the bearer cap has to admit one header line
/// without treating the token as an API key.
const BEARER_MAX_LEN: usize = 8192;

/// Printable ASCII token, no whitespace, short enough for one header.
pub fn sanitize_api_key(raw: &str) -> Option<String> {
    let key = raw.trim();
    if key.is_empty() || key.len() > BEARER_MAX_LEN {
        return None;
    }
    if key
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || !c.is_ascii())
    {
        return None;
    }
    HeaderValue::from_str(&format!("Bearer {key}")).ok()?;
    Some(key.to_string())
}

/// `Authorization: Bearer` for OAuth mode. An API key, including `Ookc_` /
/// `OOKC_`, and `X-Api-Key` are not a sign-in token. The value still has to
/// be a three-segment JWT; signature, issuer, audience, and expiry are
/// checked separately and fail closed when no verifier is configured.
pub fn oauth_bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(AUTHORIZATION)?;
    let text = value.to_str().ok()?.trim();
    let rest = text
        .strip_prefix("Bearer ")
        .or_else(|| text.strip_prefix("bearer "))?;
    let token = sanitize_api_key(rest)?;
    if token.to_ascii_lowercase().starts_with("ookc_") {
        return None;
    }
    if token.chars().filter(|ch| *ch == '.').count() != 2 {
        return None;
    }
    Some(token)
}

/// `Authorization: Bearer` or `X-Api-Key`. Other schemes are not a key.
pub fn inbound_api_key(headers: &HeaderMap) -> Option<String> {
    if let Some(value) = headers.get(AUTHORIZATION) {
        let text = value.to_str().ok()?.trim();
        let rest = text
            .strip_prefix("Bearer ")
            .or_else(|| text.strip_prefix("bearer "))?;
        return sanitize_api_key(rest);
    }
    if let Some(value) = headers.get("x-api-key") {
        return sanitize_api_key(value.to_str().ok()?);
    }
    None
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpAuthMode {
    /// A local copy may allow requests with no credential.
    None,
    /// A local copy may require an API key. The hosted endpoint does not.
    Bearer,
    /// Hosted endpoint: a short-lived sign-in token, not an API key.
    Oauth,
}

pub fn parse_auth_mode(raw: &str) -> Result<HttpAuthMode, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "bearer" | "api-key" | "apikey" => Ok(HttpAuthMode::Bearer),
        "none" | "anonymous" => Ok(HttpAuthMode::None),
        "oauth" => Ok(HttpAuthMode::Oauth),
        other => Err(format!(
            "OOKCITE_MCP_HTTP_AUTH must be oauth, bearer, or none, got {other}"
        )),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateDeny {
    Unauthorized,
    ForbiddenHost,
    ForbiddenOrigin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Gate {
    pub auth: HttpAuthMode,
    pub origins: Vec<String>,
    pub hosts: Vec<String>,
    pub path: String,
}

impl Gate {
    pub fn loopback_hosts() -> Vec<String> {
        ["localhost", "127.0.0.1", "::1"]
            .into_iter()
            .map(str::to_string)
            .collect()
    }

    pub fn from_env() -> Result<Self, String> {
        let auth = parse_auth_mode(
            &std::env::var("OOKCITE_MCP_HTTP_AUTH").unwrap_or_else(|_| "bearer".into()),
        )?;
        let mut hosts = Self::loopback_hosts();
        if let Ok(extra) = std::env::var("OOKCITE_MCP_ALLOWED_HOSTS") {
            hosts.extend(split_list(&extra));
        }
        let origins = std::env::var("OOKCITE_MCP_ALLOWED_ORIGINS")
            .ok()
            .map(|value| split_list(&value))
            .unwrap_or_default();
        let path =
            normalize_path(&std::env::var("OOKCITE_MCP_PATH").unwrap_or_else(|_| "/mcp".into()));
        Ok(Self {
            auth,
            origins,
            hosts,
            path,
        })
    }

    pub fn decide(&self, headers: &HeaderMap) -> Result<(), GateDeny> {
        self.decide_with_oauth(headers, None)
    }

    /// OAuth admission. `proof` is the configured issuer policy and its JWKS.
    /// `None` fails closed: a bearer that is not an API key is not a sign-in.
    pub fn decide_with_oauth(
        &self,
        headers: &HeaderMap,
        proof: Option<(
            &crate::oidc_resource::OidcPolicy,
            &jsonwebtoken::jwk::JwkSet,
        )>,
    ) -> Result<(), GateDeny> {
        let host = headers
            .get(reqwest::header::HOST)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        if !host_allowed(host, &self.hosts) {
            return Err(GateDeny::ForbiddenHost);
        }
        let origin = headers
            .get(reqwest::header::ORIGIN)
            .and_then(|value| value.to_str().ok());
        if !origin_allowed(origin, &self.origins) {
            return Err(GateDeny::ForbiddenOrigin);
        }
        match self.auth {
            HttpAuthMode::None => Ok(()),
            HttpAuthMode::Bearer => {
                if inbound_api_key(headers).is_none() {
                    Err(GateDeny::Unauthorized)
                } else {
                    Ok(())
                }
            }
            HttpAuthMode::Oauth => {
                let Some(token) = oauth_bearer(headers) else {
                    return Err(GateDeny::Unauthorized);
                };
                let Some((policy, jwks)) = proof else {
                    return Err(GateDeny::Unauthorized);
                };
                match crate::oidc_resource::verify_access_token(&token, policy, jwks) {
                    Ok(_) => Ok(()),
                    Err(_) => Err(GateDeny::Unauthorized),
                }
            }
        }
    }
}

pub fn normalize_path(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return "/mcp".into();
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed.to_string()
    } else {
        format!("/{trimmed}")
    };
    with_slash.trim_end_matches('/').to_string()
}

fn split_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
        .map(|item| item.to_ascii_lowercase())
        .collect()
}

pub fn host_name(host_header: &str) -> String {
    let host = host_header.trim();
    if let Some(rest) = host.strip_prefix('[') {
        if let Some((inside, _)) = rest.split_once(']') {
            return inside.to_ascii_lowercase();
        }
    }
    host.split_once(':')
        .map(|(name, _)| name)
        .unwrap_or(host)
        .to_ascii_lowercase()
}

pub fn host_allowed(host_header: &str, allow: &[String]) -> bool {
    if host_header.is_empty() {
        return false;
    }
    let name = host_name(host_header);
    allow.iter().any(|item| item.eq_ignore_ascii_case(&name))
}

/// A missing Origin is a non-browser client. A present Origin must be listed.
pub fn origin_allowed(origin: Option<&str>, allow: &[String]) -> bool {
    let Some(origin) = origin.map(str::trim).filter(|value| !value.is_empty()) else {
        return true;
    };
    allow.iter().any(|item| item.eq_ignore_ascii_case(origin))
}

pub fn bind_from_args(args: &[String]) -> String {
    args.windows(2)
        .find(|pair| pair[0] == "--bind")
        .map(|pair| pair[1].clone())
        .or_else(|| std::env::var("OOKCITE_MCP_BIND").ok())
        .filter(|value| !value.trim().is_empty())
        .unwrap_or_else(|| "127.0.0.1:8080".into())
}

#[cfg(test)]
mod device_tests {
    use super::*;
    use crate::constants::{build_api_client, API};
    use ookcite_mcp::endpoints::{
        Endpoint, LOOKUP_DOI, LOOKUP_ISBN, RESOLVE, RESOLVE_DEBUG, REVERSE, SEARCH_ENHANCED,
    };

    #[test]
    fn only_a_canonical_installation_id_can_be_shared() {
        let raw = ookcite_mcp::connect::random_journey_id();
        assert_eq!(installation_id(&raw).unwrap().to_string(), raw);
        for other in [
            "",
            "00000000-0000-0000-0000-000000000000",
            "018f47e2-19c3-7b8a-8f62-62fe39151ec4",
            "12345678-90AB-4CDE-8FAB-123456789ABC",
            "12345678-90ab-4cde-0fab-123456789abc",
            &format!("{raw}\r\n"),
            &raw.replace('-', ""),
        ] {
            assert_eq!(installation_id(other), None);
        }
    }

    #[tokio::test]
    async fn measurement_only_applies_to_hosted_stdio_lookups() {
        for endpoint in [LOOKUP_DOI, LOOKUP_ISBN, RESOLVE, REVERSE] {
            assert!(measures_lookup(API, endpoint));
            for base in [
                "https://example.org",
                "https://ookcite-api.turtletech.us.attacker.invalid",
                "http://ookcite-api.turtletech.us",
            ] {
                assert!(!measures_lookup(base, endpoint));
            }
            assert!(!measures_lookup(API, Endpoint::new("GET", endpoint.path)));
            for key in [Some("example".into()), None] {
                with_http_bearer(key, async {
                    assert!(!measures_lookup(API, endpoint));
                })
                .await;
            }
        }
        assert!(!measures_lookup(API, SEARCH_ENHANCED));
        assert!(!measures_lookup(API, RESOLVE_DEBUG));
    }

    #[test]
    fn sharing_requires_a_key_and_consent_and_keeps_the_id_sensitive() {
        let client = build_api_client(5, HeaderMap::new()).unwrap();
        let request = |key, id| {
            authorize(client.post(LOOKUP_DOI.url(API, &[])), key, id)
                .build()
                .unwrap()
        };
        let id = uuid::Uuid::new_v4();
        for key in [
            None,
            Some("".into()),
            Some("bad\nkey".into()),
            Some("  ".into()),
        ] {
            let anonymous = request(key, Some(id));
            for name in ["authorization", "x-ookcite-journey", "x-ookcite-client"] {
                assert!(!anonymous.headers().contains_key(name));
            }
        }
        let unmeasured = request(Some("example".into()), None);
        assert!(unmeasured.headers()[AUTHORIZATION].is_sensitive());
        assert!(!unmeasured.headers().contains_key("x-ookcite-client"));
        assert!(!unmeasured.headers().contains_key("x-ookcite-journey"));
        let measured = request(Some("example".into()), Some(id));
        assert_eq!(measured.headers()["x-ookcite-client"], "mcp");
        assert_eq!(measured.headers()["x-ookcite-journey"], id.to_string());
        assert!(measured.headers()["x-ookcite-journey"].is_sensitive());
        assert!(measured.headers()[AUTHORIZATION].is_sensitive());
    }

    #[tokio::test]
    async fn redirection_does_not_forward_an_installation_identifier() {
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let first = MockServer::start().await;
        let other = MockServer::start().await;
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(307).insert_header("location", other.uri()))
            .expect(1)
            .mount(&first)
            .await;
        let client = build_api_client(5, HeaderMap::new()).unwrap();
        let response = authorize(
            client.post(first.uri()),
            Some("example".into()),
            Some(uuid::Uuid::new_v4()),
        )
        .send()
        .await
        .unwrap();
        assert_eq!(response.status(), 307);
        assert!(other.received_requests().await.unwrap().is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_and_api_key_headers_parse() {
        let mut headers = HeaderMap::new();
        headers.insert(AUTHORIZATION, "Bearer ookc_abc".parse().unwrap());
        assert_eq!(inbound_api_key(&headers).as_deref(), Some("ookc_abc"));

        let mut api_key = HeaderMap::new();
        api_key.insert("x-api-key", "ookc_xyz".parse().unwrap());
        assert_eq!(inbound_api_key(&api_key).as_deref(), Some("ookc_xyz"));

        let mut basic = HeaderMap::new();
        basic.insert(AUTHORIZATION, "Basic og==".parse().unwrap());
        assert!(inbound_api_key(&basic).is_none());
    }

    #[test]
    fn sanitize_rejects_header_injection() {
        assert!(sanitize_api_key("ookc_ok").is_some());
        assert!(sanitize_api_key("ookc\r\nSet-Cookie: x").is_none());
        assert!(sanitize_api_key("has space").is_none());
        assert!(sanitize_api_key("").is_none());
    }

    #[test]
    fn gate_requires_bearer_and_checks_host_and_origin() {
        let gate = Gate {
            auth: HttpAuthMode::Bearer,
            origins: vec!["https://chat.example".into()],
            hosts: Gate::loopback_hosts(),
            path: "/mcp".into(),
        };
        let mut ok = HeaderMap::new();
        ok.insert(reqwest::header::HOST, "127.0.0.1:8080".parse().unwrap());
        ok.insert(AUTHORIZATION, "Bearer ookc_abc".parse().unwrap());
        assert!(gate.decide(&ok).is_ok());

        let mut missing = ok.clone();
        missing.remove(AUTHORIZATION);
        assert_eq!(gate.decide(&missing), Err(GateDeny::Unauthorized));

        let mut evil_host = ok.clone();
        evil_host.insert(reqwest::header::HOST, "evil.example".parse().unwrap());
        assert_eq!(gate.decide(&evil_host), Err(GateDeny::ForbiddenHost));

        let mut evil_origin = ok.clone();
        evil_origin.insert(
            reqwest::header::ORIGIN,
            "https://evil.example".parse().unwrap(),
        );
        assert_eq!(gate.decide(&evil_origin), Err(GateDeny::ForbiddenOrigin));

        let mut listed = ok.clone();
        listed.insert(
            reqwest::header::ORIGIN,
            "https://chat.example".parse().unwrap(),
        );
        assert!(gate.decide(&listed).is_ok());
    }

    #[test]
    fn none_allows_a_request_without_a_key() {
        let gate = Gate {
            auth: HttpAuthMode::None,
            origins: Vec::new(),
            hosts: Gate::loopback_hosts(),
            path: "/mcp".into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert(reqwest::header::HOST, "localhost".parse().unwrap());
        assert!(gate.decide(&headers).is_ok());
    }

    #[test]
    fn oauth_mode_is_selected_for_sign_in() {
        assert_eq!(parse_auth_mode("oauth").unwrap(), HttpAuthMode::Oauth);
        assert_eq!(parse_auth_mode("api-key").unwrap(), HttpAuthMode::Bearer);
        assert_eq!(parse_auth_mode("none").unwrap(), HttpAuthMode::None);
    }

    #[test]
    fn oauth_gate_rejects_a_pasted_api_key() {
        let gate = Gate {
            auth: HttpAuthMode::Oauth,
            origins: Vec::new(),
            hosts: Gate::loopback_hosts(),
            path: "/mcp".into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert(reqwest::header::HOST, "localhost".parse().unwrap());
        headers.insert(AUTHORIZATION, "Bearer ookc_live".parse().unwrap());
        assert_eq!(gate.decide(&headers), Err(GateDeny::Unauthorized));
        headers.insert(AUTHORIZATION, "Bearer Ookc_live".parse().unwrap());
        assert_eq!(gate.decide(&headers), Err(GateDeny::Unauthorized));
        headers.insert(AUTHORIZATION, "Bearer OOKC_live".parse().unwrap());
        assert_eq!(gate.decide(&headers), Err(GateDeny::Unauthorized));

        headers.insert(AUTHORIZATION, "Bearer a.b.c".parse().unwrap());
        assert_eq!(gate.decide(&headers), Err(GateDeny::Unauthorized));

        let long = format!("Bearer {}", "a".repeat(600));
        headers.insert(AUTHORIZATION, long.parse().unwrap());
        assert_eq!(gate.decide(&headers), Err(GateDeny::Unauthorized));
        let huge = format!("Bearer {}", "a".repeat(9000));
        headers.insert(AUTHORIZATION, huge.parse().unwrap());
        assert_eq!(gate.decide(&headers), Err(GateDeny::Unauthorized));

        let mut api_key = HeaderMap::new();
        api_key.insert(reqwest::header::HOST, "localhost".parse().unwrap());
        api_key.insert("x-api-key", "not-an-api-key".parse().unwrap());
        assert_eq!(gate.decide(&api_key), Err(GateDeny::Unauthorized));
    }

    #[test]
    fn oauth_gate_verifies_a_signed_token_and_fails_closed_without_a_verifier() {
        use base64::Engine;
        use jsonwebtoken::{encode, EncodingKey, Header};
        use rsa::pkcs8::EncodePrivateKey;
        use rsa::traits::PublicKeyParts;

        let mut rng = rand::thread_rng();
        let private = rsa::RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let pem = private
            .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
            .unwrap()
            .to_string();
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(private.n().to_bytes_be());
        let e = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(private.e().to_bytes_be());
        let jwks: jsonwebtoken::jwk::JwkSet = serde_json::from_value(serde_json::json!({
            "keys": [{
                "kty": "RSA",
                "kid": "test",
                "use": "sig",
                "alg": "RS256",
                "n": n,
                "e": e
            }]
        }))
        .unwrap();
        let policy = crate::oidc_resource::OidcPolicy {
            issuer: "https://id.example".into(),
            audience: "https://api.example".into(),
            extra: Vec::new(),
            scope: "openid".into(),
            resource: "https://api.example".into(),
        };
        let sign = |iss: &str, aud: &str, exp_offset: i64, alg_header: Header| {
            let body = serde_json::json!({
                "iss": iss,
                "aud": aud,
                "sub": "user-1",
                "preferred_username": "ada",
                "scope": "openid",
                "iat": jsonwebtoken::get_current_timestamp(),
                "exp": (jsonwebtoken::get_current_timestamp() as i64 + exp_offset) as u64,
            });
            encode(
                &alg_header,
                &body,
                &EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap(),
            )
            .unwrap()
        };
        let mut rs = Header::new(jsonwebtoken::Algorithm::RS256);
        rs.kid = Some("test".into());
        let good = sign("https://id.example", "https://api.example", 60, rs.clone());
        let gate = Gate {
            auth: HttpAuthMode::Oauth,
            origins: Vec::new(),
            hosts: Gate::loopback_hosts(),
            path: "/mcp".into(),
        };
        let mut headers = HeaderMap::new();
        headers.insert(reqwest::header::HOST, "localhost".parse().unwrap());
        headers.insert(AUTHORIZATION, format!("Bearer {good}").parse().unwrap());
        assert_eq!(
            gate.decide(&headers),
            Err(GateDeny::Unauthorized),
            "an unconfigured verifier does not admit a signed token"
        );
        assert!(gate
            .decide_with_oauth(&headers, Some((&policy, &jwks)))
            .is_ok());

        let wrong_aud = sign(
            "https://id.example",
            "https://other.example",
            60,
            rs.clone(),
        );
        headers.insert(
            AUTHORIZATION,
            format!("Bearer {wrong_aud}").parse().unwrap(),
        );
        assert_eq!(
            gate.decide_with_oauth(&headers, Some((&policy, &jwks))),
            Err(GateDeny::Unauthorized)
        );

        let wrong_iss = sign(
            "https://evil.example",
            "https://api.example",
            60,
            rs.clone(),
        );
        headers.insert(
            AUTHORIZATION,
            format!("Bearer {wrong_iss}").parse().unwrap(),
        );
        assert_eq!(
            gate.decide_with_oauth(&headers, Some((&policy, &jwks))),
            Err(GateDeny::Unauthorized)
        );

        let expired = sign("https://id.example", "https://api.example", -120, rs);
        headers.insert(AUTHORIZATION, format!("Bearer {expired}").parse().unwrap());
        assert_eq!(
            gate.decide_with_oauth(&headers, Some((&policy, &jwks))),
            Err(GateDeny::Unauthorized)
        );

        let mut hs = Header::new(jsonwebtoken::Algorithm::HS256);
        hs.kid = Some("test".into());
        let hmac = encode(
            &hs,
            &serde_json::json!({
                "iss": "https://id.example",
                "aud": "https://api.example",
                "sub": "user-1",
                "scope": "openid",
                "iat": jsonwebtoken::get_current_timestamp(),
                "exp": jsonwebtoken::get_current_timestamp() + 60,
            }),
            &EncodingKey::from_secret(b"not-the-jwks").unwrap(),
        )
        .unwrap();
        headers.insert(AUTHORIZATION, format!("Bearer {hmac}").parse().unwrap());
        assert_eq!(
            gate.decide_with_oauth(&headers, Some((&policy, &jwks))),
            Err(GateDeny::Unauthorized)
        );

        let mut api_key = headers.clone();
        api_key.insert("x-api-key", good.parse().unwrap());
        api_key.remove(AUTHORIZATION);
        assert_eq!(
            gate.decide_with_oauth(&api_key, Some((&policy, &jwks))),
            Err(GateDeny::Unauthorized)
        );
    }

    #[tokio::test]
    async fn http_scope_uses_the_inbound_key_only() {
        let seen = with_http_bearer(Some("ookc_header".into()), async { api_key() }).await;
        assert_eq!(seen.as_deref(), Some("ookc_header"));
        let absent = with_http_bearer(None, async { api_key() }).await;
        assert!(absent.is_none());
        assert!(!in_http_scope());
    }
}
