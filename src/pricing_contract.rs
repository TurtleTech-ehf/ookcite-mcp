//! Single source of truth for OokCite public plan tiers, quotas, VAT-qualified
//! pricing labels, and signup URL.
//!
//! Both runtime help/contract surfaces and integration tests read from this
//! table so README updates, pricing qualifiers, and quota caps stay synchronized.

/// Canonical signup URL carrying OokCite MCP attribution context.
pub const OOKCITE_SIGNUP_URL: &str =
    "https://my.turtletech.us/signup?service=ookcite&source=ookcite_mcp";

/// Anonymous daily lookup cap.
pub const ANON_DAILY_LOOKUPS: u32 = 20;

/// Free-account daily lookup cap.
pub const FREE_DAILY_LOOKUPS: u32 = 60;

/// One row of the public plan comparison table in `README.md` and `npm/README.md`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PublicPlanRow {
    pub tier: &'static str,
    pub price: &'static str,
    /// `Lookups/day`: the daily cap.
    pub daily_lookups: &'static str,
    /// `API calls/month`: the calls the plan includes. Purchased calls come on
    /// top of them, so the daily cap can be the larger number.
    pub monthly_lookups: &'static str,
    pub collections: &'static str,
    pub entries_per_collection: &'static str,
}

impl PublicPlanRow {
    pub const fn cells(&self) -> [&'static str; 6] {
        [
            self.tier,
            self.price,
            self.daily_lookups,
            self.monthly_lookups,
            self.collections,
            self.entries_per_collection,
        ]
    }
}

/// Authoritative public plan table. Paid monthly prices carry the `excl. VAT`
/// qualifier so net figures are never published unqualified.
pub const PUBLIC_PLANS: &[PublicPlanRow] = &[
    PublicPlanRow {
        tier: "Anonymous",
        price: "Free",
        daily_lookups: "20",
        monthly_lookups: "--",
        collections: "0",
        entries_per_collection: "--",
    },
    PublicPlanRow {
        tier: "Free",
        price: "Free",
        daily_lookups: "60",
        monthly_lookups: "--",
        collections: "4",
        entries_per_collection: "200",
    },
    PublicPlanRow {
        tier: "Academic",
        price: "EUR 4/mo excl. VAT",
        daily_lookups: "20,000",
        monthly_lookups: "10,000",
        collections: "10",
        entries_per_collection: "1,000",
    },
    PublicPlanRow {
        tier: "Business",
        price: "EUR 10/mo excl. VAT",
        daily_lookups: "20,000",
        monthly_lookups: "40,000",
        collections: "20",
        entries_per_collection: "4,000",
    },
];

/// Inline prose summary for paid plans, used in README and contract assertions.
pub const ACADEMIC_INLINE_PRICE: &str = "Academic (EUR 4/mo excl. VAT)";
pub const BUSINESS_INLINE_PRICE: &str = "Business (EUR 10/mo excl. VAT)";

/// Legacy/stale claims forbidden from all public docs and CLI help text.
pub const FORBIDDEN_STALE_CLAIMS: &[&str] = &[
    "10 lookups/day",
    "30 lookups/day",
    "30/day with a free account",
    "~10/day anonymous",
    "IP daily limit ~10",
    "$4/month",
    "$12/month",
];
