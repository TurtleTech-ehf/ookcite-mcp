//! BibTeX name lists: von, last, jr, and first, in that order.
//!
//! A token is a von token when its first letter at brace level 0 is
//! lowercase. `De` and `Le` start with a capital, so they stay in the last
//! name. A name wrapped in one brace group is one organisation and is not
//! split. Braces and LaTeX commands are copied through; nothing here turns
//! `{\o}` or `\'{e}` into a Unicode letter or an ASCII substitute.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BibName {
    pub first: String,
    pub von: String,
    pub last: String,
    pub jr: String,
    pub literal: bool,
}

pub fn parse_list(value: &str) -> Vec<BibName> {
    parse_names(value).0
}

/// Parsed names, and an error when a `}` had no matching `{`.
/// Depth is clamped at zero, so the extra brace does not glue the tokens together.
pub fn parse_names(value: &str) -> (Vec<BibName>, Option<String>) {
    let mut error = None;
    let names = split_and(value, &mut error)
        .into_iter()
        .map(|name| parse_name(name.trim(), &mut error))
        .filter(|name| !name.last.is_empty() || !name.first.is_empty())
        .collect();
    (names, error)
}

#[cfg(test)]
pub fn format_list(names: &[BibName]) -> String {
    names
        .iter()
        .map(format_name)
        .filter(|name| !name.is_empty())
        .collect::<Vec<_>>()
        .join(" and ")
}

/// `von last, jr, first`. Empty parts are left out. A literal is one brace group.
pub fn format_parts(von: &str, last: &str, jr: &str, first: &str) -> String {
    format_name(&BibName {
        first: first.trim().to_string(),
        von: von.trim().to_string(),
        last: last.trim().to_string(),
        jr: jr.trim().to_string(),
        literal: false,
    })
}

pub fn format_name(name: &BibName) -> String {
    if name.literal {
        return format!("{{{}}}", name.last.trim());
    }
    let von = one_part(&name.von);
    let last = one_part(&name.last);
    let jr = one_part(&name.jr);
    let first = one_part(&name.first);
    let head = if von.is_empty() {
        last
    } else {
        format!("{von} {last}")
    };
    match (jr.is_empty(), first.is_empty()) {
        (true, true) => head,
        (true, false) => format!("{head}, {first}"),
        (false, true) => format!("{head}, {jr}"),
        (false, false) => format!("{head}, {jr}, {first}"),
    }
}

/// `part` in braces when it has the word `and` outside of braces, where
/// BibTeX reads the start of the next name.
fn one_part(part: &str) -> String {
    let part = part.trim();
    let splits = tokens(part, &mut None)
        .iter()
        .any(|token| token.eq_ignore_ascii_case("and"));
    if splits {
        format!("{{{part}}}")
    } else {
        part.to_string()
    }
}

fn parse_name(name: &str, error: &mut Option<String>) -> BibName {
    let name = name.trim().trim_end_matches(',').trim();
    if let Some(inner) = whole_brace_group(name, error) {
        return BibName {
            first: String::new(),
            von: String::new(),
            last: inner,
            jr: String::new(),
            literal: true,
        };
    }
    let parts = split_commas(name, error);
    match parts.len() {
        0 => BibName {
            first: String::new(),
            von: String::new(),
            last: String::new(),
            jr: String::new(),
            literal: false,
        },
        1 => split_first_von_last(&parts[0], error),
        2 => {
            let (von, last) = split_von_last(&parts[0], error);
            BibName {
                first: parts[1].trim().to_string(),
                von,
                last,
                jr: String::new(),
                literal: false,
            }
        }
        _ => {
            let (von, last) = split_von_last(&parts[0], error);
            let jr = parts[1..parts.len() - 1]
                .iter()
                .map(|part| part.trim())
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            BibName {
                first: parts[parts.len() - 1].trim().to_string(),
                von,
                last,
                jr,
                literal: false,
            }
        }
    }
}

/// No comma: first, then von, then last. The last token stays in the last name.
fn split_first_von_last(value: &str, error: &mut Option<String>) -> BibName {
    let tokens = tokens(value, error);
    if tokens.is_empty() {
        return BibName {
            first: String::new(),
            von: String::new(),
            last: String::new(),
            jr: String::new(),
            literal: false,
        };
    }
    let last_index = tokens.len() - 1;
    let von_at = tokens
        .iter()
        .enumerate()
        .take(last_index)
        .find(|(_, token)| is_von(token, error))
        .map(|(index, _)| index);
    let Some(von_at) = von_at else {
        return BibName {
            first: String::new(),
            von: String::new(),
            last: tokens.join(" "),
            jr: String::new(),
            literal: false,
        };
    };
    let mut von_end = von_at;
    while von_end < last_index && is_von(&tokens[von_end], error) {
        von_end += 1;
    }
    BibName {
        first: tokens[..von_at].join(" "),
        von: tokens[von_at..von_end].join(" "),
        last: tokens[von_end..].join(" "),
        jr: String::new(),
        literal: false,
    }
}

/// The part before a comma is von plus last. Von is only the leading run.
/// The last token stays in the last name even when it is lowercase.
fn split_von_last(value: &str, error: &mut Option<String>) -> (String, String) {
    let tokens = tokens(value, error);
    if tokens.is_empty() {
        return (String::new(), String::new());
    }
    let last_index = tokens.len() - 1;
    let mut von_end = 0;
    while von_end < last_index && is_von(&tokens[von_end], error) {
        von_end += 1;
    }
    (tokens[..von_end].join(" "), tokens[von_end..].join(" "))
}

fn tokens(value: &str, error: &mut Option<String>) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut depth: i32 = 0;
    for ch in value.chars() {
        match ch {
            '{' => {
                depth += 1;
                current.push(ch);
            }
            '}' => {
                close_brace(&mut depth, error);
                current.push(ch);
            }
            ch if ch.is_whitespace() && depth == 0 => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            ch => current.push(ch),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn is_von(token: &str, error: &mut Option<String>) -> bool {
    let mut depth: i32 = 0;
    for ch in token.chars() {
        match ch {
            '{' => depth += 1,
            '}' => {
                close_brace(&mut depth, error);
            }
            ch if depth == 0 && ch.is_alphabetic() => return ch.is_lowercase(),
            _ => {}
        }
    }
    false
}

fn close_brace(depth: &mut i32, error: &mut Option<String>) {
    if *depth == 0 {
        if error.is_none() {
            *error = Some("unmatched '}' in a BibTeX name".into());
        }
    } else {
        *depth -= 1;
    }
}

fn whole_brace_group(value: &str, error: &mut Option<String>) -> Option<String> {
    let chars: Vec<char> = value.chars().collect();
    if chars.first() != Some(&'{') {
        return None;
    }
    let mut depth: i32 = 0;
    let mut closed = None;
    for (index, ch) in chars.iter().enumerate() {
        match ch {
            '{' => depth += 1,
            '}' => {
                close_brace(&mut depth, error);
                if depth == 0 {
                    closed = Some(index);
                    break;
                }
            }
            _ => {}
        }
    }
    let closed = closed?;
    if chars[closed + 1..].iter().any(|ch| !ch.is_whitespace()) {
        return None;
    }
    let inner: String = chars[1..closed].iter().collect();
    let inner = inner.trim();
    if inner.is_empty() {
        None
    } else {
        Some(inner.to_string())
    }
}

fn split_and(value: &str, error: &mut Option<String>) -> Vec<String> {
    split_on(value, " and ", error)
}

fn split_commas(value: &str, error: &mut Option<String>) -> Vec<String> {
    split_on(value, ",", error)
        .into_iter()
        .map(|part| part.trim().to_string())
        .filter(|part| !part.is_empty())
        .collect()
}

fn split_on(value: &str, needle: &str, error: &mut Option<String>) -> Vec<String> {
    let chars: Vec<char> = value.chars().collect();
    let needle: Vec<char> = needle.chars().collect();
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth: i32 = 0;
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '{' => depth += 1,
            '}' => {
                close_brace(&mut depth, error);
            }
            _ if depth == 0 && chars[index..].starts_with(&needle) => {
                parts.push(chars[start..index].iter().collect());
                index += needle.len();
                start = index;
                continue;
            }
            _ => {}
        }
        index += 1;
    }
    parts.push(chars[start..].iter().collect());
    parts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(name: &str) {
        let formatted = format_list(&parse_list(name));
        assert_eq!(formatted, name, "parse/format changed the name");
    }

    #[test]
    fn particles_and_junior_round_trip() {
        round_trip("van der Spoel, David");
        round_trip("de Buyl, Pierre");
        round_trip("in 't Veld, Pieter J.");
        round_trip("Steele, Jr., Guy L.");
        round_trip("van Mourik, Tanja");
        round_trip("de Graaf, Joost");
        round_trip("van der Walt, Stéfan J.");
        round_trip("de Gironcoli, Stefano");
        round_trip("da Silva Santos, Luiz Bonino");
        round_trip("{'t Hoen}, Peter A. C.");
    }

    #[test]
    fn capitalised_de_and_le_stay_in_the_last_name() {
        round_trip("De Souza, Roger A.");
        round_trip("Le Roux, Nicolas");
        let parsed = parse_list("De Souza, Roger A.");
        assert_eq!(parsed[0].von, "");
        assert_eq!(parsed[0].last, "De Souza");
        assert_eq!(parsed[0].first, "Roger A.");
        assert_ne!(format_list(&parsed), "Souza, Roger A. De");
        let roux = parse_list("Le Roux, Nicolas");
        assert_eq!(roux[0].last, "Le Roux");
        assert_ne!(format_list(&roux), "Roux, Nicolas Le");
    }

    #[test]
    fn a_moved_particle_is_emitted_in_bibtex_order() {
        let formatted = format_parts("De", "Souza", "", "Roger A.");
        assert_eq!(formatted, "De Souza, Roger A.");
        assert_ne!(formatted, "Souza, Roger A. De");
        assert_eq!(
            format_parts("van der", "Spoel", "", "David"),
            "van der Spoel, David"
        );
        assert_eq!(
            format_parts("", "Steele", "Jr.", "Guy L."),
            "Steele, Jr., Guy L."
        );
    }

    #[test]
    fn the_word_and_does_not_end_a_name() {
        assert_eq!(
            format_parts("", "Lopez and Smith", "", "A."),
            "{Lopez and Smith}, A."
        );
        assert_eq!(
            format_parts("", "Pell", "", "Ada AND Bo"),
            "Pell, {Ada AND Bo}"
        );
        assert_eq!(
            format_parts("", "Food and Agriculture Organization", "", ""),
            "{Food and Agriculture Organization}"
        );
        // Already one group, or only a part of a longer word.
        assert_eq!(
            format_parts("", "{Lopez and Smith}", "", "A."),
            "{Lopez and Smith}, A."
        );
        assert_eq!(format_parts("", "Anderson", "", "Sandy"), "Anderson, Sandy");
    }

    #[test]
    fn latex_accents_stay_byte_for_byte() {
        round_trip("S{\\o}rensen, M. R.");
        round_trip("B{\\'e}land, Laurent K.");
        round_trip("Pober{\\v{z}}nik, Matic");
        round_trip("H{\\'e}meryck, Anne");
        round_trip("J{\\'o}nsson, Hannes");
        round_trip("Gra{\\v{z}}ulis, Saulius");
        let parsed = parse_list("S{\\o}rensen, M. R.");
        assert_eq!(parsed[0].last, "S{\\o}rensen");
        assert!(!format_list(&parsed).contains("So/rensen"));
        assert!(!format_list(&parsed).contains('ø'));
        let long = parse_list("B{\\'e}land, Laurent Karim");
        assert_eq!(long[0].first, "Laurent Karim");
        assert_eq!(format_name(&long[0]), "B{\\'e}land, Laurent Karim");
    }

    #[test]
    fn a_braced_organisation_is_one_author() {
        round_trip("{JCGM committee}");
        round_trip("{Joint Committee for Guides in Metrology}");
        round_trip("{IEEE Computer Society}");
        round_trip("{LAMMPS developers}");
        let parsed = parse_list("{Joint Committee for Guides in Metrology}");
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].literal);
        assert_eq!(parsed[0].last, "Joint Committee for Guides in Metrology");
        let mixed = parse_list("{Zarr Developers} and van der Walt, St{\\'e}fan J.");
        assert_eq!(mixed.len(), 2);
        assert!(mixed[0].literal);
        assert_eq!(mixed[1].von, "van der");
        assert_eq!(mixed[1].last, "Walt");
    }

    #[test]
    fn and_inside_braces_does_not_split_the_name() {
        let parsed = parse_list("{National Institute of Standards and Technology}");
        assert_eq!(parsed.len(), 1);
        assert!(parsed[0].literal);
    }

    #[test]
    fn an_unmatched_brace_is_clamped_and_reported() {
        let (names, error) = parse_names("van der} Spoel, David");
        assert_eq!(error.as_deref(), Some("unmatched '}' in a BibTeX name"));
        assert_eq!(names.len(), 1);
        assert_eq!(names[0].last, "Spoel");
        assert_eq!(names[0].first, "David");
        assert!(names[0].von.starts_with("van der"), "{}", names[0].von);
        let (balanced, none) = parse_names("van der Spoel, David");
        assert!(none.is_none());
        assert_eq!(balanced[0].von, "van der");
        assert_eq!(balanced[0].last, "Spoel");
    }
}
