//! Startup probes: API key validation and update check.

use serde::Deserialize;

use ookcite_mcp::endpoints;

use crate::constants::{ANON_DAILY_LOOKUPS, API};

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

pub async fn validate_auth() {
    let api_key = match std::env::var("OOKCITE_API_KEY") {
        Ok(k) if !k.is_empty() => k,
        _ => {
            eprintln!(
                "ookcite-mcp: anonymous mode ({ANON_DAILY_LOOKUPS} lookups/day). \
                 Set OOKCITE_API_KEY for more."
            );
            return;
        }
    };

    let client = match crate::constants::build_api_client(5, reqwest::header::HeaderMap::new()) {
        Ok(client) => client,
        Err(err) => {
            eprintln!("ookcite-mcp: WARNING: could not build HTTP client: {err}");
            return;
        }
    };
    let resp = client
        .get(endpoints::ME.url(API, &[]))
        .header("origin", "https://ookcite.turtletech.us")
        .header("authorization", format!("Bearer {api_key}"))
        .send()
        .await;

    match resp {
        Ok(r) if r.status().is_success() => match r.json::<MeResponse>().await {
            Ok(me) if me.authenticated => {
                if crate::constants::is_unlimited_limit(me.lookups_limit) {
                    eprintln!("ookcite-mcp: {} plan, unlimited lookups", me.plan);
                } else {
                    eprintln!(
                        "ookcite-mcp: {} plan, {}/{} lookups remaining",
                        me.plan, me.lookups_remaining, me.lookups_limit
                    );
                }
            }
            _ => {
                eprintln!("ookcite-mcp: WARNING: API key not recognized");
            }
        },
        _ => {
            eprintln!("ookcite-mcp: WARNING: could not reach API for key validation");
        }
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
        Ok(r) if r.status().is_success() => r
            .json::<NpmPackage>()
            .await
            .ok()
            .and_then(|p| p.dist_tags.get("latest").cloned()),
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
    use super::*;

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
}
