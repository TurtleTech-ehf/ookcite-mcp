//! Deterministic citation intent / stance extraction for `verify_references`
//! and bibliography audit reports (`supporting`, `contrasting`, `methodological`,
//! `mentioning`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CitationStance {
    Supporting,
    Contrasting,
    Methodological,
    Mentioning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StanceAssessment {
    pub stance: CitationStance,
    pub cue: Option<String>,
}

const CONTRASTING_CUES: &[&str] = &[
    "contrary to",
    "in contrast to",
    "fails to replicate",
    "failed to reproduce",
    "contradicts",
    "contradict",
    "refutes",
    "refuted",
    "disagrees with",
    "inconsistent with",
    "challenges the claim",
];

const SUPPORTING_CUES: &[&str] = &[
    "consistent with",
    "in agreement with",
    "corroborates",
    "corroborate",
    "confirms",
    "confirmed",
    "replicates",
    "reproduced",
    "validates",
    "supports the",
    "aligns with",
];

const METHODOLOGICAL_CUES: &[&str] = &[
    "following the method",
    "using the algorithm",
    "as implemented in",
    "adapted from",
    "protocol of",
    "computed via",
    "measured using",
    "dataset from",
    "benchmark of",
];

/// Classify the citation stance/intent of a reference context snippet.
pub fn classify_citation_stance(context: &str) -> StanceAssessment {
    let lower = context.to_ascii_lowercase();
    for &cue in CONTRASTING_CUES {
        if lower.contains(cue) {
            return StanceAssessment {
                stance: CitationStance::Contrasting,
                cue: Some(cue.to_string()),
            };
        }
    }
    for &cue in SUPPORTING_CUES {
        if lower.contains(cue) {
            return StanceAssessment {
                stance: CitationStance::Supporting,
                cue: Some(cue.to_string()),
            };
        }
    }
    for &cue in METHODOLOGICAL_CUES {
        if lower.contains(cue) {
            return StanceAssessment {
                stance: CitationStance::Methodological,
                cue: Some(cue.to_string()),
            };
        }
    }
    StanceAssessment {
        stance: CitationStance::Mentioning,
        cue: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_supporting_contrasting_methodological_and_mentioning() {
        assert_eq!(
            classify_citation_stance("Our measurements are consistent with Smith (2024).").stance,
            CitationStance::Supporting
        );
        assert_eq!(
            classify_citation_stance("Contrary to Doe (2022), no barrier lowering was observed.")
                .stance,
            CitationStance::Contrasting
        );
        assert_eq!(
            classify_citation_stance("Energies were computed via the protocol of Jonsson.").stance,
            CitationStance::Methodological
        );
        assert_eq!(
            classify_citation_stance("See also recent surveys.").stance,
            CitationStance::Mentioning
        );
    }
}
