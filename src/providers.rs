//! Crossref, DataCite, Zenodo, and the DOI handle API.
//!
//! [`ProviderBases::from_env`] is read once when the server starts.
//! `OOKCITE_PROVIDERS=off` leaves the set empty, so a lookup talks only
//! to the OokCite API. Each base variable replaces one production host.

use url::Url;

pub const CROSSREF: &str = "https://api.crossref.org";
pub const DATACITE: &str = "https://api.datacite.org";
pub const ZENODO: &str = "https://zenodo.org/api";
pub const HANDLES: &str = "https://doi.org/api";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderBases {
    pub crossref: String,
    pub datacite: String,
    pub zenodo: String,
    pub handles: String,
}

impl ProviderBases {
    pub fn production() -> Self {
        Self {
            crossref: CROSSREF.into(),
            datacite: DATACITE.into(),
            zenodo: ZENODO.into(),
            handles: HANDLES.into(),
        }
    }

    #[cfg(any(test, feature = "demo-mock"))]
    pub fn shared(base: impl Into<String>) -> Self {
        let base = trim_base(&base.into());
        Self {
            crossref: base.clone(),
            datacite: base.clone(),
            zenodo: base.clone(),
            handles: base,
        }
    }

    pub fn hosts(&self) -> Vec<String> {
        [&self.crossref, &self.datacite, &self.zenodo, &self.handles]
            .into_iter()
            .filter_map(|base| Url::parse(base).ok())
            .filter_map(|url| url.host_str().map(|host| host.to_ascii_lowercase()))
            .collect()
    }

    #[cfg(test)]
    pub fn test_origins(&self) -> Vec<crate::constants::TestProviderOrigin> {
        [&self.crossref, &self.datacite, &self.zenodo, &self.handles]
            .into_iter()
            .map(|base| crate::constants::TestProviderOrigin::parse(base))
            .collect()
    }

    /// Live bases, or `None` when providers are switched off.
    ///
    /// `off`, `none`, `disabled`, `0`, `false`, and `no` all switch them
    /// off. An empty value, or any other value, keeps them on. A base
    /// variable is ignored while they are off.
    pub fn from_env() -> Option<Self> {
        if !providers_enabled() {
            return None;
        }
        let mut bases = Self::production();
        apply_override(&mut bases.crossref, "OOKCITE_CROSSREF_API");
        apply_override(&mut bases.datacite, "OOKCITE_DATACITE_API");
        apply_override(&mut bases.zenodo, "OOKCITE_ZENODO_API");
        apply_override(&mut bases.handles, "OOKCITE_DOI_API");
        Some(bases)
    }

    pub fn is_production(&self) -> bool {
        self == &Self::production()
    }
}

pub fn providers_enabled() -> bool {
    match std::env::var("OOKCITE_PROVIDERS") {
        Ok(raw) => {
            let value = raw.trim().to_ascii_lowercase();
            if value.is_empty() {
                true
            } else {
                !matches!(
                    value.as_str(),
                    "off" | "none" | "disabled" | "0" | "false" | "no"
                )
            }
        }
        Err(_) => true,
    }
}

/// One line for `doctor`. Userinfo is dropped so a base URL cannot echo a
/// password into the report.
pub fn summary_line() -> String {
    match ProviderBases::from_env() {
        None => "providers: off (Crossref, DataCite, Zenodo, and doi.org are not called)".into(),
        Some(bases) if bases.is_production() => {
            "providers: live (Crossref, DataCite, Zenodo, doi.org)".into()
        }
        Some(bases) => format!(
            "providers: crossref {c}; datacite {d}; zenodo {z}; doi {h}",
            c = display_base(&bases.crossref),
            d = display_base(&bases.datacite),
            z = display_base(&bases.zenodo),
            h = display_base(&bases.handles),
        ),
    }
}

fn apply_override(slot: &mut String, key: &str) {
    let Ok(raw) = std::env::var(key) else {
        return;
    };
    let value = trim_base(&raw);
    if !value.is_empty() {
        *slot = value;
    }
}

fn trim_base(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

/// A provider address for the status line: scheme, host, port and path. The
/// user name, the password and the query can be secret, and a value that is no
/// `http` address can be one as a whole.
pub fn display_base(base: &str) -> String {
    let address = Url::parse(base)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"));
    let Some(mut url) = address else {
        return "(not an http address)".into();
    };
    let _ = url.set_password(None);
    let _ = url.set_username("");
    url.set_query(None);
    url.set_fragment(None);
    trim_base(url.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_base_drops_userinfo() {
        let shown = display_base("http://user:secret@127.0.0.1:9/crossref/");
        assert_eq!(shown, "http://127.0.0.1:9/crossref");
        assert!(!shown.contains("secret"));
        assert!(!shown.contains("user"));
    }

    #[test]
    fn display_base_shows_nothing_that_can_be_a_secret() {
        for (base, shown) in [
            ("https://api.example.org/", "https://api.example.org"),
            (
                "https://api.example.org/works?api_key=secret#secret",
                "https://api.example.org/works",
            ),
            ("user:secret@api.example.org/works", "(not an http address)"),
            ("secret@api.example.org", "(not an http address)"),
            ("api.example.org?api_key=secret", "(not an http address)"),
        ] {
            assert_eq!(display_base(base), shown);
        }
    }
}
