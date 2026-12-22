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

/// Negations, written without the apostrophe of a contraction.
const NEGATIONS: &[&str] = &[
    "not", "no", "never", "without", "neither", "nor", "hardly", "cannot", "cant", "dont",
    "doesnt", "didnt", "isnt", "arent", "wasnt", "werent", "hasnt", "havent", "wont", "wouldnt",
    "couldnt", "shouldnt",
];

/// Classify the citation stance/intent of a reference context snippet.
///
/// A negated cue counts as the opposite stance: `not consistent with` is
/// contrasting, `does not contradict` is supporting. A negated methodological
/// cue is no cue.
pub fn classify_citation_stance(context: &str) -> StanceAssessment {
    let text = context.to_ascii_lowercase().replace(['\'', '\u{2019}'], "");
    for (cues, negated, stance) in [
        (CONTRASTING_CUES, false, CitationStance::Contrasting),
        (SUPPORTING_CUES, true, CitationStance::Contrasting),
        (SUPPORTING_CUES, false, CitationStance::Supporting),
        (CONTRASTING_CUES, true, CitationStance::Supporting),
        (METHODOLOGICAL_CUES, false, CitationStance::Methodological),
    ] {
        if let Some(cue) = find_cue(&text, cues, negated) {
            return StanceAssessment {
                stance,
                cue: Some(cue.to_string()),
            };
        }
    }
    StanceAssessment {
        stance: CitationStance::Mentioning,
        cue: None,
    }
}

/// The first cue that starts a word somewhere in `text` and is negated there,
/// or is not, as asked.
fn find_cue<'a>(text: &str, cues: &[&'a str], negated: bool) -> Option<&'a str> {
    cues.iter().copied().find(|&cue| {
        text.match_indices(cue).any(|(at, _)| {
            let before = &text[..at];
            !before.ends_with(char::is_alphanumeric) && is_negated(before) == negated
        })
    })
}

/// Whether the words before a cue negate it, as in `has not yet been confirmed`.
fn is_negated(before: &str) -> bool {
    before
        .split_whitespace()
        .rev()
        .take_while(|word| !word.ends_with(['.', ';', ':', '!', '?']))
        .map(|word| word.trim_matches(|c: char| !c.is_alphanumeric()))
        .find(|word| !keeps_negation(word))
        .is_some_and(|word| NEGATIONS.contains(&word))
}

/// Words that may stand between a negation and its cue.
fn keeps_negation(word: &str) -> bool {
    matches!(
        word,
        "be" | "been" | "being" | "yet" | "longer" | "always" | "quite"
    ) || (word.ends_with("ly") && !matches!(word, "only" | "hardly"))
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

    #[test]
    fn a_negated_cue_counts_as_the_opposite_stance() {
        for (context, stance) in [
            (
                "The measurements are not consistent with Smith (2024).",
                CitationStance::Contrasting,
            ),
            (
                "The shift has not yet been independently confirmed.",
                CitationStance::Contrasting,
            ),
            (
                "The barrier couldn\u{2019}t be reproduced.",
                CitationStance::Contrasting,
            ),
            (
                "This does not contradict Doe (2022).",
                CitationStance::Supporting,
            ),
            (
                "The spectra aren't inconsistent with the model.",
                CitationStance::Supporting,
            ),
            (
                "We are not using the algorithm of Jonsson.",
                CitationStance::Mentioning,
            ),
        ] {
            assert_eq!(
                classify_citation_stance(context).stance,
                stance,
                "{context}"
            );
        }
    }

    #[test]
    fn a_negation_of_something_else_leaves_the_cue_alone() {
        for (context, stance) in [
            (
                "The result is not only consistent with Smith.",
                CitationStance::Supporting,
            ),
            (
                "Whether it holds in general is not clear. Consistent with Smith, the rate falls.",
                CitationStance::Supporting,
            ),
            (
                "The spectra are inconsistent with the model.",
                CitationStance::Contrasting,
            ),
        ] {
            assert_eq!(
                classify_citation_stance(context).stance,
                stance,
                "{context}"
            );
        }
    }

    #[test]
    fn a_cue_inside_a_longer_word_is_no_cue() {
        for context in [
            "The assignment remains unconfirmed.",
            "The new data invalidates the assumption of Smith.",
        ] {
            assert_eq!(
                classify_citation_stance(context).stance,
                CitationStance::Mentioning,
                "{context}"
            );
        }
    }
}
