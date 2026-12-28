//! Project supplied bibliography data onto the fields needed for printing.
//! Every identifier used for ordering is local to one request.
use super::{wire, MAX_REQUEST};
use anyhow::{ensure, Result};
use serde_json::Value;

struct Budget(usize);

impl Budget {
    fn text<'a>(&mut self, value: &'a Value) -> Result<&'a str> {
        let s = value.as_str().unwrap_or("").trim();
        ensure!(
            s.len() <= self.0 && !s.contains('\0'),
            "invalid or oversized bibliography field"
        );
        self.0 -= s.len();
        Ok(s)
    }
}

fn people<'a>(
    value: &Value,
    budget: &mut Budget,
    init: impl FnOnce(u32) -> capnp::struct_list::Builder<'a, wire::name::Owned>,
) -> Result<()> {
    let Some(people) = value.as_array().filter(|v| !v.is_empty()) else {
        return Ok(());
    };
    ensure!(people.len() <= 1024, "too many contributors");
    let mut list = init(people.len() as u32);
    for (index, person) in people.iter().enumerate() {
        let mut p = list.reborrow().get(index as u32);
        let family = budget.text(&person["family"])?;
        let given = budget.text(&person["given"])?;
        let literal = budget.text(if person.is_string() {
            person
        } else {
            &person["literal"]
        })?;
        ensure!(
            !family.is_empty() || !given.is_empty() || !literal.is_empty(),
            "empty contributor"
        );
        if !family.is_empty() {
            p.set_family(family);
        }
        if !given.is_empty() {
            p.set_given(given);
        }
        if !literal.is_empty() {
            p.set_literal(literal);
        }
        if person["prefix"].is_string() {
            p.set_prefix(budget.text(&person["prefix"])?);
        }
        if person["suffix"].is_string() {
            p.set_suffix(budget.text(&person["suffix"])?);
        }
        if person["orcid"].is_string() {
            p.set_orcid(budget.text(&person["orcid"])?);
        }
    }
    Ok(())
}

pub(super) fn records(
    mut dest: capnp::struct_list::Builder<'_, wire::draft::Owned>,
    items: &[Value],
) -> Result<()> {
    let mut budget = Budget(MAX_REQUEST);
    for (i, m) in items.iter().enumerate() {
        ensure!(m.is_object(), "expected a bibliographic record");
        let mut draft = dest.reborrow().get(i as u32);
        let id = format!("local:{i}");
        draft.set_id(id.as_str());
        let date = &m["date"];
        let year = date["year"]
            .as_i64()
            .or_else(|| m["year"].as_i64())
            .unwrap_or_default();
        let month = date["month"].as_u64().unwrap_or_default();
        let day = date["day"].as_u64().unwrap_or_default();
        ensure!(
            month <= 12 && day <= 31 && (day == 0 || month > 0),
            "invalid date"
        );
        if year != 0 && !(1..=9999).contains(&year) {
            draft.set_start_year(year.try_into()?);
        }
        for (field, value) in [
            ("number", &m["number"]),
            ("howpublished", &m["howpublished"]),
            ("date_text", &m["date_text"]),
        ] {
            let v = budget.text(value)?;
            if !v.is_empty() {
                match field {
                    "number" => draft.set_number(v),
                    "howpublished" => draft.set_howpublished(v),
                    _ => draft.set_date_text(v),
                }
            }
        }
        let mut e = draft.init_edition();
        e.set_key(id.as_str());
        e.set_revision(1);
        if (1..=9999).contains(&year) {
            e.set_year(year as u16);
            e.set_month(month as u8);
            e.set_day(day as u8);
        }
        let typ = &m["entry_type"];
        let kind = budget
            .text(if typ.is_object() { &typ["Other"] } else { typ })?
            .to_ascii_lowercase();
        e.set_kind(if kind.is_empty() {
            "article"
        } else {
            kind.as_str()
        });
        macro_rules! field {
            ($setter:ident, $name:literal) => {
                if let Some(v) = m.get($name).filter(|v| !v.is_null()) {
                    let number;
                    let text = if v.is_number() {
                        number = v.to_string();
                        number.as_str()
                    } else {
                        budget.text(v)?
                    };
                    if !text.is_empty() {
                        e.$setter(text);
                    }
                }
            };
        }
        field!(set_title, "title");
        field!(set_venue, "journal");
        field!(set_container, "booktitle");
        field!(set_publisher, "publisher");
        field!(set_volume, "volume");
        field!(set_issue, "issue");
        field!(set_printing, "edition");
        field!(set_series, "series");
        field!(set_chapter, "chapter");
        field!(set_language, "language");
        field!(set_version, "version");
        field!(set_institution, "institution");
        field!(set_url, "url");
        if m["eid"].as_str().is_some_and(|v| !v.trim().is_empty()) || m["eid"].is_number() {
            field!(set_article, "eid");
        } else {
            field!(set_pages, "pages");
        }
        people(&m["authors"], &mut budget, |n| e.reborrow().init_authors(n))?;
        people(&m["editors"], &mut budget, |n| e.reborrow().init_editors(n))?;
        let mut ids = Vec::new();
        for name in ["doi", "isbn", "container_isbn", "issn", "pmid", "arxiv"] {
            let value = budget.text(&m[name])?;
            if value.is_empty() {
                continue;
            }
            let scheme = match name {
                "container_isbn" => "container-isbn",
                "isbn" if kind != "book" => "container-isbn",
                other => other,
            };
            ensure!(value.len() <= 512, "oversized identifier");
            if !ids.contains(&(scheme, value)) {
                ids.push((scheme, value));
            }
        }
        if !ids.is_empty() {
            let mut targets = e.init_ids(ids.len() as u32);
            for (j, (scheme, value)) in ids.into_iter().enumerate() {
                let mut p = targets.reborrow().get(j as u32);
                p.set_scheme(scheme);
                p.set_value(value);
            }
        }
    }
    Ok(())
}
