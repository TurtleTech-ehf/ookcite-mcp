//! OAuth resource server for the remote MCP endpoint.
//!
//! Callers sign in and send a short-lived access token. This module checks
//! that token against each configured issuer's published keys. It does not
//! accept an API key, and it does not embed an issuer address.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use base64::Engine;
use jsonwebtoken::jwk::JwkSet;
use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;

/// Redirects followed for one request, all on the origin of the issuer.
const MAX_REDIRECTS: usize = 3;
/// Largest OIDC discovery document or JWKS JSON response body read (512 KiB).
const OIDC_BODY_LIMIT: usize = 512 * 1024;
/// Largest OIDC userinfo JSON response body read (64 KiB).
const USERINFO_BODY_LIMIT: usize = 64 * 1024;

/// How long fetched signing keys serve.
#[derive(Debug, Clone, Copy)]
struct KeyAges {
    /// Without asking the issuer again.
    fresh: Duration,
    /// While the issuer does not answer. A key it withdrew is not honored for
    /// longer than that.
    outage: Duration,
    /// Between two requests to the issuer.
    retry: Duration,
}

impl Default for KeyAges {
    fn default() -> Self {
        Self {
            fresh: Duration::from_secs(600),
            outage: Duration::from_secs(3600),
            retry: Duration::from_secs(30),
        }
    }
}

/// One extra authorization server, paired with the audience that server writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedClient {
    pub issuer: String,
    pub audience: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OidcPolicy {
    pub issuer: String,
    pub audience: String,
    /// Further clients whose tokens are accepted and advertised.
    pub extra: Vec<TrustedClient>,
    pub scope: String,
    pub resource: String,
}

impl OidcPolicy {
    pub fn from_env() -> Result<Self, String> {
        let issuer = required_https_url("OOKCITE_MCP_OIDC_ISSUER")?;
        // The audience is whatever the identity provider writes into the
        // token. That is often a client name, not a URL.
        let audience = required_token("OOKCITE_MCP_OIDC_AUDIENCE")?;
        let resource = match std::env::var("OOKCITE_MCP_RESOURCE") {
            Ok(value) if !value.trim().is_empty() => {
                require_https_url("OOKCITE_MCP_RESOURCE", value.trim())?
            }
            _ => audience.clone(),
        };
        let scope = std::env::var("OOKCITE_MCP_OIDC_SCOPE").unwrap_or_else(|_| "openid".into());
        let scope = scope.trim().to_string();
        if scope.is_empty() || scope.chars().any(|c| c.is_whitespace()) {
            return Err("OOKCITE_MCP_OIDC_SCOPE must be one scope token".into());
        }
        Ok(Self {
            issuer,
            audience,
            extra: extra_clients()?,
            scope,
            resource,
        })
    }

    pub fn authorization_servers(&self) -> Vec<String> {
        let mut servers = Vec::new();
        for client in &self.extra {
            push_unique(&mut servers, &client.issuer);
        }
        push_unique(&mut servers, &self.issuer);
        servers
    }

    /// Configured issuer that matches the token's `iss`, without a signature check.
    pub fn issuer_for_token(&self, token: &str) -> Option<String> {
        let raw = unverified_issuer(token)?;
        let key = raw.trim_end_matches('/');
        if self.issuer.trim_end_matches('/') == key {
            return Some(self.issuer.trim_end_matches('/').to_string());
        }
        self.extra
            .iter()
            .find(|client| client.issuer.trim_end_matches('/') == key)
            .map(|client| client.issuer.trim_end_matches('/').to_string())
    }

    pub fn audience_for(&self, issuer: &str) -> Option<&str> {
        let issuer = issuer.trim_end_matches('/');
        if self.issuer.trim_end_matches('/') == issuer {
            return Some(self.audience.as_str());
        }
        self.extra
            .iter()
            .find(|client| client.issuer.trim_end_matches('/') == issuer)
            .map(|client| client.audience.as_str())
    }

    pub fn metadata(&self) -> serde_json::Value {
        serde_json::json!({
            "resource": self.resource,
            "authorization_servers": self.authorization_servers(),
            "bearer_methods_supported": ["header"],
            "scopes_supported": [self.scope],
        })
    }

    pub fn metadata_url(&self) -> String {
        // RFC 9728 inserts the well-known segment between the host and the
        // resource path. A resource of https://host/mcp is discovered at
        // https://host/.well-known/oauth-protected-resource/mcp.
        let Ok(mut url) = reqwest::Url::parse(&self.resource) else {
            return format!(
                "{}/.well-known/oauth-protected-resource",
                self.resource.trim_end_matches('/')
            );
        };
        let path = url.path().trim_matches('/');
        let well_known = if path.is_empty() {
            "/.well-known/oauth-protected-resource".to_string()
        } else {
            format!("/.well-known/oauth-protected-resource/{path}")
        };
        url.set_path(&well_known);
        url.to_string()
    }

    /// Whether `resource` is an address. It is the audience when no resource is
    /// configured, and that can be a plain client name.
    pub fn resource_is_address(&self) -> bool {
        reqwest::Url::parse(&self.resource).is_ok_and(|url| url.has_host())
    }

    pub fn challenge(&self) -> String {
        // RFC 9728 makes the parameter optional and its value a URL.
        if !self.resource_is_address() {
            return "Bearer realm=\"ookcite\"".into();
        }
        let metadata = self
            .metadata_url()
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        format!("Bearer realm=\"ookcite\", resource_metadata=\"{metadata}\"")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessSubject {
    pub subject: String,
    pub username: String,
}

#[derive(Debug, Deserialize)]
struct AccessClaims {
    sub: String,
    iat: u64,
    exp: u64,
    #[serde(default)]
    preferred_username: Option<String>,
    #[serde(default)]
    scope: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VerifyFail {
    Rejected,
    UnknownKey,
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn verify_access_token(
    token: &str,
    policy: &OidcPolicy,
    jwks: &JwkSet,
) -> Result<AccessSubject, VerifyFail> {
    let issuer = policy.issuer_for_token(token).ok_or(VerifyFail::Rejected)?;
    let audience = policy.audience_for(&issuer).ok_or(VerifyFail::Rejected)?;
    verify_access_token_with(token, &issuer, audience, &policy.scope, jwks)
}

fn verify_access_token_with(
    token: &str,
    issuer: &str,
    audience: &str,
    scope: &str,
    jwks: &JwkSet,
) -> Result<AccessSubject, VerifyFail> {
    if token.to_ascii_lowercase().starts_with("ookc_")
        || token.chars().filter(|c| *c == '.').count() != 2
    {
        return Err(VerifyFail::Rejected);
    }
    let header = decode_header(token).map_err(|_| VerifyFail::Rejected)?;
    if !matches!(header.alg, Algorithm::RS256 | Algorithm::ES256) {
        return Err(VerifyFail::Rejected);
    }
    let kid = header.kid.as_deref().ok_or(VerifyFail::Rejected)?;
    let Some(jwk) = jwks.find(kid) else {
        return Err(VerifyFail::UnknownKey);
    };
    let key = DecodingKey::from_jwk(jwk).map_err(|_| VerifyFail::Rejected)?;
    let mut validation = Validation::new(header.alg);
    validation.set_issuer(&[issuer]);
    validation.set_audience(&[audience]);
    // The two checks above skip a claim that is absent. A token that names no
    // audience was not issued for this server.
    validation.set_required_spec_claims(&["exp", "iss", "aud"]);
    validation.validate_exp = true;
    validation.validate_nbf = true;
    let data =
        decode::<AccessClaims>(token, &key, &validation).map_err(|_| VerifyFail::Rejected)?;
    if data.claims.exp.saturating_sub(data.claims.iat) > 3600 {
        return Err(VerifyFail::Rejected);
    }
    if !has_scope(data.claims.scope.as_deref(), scope) {
        return Err(VerifyFail::Rejected);
    }
    if data.claims.sub.is_empty() || data.claims.sub.len() > 256 {
        return Err(VerifyFail::Rejected);
    }
    let username = match data.claims.preferred_username.as_deref() {
        Some(name) if username_ok(name) => name.to_string(),
        _ => data.claims.sub.clone(),
    };
    if !username_ok(&username) {
        return Err(VerifyFail::Rejected);
    }
    Ok(AccessSubject {
        subject: data.claims.sub,
        username,
    })
}

fn has_scope(scope: Option<&str>, required: &str) -> bool {
    scope.unwrap_or("").split(' ').any(|item| item == required)
}

fn username_ok(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// A name as the issuer writes it, with or without a domain. The domain is
/// part of the name: `ada@one.example` and `ada@two.example` are two accounts.
fn account_name_ok(value: &str) -> bool {
    match value.split_once('@') {
        Some((name, domain)) => {
            username_ok(name)
                && !domain.is_empty()
                && domain.len() <= 253
                && !domain
                    .chars()
                    .any(|c| c == '@' || c.is_whitespace() || c.is_control())
        }
        None => username_ok(value),
    }
}

pub struct OidcVerifier {
    policy: OidcPolicy,
    http: reqwest::Client,
    ages: KeyAges,
    cache: tokio::sync::RwLock<HashMap<String, CachedJwks>>,
    refresh: tokio::sync::Mutex<()>,
}

struct CachedJwks {
    set: Option<JwkSet>,
    userinfo: Option<String>,
    fetched: Instant,
    refreshed_at: Instant,
}

impl CachedJwks {
    fn keys_younger_than(&self, age: Duration) -> Option<JwkSet> {
        self.set.clone().filter(|_| self.fetched.elapsed() < age)
    }
}

impl OidcVerifier {
    pub fn from_env() -> Result<Self, String> {
        Self::new(OidcPolicy::from_env()?)
    }

    pub fn new(policy: OidcPolicy) -> Result<Self, String> {
        // The issuer answers for itself. A redirect to another origin would
        // let that origin choose the keys that every token is checked against.
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                let stays = attempt
                    .previous()
                    .first()
                    .is_some_and(|first| is_one_origin(first, attempt.url()));
                if stays && attempt.previous().len() <= MAX_REDIRECTS {
                    attempt.follow()
                } else {
                    attempt.error("redirect away from the issuer refused")
                }
            }))
            .build()
            .map_err(|err| err.to_string())?;
        Ok(Self {
            policy,
            http,
            ages: KeyAges::default(),
            cache: tokio::sync::RwLock::new(HashMap::new()),
            refresh: tokio::sync::Mutex::new(()),
        })
    }

    pub fn policy(&self) -> &OidcPolicy {
        &self.policy
    }

    pub async fn verify(&self, token: &str) -> Result<AccessSubject, ()> {
        let Some(issuer) = self.policy.issuer_for_token(token) else {
            return Err(());
        };
        let Some(audience) = self.policy.audience_for(&issuer) else {
            return Err(());
        };
        let jwks = self.jwks_for(&issuer).await.map_err(|_| ())?;
        match verify_access_token_with(token, &issuer, audience, &self.policy.scope, &jwks) {
            Ok(subject) => self.with_account_name(token, &issuer, subject).await,
            Err(VerifyFail::Rejected) => Err(()),
            Err(VerifyFail::UnknownKey) => {
                let jwks = self
                    .refresh_for_unknown_key(&issuer)
                    .await
                    .map_err(|_| ())?;
                match verify_access_token_with(token, &issuer, audience, &self.policy.scope, &jwks)
                {
                    Ok(subject) => self.with_account_name(token, &issuer, subject).await,
                    Err(_) => Err(()),
                }
            }
        }
    }

    async fn with_account_name(
        &self,
        token: &str,
        issuer: &str,
        mut subject: AccessSubject,
    ) -> Result<AccessSubject, ()> {
        if subject.username != subject.subject {
            return Ok(subject);
        }
        let name = self
            .account_name(token, issuer, &subject.subject)
            .await
            .map_err(|_| ())?;
        subject.username = name;
        Ok(subject)
    }

    async fn account_name(
        &self,
        token: &str,
        issuer: &str,
        subject: &str,
    ) -> Result<String, String> {
        let url = self
            .cache
            .read()
            .await
            .get(issuer)
            .and_then(|cached| cached.userinfo.clone())
            .ok_or_else(|| "account name endpoint is not published".to_string())?;
        if !same_origin(&url, issuer) {
            return Err("account name endpoint is not on the issuer origin".into());
        }
        let response = self
            .http
            .get(&url)
            .bearer_auth(token)
            .send()
            .await
            .map_err(|err| err.to_string())?
            .error_for_status()
            .map_err(|err| err.to_string())?;
        let doc: AccountInfo = read_capped_json(response, USERINFO_BODY_LIMIT).await?;
        // OpenID Connect Core, section 5.3.2: an answer about another subject
        // must not be used.
        if doc.sub.as_deref() != Some(subject) {
            return Err("account name belongs to another subject".into());
        }
        doc.preferred_username
            .filter(|name| account_name_ok(name))
            .ok_or_else(|| "account name missing".to_string())
    }

    async fn refresh_for_unknown_key(&self, issuer: &str) -> Result<JwkSet, String> {
        let _hold = self.refresh.lock().await;
        self.refresh_keys(issuer).await
    }

    async fn jwks_for(&self, issuer: &str) -> Result<JwkSet, String> {
        // Fresh keys are read without the lock. Its holder waits for the
        // issuer, and any token with an unknown key id can cause that wait.
        if let Some(set) = self.cached_keys(issuer, self.ages.fresh).await {
            return Ok(set);
        }
        let _hold = self.refresh.lock().await;
        if let Some(set) = self.cached_keys(issuer, self.ages.fresh).await {
            return Ok(set);
        }
        self.refresh_keys(issuer).await
    }

    async fn cached_keys(&self, issuer: &str, age: Duration) -> Option<JwkSet> {
        self.cache.read().await.get(issuer)?.keys_younger_than(age)
    }

    /// Ask the issuer unless it was asked a moment ago. The caller holds
    /// `refresh`.
    async fn refresh_keys(&self, issuer: &str) -> Result<JwkSet, String> {
        let asked_lately = self
            .cache
            .read()
            .await
            .get(issuer)
            .is_some_and(|cached| cached.refreshed_at.elapsed() < self.ages.retry);
        if asked_lately {
            return self
                .cached_keys(issuer, self.ages.outage)
                .await
                .ok_or_else(|| "signing keys unavailable".into());
        }
        self.fetch_keys(issuer).await
    }

    async fn fetch_keys(&self, issuer: &str) -> Result<JwkSet, String> {
        let fetched = self.load_jwks(issuer).await;
        let now = Instant::now();
        let mut guard = self.cache.write().await;
        match fetched {
            Ok((set, userinfo)) => {
                guard.insert(
                    issuer.to_string(),
                    CachedJwks {
                        set: Some(set.clone()),
                        userinfo,
                        fetched: now,
                        refreshed_at: now,
                    },
                );
                Ok(set)
            }
            Err(err) => {
                let cached = guard
                    .entry(issuer.to_string())
                    .or_insert_with(|| CachedJwks {
                        set: None,
                        userinfo: None,
                        fetched: now,
                        refreshed_at: now,
                    });
                cached.refreshed_at = now;
                cached.keys_younger_than(self.ages.outage).ok_or(err)
            }
        }
    }

    async fn load_jwks(&self, issuer: &str) -> Result<(JwkSet, Option<String>), String> {
        let discovery = discovery_document(&self.http, issuer).await?;
        let response = self
            .http
            .get(&discovery.jwks_uri)
            .send()
            .await
            .map_err(|err| err.to_string())?
            .error_for_status()
            .map_err(|err| err.to_string())?;
        let set: JwkSet = read_capped_json(response, OIDC_BODY_LIMIT).await?;
        Ok((set, discovery.userinfo_endpoint))
    }
}

fn declared_content_length(response: &reqwest::Response) -> Option<u64> {
    response.content_length().or_else(|| {
        response
            .headers()
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
    })
}

/// Read and deserialize an OIDC JSON body while enforcing a hard byte cap.
///
/// Rejects responses whose declared `Content-Length` exceeds `max_bytes`
/// before reading any body bytes, and aborts streaming as soon as received
/// chunks would cross `max_bytes`.
async fn read_capped_json<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<T, String> {
    let declared_length = declared_content_length(&response);
    if declared_length.is_some_and(|len| u64::try_from(max_bytes).is_ok_and(|limit| len > limit)) {
        return Err(format!("OIDC response body exceeded {max_bytes} bytes"));
    }
    let initial_capacity = declared_length
        .and_then(|len| usize::try_from(len).ok())
        .map_or(0, |len| len.min(max_bytes).min(64 * 1024));
    let mut buf = Vec::with_capacity(initial_capacity);
    while let Some(chunk) = response.chunk().await.map_err(|err| err.to_string())? {
        if buf
            .len()
            .checked_add(chunk.len())
            .is_none_or(|next_len| next_len > max_bytes)
        {
            return Err(format!("OIDC response body exceeded {max_bytes} bytes"));
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf).map_err(|err| format!("OIDC response was not valid JSON: {err}"))
}

#[derive(Debug, Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AccountInfo {
    #[serde(default)]
    sub: Option<String>,
    #[serde(default)]
    preferred_username: Option<String>,
}

async fn discovery_document(http: &reqwest::Client, issuer: &str) -> Result<Discovery, String> {
    let url = format!(
        "{}/.well-known/openid-configuration",
        issuer.trim_end_matches('/')
    );
    let response = http
        .get(&url)
        .send()
        .await
        .map_err(|err| err.to_string())?
        .error_for_status()
        .map_err(|err| err.to_string())?;
    let doc: Discovery = read_capped_json(response, OIDC_BODY_LIMIT).await?;
    if doc.issuer.trim_end_matches('/') != issuer.trim_end_matches('/') {
        return Err("issuer discovery document does not match the configured issuer".into());
    }
    if !same_origin(&doc.jwks_uri, issuer) {
        return Err("signing keys are not published on the issuer origin".into());
    }
    if let Some(userinfo) = &doc.userinfo_endpoint {
        if !same_origin(userinfo, issuer) {
            return Err("account name endpoint is not on the issuer origin".into());
        }
    }
    Ok(doc)
}

fn same_origin(url: &str, issuer: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(url) else {
        return false;
    };
    let Ok(issuer) = reqwest::Url::parse(issuer) else {
        return false;
    };
    is_one_origin(&url, &issuer)
}

fn is_one_origin(left: &reqwest::Url, right: &reqwest::Url) -> bool {
    left.scheme() == right.scheme()
        && left.host_str() == right.host_str()
        && left.port() == right.port()
}

fn extra_clients() -> Result<Vec<TrustedClient>, String> {
    let issuers = std::env::var("OOKCITE_MCP_OIDC_EXTRA_ISSUERS").unwrap_or_default();
    let audiences = std::env::var("OOKCITE_MCP_OIDC_EXTRA_AUDIENCES").unwrap_or_default();
    let issuers = split_csv(&issuers);
    let audiences = split_csv(&audiences);
    if issuers.is_empty() && audiences.is_empty() {
        return Ok(Vec::new());
    }
    if issuers.len() != audiences.len() {
        return Err(
            "OOKCITE_MCP_OIDC_EXTRA_ISSUERS and OOKCITE_MCP_OIDC_EXTRA_AUDIENCES must have the same length"
                .into(),
        );
    }
    let mut clients = Vec::with_capacity(issuers.len());
    for (issuer, audience) in issuers.into_iter().zip(audiences) {
        if audience.is_empty()
            || audience
                .chars()
                .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err("OOKCITE_MCP_OIDC_EXTRA_AUDIENCES must be single tokens".into());
        }
        clients.push(TrustedClient {
            issuer: require_https_url("OOKCITE_MCP_OIDC_EXTRA_ISSUERS", &issuer)?,
            audience,
        });
    }
    Ok(clients)
}

fn split_csv(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(str::to_string)
        .collect()
}

fn push_unique(servers: &mut Vec<String>, issuer: &str) {
    let issuer = issuer.trim_end_matches('/').to_string();
    if !servers.iter().any(|item| item == &issuer) {
        servers.push(issuer);
    }
}

fn unverified_issuer(token: &str) -> Option<String> {
    let mut parts = token.split('.');
    let payload = parts.nth(1)?;
    if parts.next().is_none() || parts.next().is_some() {
        return None;
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload)
        .ok()?;
    let value: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    value.get("iss")?.as_str().map(str::to_string)
}

fn required_token(name: &str) -> Result<String, String> {
    let value = std::env::var(name).map_err(|_| format!("{name} is required for OAuth"))?;
    let value = value.trim();
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(format!("{name} must be a single token"));
    }
    Ok(value.to_string())
}

fn required_https_url(name: &str) -> Result<String, String> {
    let value = std::env::var(name).map_err(|_| format!("{name} is required for OAuth"))?;
    require_https_url(name, value.trim())
}

fn require_https_url(name: &str, value: &str) -> Result<String, String> {
    let Ok(url) = reqwest::Url::parse(value) else {
        return Err(format!("{name} must be an absolute URL"));
    };
    let loopback = url
        .host_str()
        .is_some_and(|host| host == "localhost" || host == "127.0.0.1" || host == "::1");
    if url.scheme() != "https" && !(url.scheme() == "http" && loopback) {
        return Err(format!("{name} must use https"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(format!("{name} must not contain a user name or a password"));
    }
    if value.chars().any(char::is_control) {
        return Err(format!("{name} contains a control character"));
    }
    Ok(value.trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;

    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    use jsonwebtoken::{encode, EncodingKey, Header};
    use rsa::pkcs8::EncodePrivateKey;
    use rsa::traits::PublicKeyParts;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn policy() -> OidcPolicy {
        OidcPolicy {
            issuer: "https://id.example".into(),
            audience: "https://api.example".into(),
            extra: Vec::new(),
            scope: "openid".into(),
            resource: "https://api.example".into(),
        }
    }

    struct Signer {
        jwks: JwkSet,
        pem: String,
    }

    fn signer() -> Signer {
        let mut rng = rand::thread_rng();
        let private = rsa::RsaPrivateKey::new(&mut rng, 2048).unwrap();
        let pem = private
            .to_pkcs8_pem(rsa::pkcs8::LineEnding::LF)
            .unwrap()
            .to_string();
        let n = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(private.n().to_bytes_be());
        let e = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(private.e().to_bytes_be());
        let jwks: JwkSet = serde_json::from_value(serde_json::json!({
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
        Signer { jwks, pem }
    }

    fn claims(iss: &str, aud: &str, scope: &str) -> serde_json::Value {
        serde_json::json!({
            "iss": iss,
            "aud": aud,
            "sub": "user-1",
            "preferred_username": "ada",
            "scope": scope,
            "iat": jsonwebtoken::get_current_timestamp(),
            "exp": jsonwebtoken::get_current_timestamp() + 60,
        })
    }

    fn header() -> Header {
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test".into());
        header
    }

    fn sign_with_header(signer: &Signer, header: &Header, body: &serde_json::Value) -> String {
        encode(
            header,
            body,
            &EncodingKey::from_rsa_pem(signer.pem.as_bytes()).unwrap(),
        )
        .unwrap()
    }

    fn sign_claims(signer: &Signer, body: &serde_json::Value) -> String {
        sign_with_header(signer, &header(), body)
    }

    fn sign(signer: &Signer, iss: &str, aud: &str, scope: &str) -> String {
        sign_claims(signer, &claims(iss, aud, scope))
    }

    #[test]
    fn signed_token_with_audience_and_scope_is_accepted() {
        let signer = signer();
        let token = sign(
            &signer,
            "https://id.example",
            "https://api.example",
            "openid profile",
        );
        let subject = verify_access_token(&token, &policy(), &signer.jwks).unwrap();
        assert_eq!(subject.username, "ada");
        assert_eq!(subject.subject, "user-1");
    }

    #[test]
    fn wrong_audience_api_key_and_missing_scope_are_rejected() {
        let signer = signer();
        let bad_aud = sign(
            &signer,
            "https://id.example",
            "https://other.example",
            "openid",
        );
        assert!(verify_access_token(&bad_aud, &policy(), &signer.jwks).is_err());
        let no_scope = sign(
            &signer,
            "https://id.example",
            "https://api.example",
            "profile",
        );
        assert!(verify_access_token(&no_scope, &policy(), &signer.jwks).is_err());
        assert!(verify_access_token("ookc_live_key", &policy(), &signer.jwks).is_err());
    }

    #[test]
    fn a_token_without_a_usable_audience_is_rejected() {
        let signer = signer();
        let mut body = claims("https://id.example", "https://api.example", "openid");
        for aud in [
            serde_json::json!("https://api.example"),
            serde_json::json!(["https://other.example", "https://api.example"]),
        ] {
            body["aud"] = aud;
            let token = sign_claims(&signer, &body);
            assert!(
                verify_access_token(&token, &policy(), &signer.jwks).is_ok(),
                "{body}"
            );
        }
        for aud in [
            serde_json::Value::Null,
            serde_json::json!(1234),
            serde_json::json!({"client": "https://api.example"}),
            serde_json::json!([]),
        ] {
            body["aud"] = aud;
            let token = sign_claims(&signer, &body);
            assert!(
                verify_access_token(&token, &policy(), &signer.jwks).is_err(),
                "{body}"
            );
        }
        body.as_object_mut().unwrap().remove("aud");
        let token = sign_claims(&signer, &body);
        assert!(verify_access_token(&token, &policy(), &signer.jwks).is_err());
    }

    #[test]
    fn a_critical_header_this_server_does_not_know_is_refused() {
        let signer = signer();
        let body = claims("https://id.example", "https://api.example", "openid");
        let mut header = header();
        header.extras.insert("token-use", "once");
        let token = sign_with_header(&signer, &header, &body);
        assert!(verify_access_token(&token, &policy(), &signer.jwks).is_ok());

        header.crit = Some(vec!["token-use".into()]);
        let token = sign_with_header(&signer, &header, &body);
        assert!(verify_access_token(&token, &policy(), &signer.jwks).is_err());
    }

    #[test]
    fn a_second_client_is_advertised_and_accepted_beside_the_first() {
        let signer = signer();
        let mut policy = policy();
        policy.extra = vec![TrustedClient {
            issuer: "https://id.extra".into(),
            audience: "second-client".into(),
        }];
        let primary = sign(
            &signer,
            "https://id.example",
            "https://api.example",
            "openid",
        );
        let extra = sign(&signer, "https://id.extra", "second-client", "openid");
        let crossed = sign(&signer, "https://id.example", "second-client", "openid");
        let foreign = sign(&signer, "https://id.other", "second-client", "openid");
        assert_eq!(
            policy.metadata()["authorization_servers"],
            serde_json::json!(["https://id.extra", "https://id.example"])
        );
        assert!(verify_access_token(&primary, &policy, &signer.jwks).is_ok());
        assert!(verify_access_token(&extra, &policy, &signer.jwks).is_ok());
        assert!(verify_access_token(&crossed, &policy, &signer.jwks).is_err());
        assert!(verify_access_token(&foreign, &policy, &signer.jwks).is_err());
    }

    #[test]
    fn metadata_names_the_resource_and_issuer_only() {
        let body = policy().metadata();
        assert_eq!(body["resource"], "https://api.example");
        assert_eq!(body["authorization_servers"][0], "https://id.example");
        assert_eq!(body["scopes_supported"][0], "openid");
        assert_eq!(
            policy().metadata_url(),
            "https://api.example/.well-known/oauth-protected-resource"
        );
        assert!(policy().challenge().contains(&policy().metadata_url()));
    }

    #[test]
    fn metadata_url_puts_the_well_known_segment_between_host_and_path() {
        let mut policy = policy();
        policy.resource = "https://api.example/mcp".into();
        assert_eq!(policy.metadata()["resource"], "https://api.example/mcp");
        assert_eq!(
            policy.metadata_url(),
            "https://api.example/.well-known/oauth-protected-resource/mcp"
        );
        assert!(policy.challenge().contains(
            "resource_metadata=\"https://api.example/.well-known/oauth-protected-resource/mcp\""
        ));
    }

    #[test]
    fn from_env_reads_a_second_client() {
        let _guard = ENV_LOCK.lock().unwrap();
        unsafe {
            std::env::set_var("OOKCITE_MCP_OIDC_ISSUER", "https://id.example");
            std::env::set_var("OOKCITE_MCP_OIDC_AUDIENCE", "api");
            std::env::set_var("OOKCITE_MCP_RESOURCE", "https://api.example");
            std::env::set_var(
                "OOKCITE_MCP_OIDC_EXTRA_ISSUERS",
                "https://id.extra/oauth2/openid/second-client",
            );
            std::env::set_var("OOKCITE_MCP_OIDC_EXTRA_AUDIENCES", "second-client");
        }
        let policy = OidcPolicy::from_env().unwrap();
        unsafe {
            std::env::remove_var("OOKCITE_MCP_OIDC_ISSUER");
            std::env::remove_var("OOKCITE_MCP_OIDC_AUDIENCE");
            std::env::remove_var("OOKCITE_MCP_RESOURCE");
            std::env::remove_var("OOKCITE_MCP_OIDC_EXTRA_ISSUERS");
            std::env::remove_var("OOKCITE_MCP_OIDC_EXTRA_AUDIENCES");
        }
        assert_eq!(policy.issuer, "https://id.example");
        assert_eq!(policy.extra.len(), 1);
        assert_eq!(
            policy.extra[0].issuer,
            "https://id.extra/oauth2/openid/second-client"
        );
        assert_eq!(policy.extra[0].audience, "second-client");
        assert!(OidcPolicy::from_env().is_err());
    }

    #[test]
    fn the_challenge_names_an_address_or_nothing() {
        let mut policy = policy();
        for name in [
            "ookcite-mcp",
            "ookcite\", resource_metadata=\"https://other.example/oauth",
        ] {
            policy.resource = name.into();
            assert_eq!(policy.challenge(), "Bearer realm=\"ookcite\"");
        }
        policy.resource = "https://api.example/mcp?a=\\".into();
        assert!(
            policy.challenge().ends_with("/mcp?a=\\\\\""),
            "{}",
            policy.challenge()
        );
    }

    #[test]
    fn an_address_with_a_password_is_refused() {
        let name = "OOKCITE_MCP_RESOURCE";
        assert!(require_https_url(name, "https://api.example/mcp").is_ok());
        let error = require_https_url(name, "https://ada:secret@api.example/mcp").unwrap_err();
        assert!(error.contains(name), "{error}");
        assert!(!error.contains("secret"), "{error}");
    }

    /// One key pair for the tests with a mock issuer. Making a pair takes far
    /// longer than such a test.
    fn issuer_keys() -> &'static Signer {
        static KEYS: std::sync::OnceLock<Signer> = std::sync::OnceLock::new();
        KEYS.get_or_init(signer)
    }

    fn publishes(keys: &Signer) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(&keys.jwks)
    }

    async fn answer(issuer: &MockServer, at: &str, response: ResponseTemplate) {
        Mock::given(method("GET"))
            .and(path(at))
            .respond_with(response)
            .mount(issuer)
            .await;
    }

    /// An issuer that publishes its addresses. Each test adds `/jwks`.
    async fn mock_issuer() -> MockServer {
        let issuer = MockServer::start().await;
        let base = issuer.uri();
        let discovery = serde_json::json!({
            "issuer": base,
            "jwks_uri": format!("{base}/jwks"),
            "userinfo_endpoint": format!("{base}/userinfo"),
        });
        answer(
            &issuer,
            "/.well-known/openid-configuration",
            ResponseTemplate::new(200).set_body_json(discovery),
        )
        .await;
        issuer
    }

    fn verifier(issuer: &MockServer, ages: KeyAges) -> OidcVerifier {
        let mut verifier = OidcVerifier::new(OidcPolicy {
            issuer: issuer.uri(),
            ..policy()
        })
        .unwrap();
        verifier.ages = ages;
        verifier
    }

    #[tokio::test]
    async fn signing_keys_are_taken_from_the_issuer_only() {
        let foreign_keys = signer();
        let foreign = MockServer::start().await;
        answer(&foreign, "/jwks", publishes(&foreign_keys)).await;
        let issuer = mock_issuer().await;
        let away = ResponseTemplate::new(302)
            .insert_header("location", format!("{}/jwks", foreign.uri()).as_str());
        answer(&issuer, "/jwks", away).await;
        let token = sign(
            &foreign_keys,
            &issuer.uri(),
            "https://api.example",
            "openid",
        );
        let verified = verifier(&issuer, KeyAges::default()).verify(&token).await;
        assert!(verified.is_err(), "{verified:?}");
        assert!(foreign.received_requests().await.unwrap().is_empty());

        let moved = mock_issuer().await;
        let within = ResponseTemplate::new(302).insert_header("location", "/keys");
        answer(&moved, "/jwks", within).await;
        answer(&moved, "/keys", publishes(issuer_keys())).await;
        let token = sign(issuer_keys(), &moved.uri(), "https://api.example", "openid");
        let verified = verifier(&moved, KeyAges::default()).verify(&token).await;
        assert!(verified.is_ok(), "{verified:?}");
    }

    #[tokio::test]
    async fn the_account_name_belongs_to_the_subject_of_the_token() {
        for (account, name) in [
            (
                serde_json::json!({"sub": "user-1", "preferred_username": "ada@id.example"}),
                Some("ada@id.example"),
            ),
            (
                serde_json::json!({"sub": "user-1", "preferred_username": "ada"}),
                Some("ada"),
            ),
            (
                serde_json::json!({"sub": "user-2", "preferred_username": "ada"}),
                None,
            ),
            (serde_json::json!({"preferred_username": "ada"}), None),
        ] {
            let issuer = mock_issuer().await;
            answer(&issuer, "/jwks", publishes(issuer_keys())).await;
            let info = ResponseTemplate::new(200).set_body_json(&account);
            answer(&issuer, "/userinfo", info).await;
            let mut body = claims(&issuer.uri(), "https://api.example", "openid");
            body.as_object_mut().unwrap().remove("preferred_username");
            let token = sign_claims(issuer_keys(), &body);
            let verified = verifier(&issuer, KeyAges::default()).verify(&token).await;
            let expected = name.map(|name| AccessSubject {
                subject: "user-1".into(),
                username: name.into(),
            });
            assert_eq!(verified.ok(), expected, "{account}");
        }
    }

    #[tokio::test]
    async fn old_keys_serve_through_a_short_outage_only() {
        let hour = Duration::from_secs(3600);
        for (outage, retry, accepted) in [
            (hour, Duration::ZERO, true),
            (hour, hour, true),
            (Duration::ZERO, Duration::ZERO, false),
            (Duration::ZERO, hour, false),
        ] {
            let issuer = mock_issuer().await;
            Mock::given(method("GET"))
                .and(path("/jwks"))
                .respond_with(publishes(issuer_keys()))
                .up_to_n_times(1)
                .mount(&issuer)
                .await;
            let verifier = verifier(
                &issuer,
                KeyAges {
                    fresh: Duration::ZERO,
                    outage,
                    retry,
                },
            );
            let token = sign(
                issuer_keys(),
                &issuer.uri(),
                "https://api.example",
                "openid",
            );
            assert!(verifier.verify(&token).await.is_ok());
            assert_eq!(
                verifier.verify(&token).await.is_ok(),
                accepted,
                "outage {outage:?}, retry {retry:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_unknown_key_id_does_not_hold_up_other_sign_ins() {
        let issuer = mock_issuer().await;
        Mock::given(method("GET"))
            .and(path("/jwks"))
            .respond_with(publishes(issuer_keys()))
            .up_to_n_times(1)
            .mount(&issuer)
            .await;
        let slow = publishes(issuer_keys()).set_delay(Duration::from_secs(60));
        answer(&issuer, "/jwks", slow).await;
        let verifier = std::sync::Arc::new(verifier(
            &issuer,
            KeyAges {
                retry: Duration::ZERO,
                ..KeyAges::default()
            },
        ));
        let body = claims(&issuer.uri(), "https://api.example", "openid");
        let good = sign_claims(issuer_keys(), &body);
        assert!(verifier.verify(&good).await.is_ok());

        let mut unknown = header();
        unknown.kid = Some("not-a-key".into());
        let unknown = sign_with_header(issuer_keys(), &unknown, &body);
        let refresh = tokio::spawn({
            let verifier = verifier.clone();
            async move { verifier.verify(&unknown).await }
        });
        // Once the second request for the keys is there, the refresh waits for
        // its answer.
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let requests = issuer.received_requests().await.unwrap();
                if requests.iter().filter(|r| r.url.path() == "/jwks").count() == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the refresh did not reach the issuer");
        let other = tokio::time::timeout(Duration::from_secs(5), verifier.verify(&good)).await;
        assert!(matches!(other, Ok(Ok(_))), "{other:?}");
        refresh.abort();
    }

    #[tokio::test]
    async fn read_capped_json_accepts_valid_oidc_document_within_cap() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

        let body = r#"{"preferred_username":"ada"}"#;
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
        let doc: AccountInfo = read_capped_json(resp, body.len())
            .await
            .expect("valid OIDC JSON at exact byte cap should succeed");
        assert_eq!(doc.preferred_username.as_deref(), Some("ada"));
    }

    #[tokio::test]
    async fn read_capped_json_rejects_oversized_content_length() {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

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
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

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
