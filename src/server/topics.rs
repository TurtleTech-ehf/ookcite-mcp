//! Describe the set of records the reader can actually inspect.
use super::{
    exchange::{self, Use},
    EnhancedSearchArgs, Server,
};
use crate::http_error::one_line;
use crate::resolve_helpers::format_author_list;
use ookcite_mcp::citation_capnp::{Intent, Outcome};
use ookcite_mcp::citations::{Answer, Call, Filters, Query};
use std::collections::{BTreeMap, BTreeSet};

fn field(value: &Option<String>) -> &str {
    value.as_deref().unwrap_or_default().trim()
}

fn call(args: &EnhancedSearchArgs) -> anyhow::Result<Call> {
    let newest = match field(&args.sort).to_ascii_lowercase().as_str() {
        "" | "relevance" => false,
        "date" => true,
        other => anyhow::bail!("sort must be \"relevance\" or \"date\", not {other:?}."),
    };
    anyhow::ensure!(args.offset <= 1000, "offset must be between 0 and 1000");
    anyhow::ensure!(
        (1..=50).contains(&args.limit),
        "limit must be between 1 and 50"
    );
    let mut query = Query::new(Intent::Topic, args.q.trim());
    let filters = Filters {
        created_after: field(&args.created_after),
        published_after: field(&args.published_after),
        container: field(&args.container),
        doi_prefix: field(&args.doi_prefix).trim_end_matches('/'),
        offset: args.offset as u16,
        newest,
    };
    if newest
        || args.offset > 0
        || [
            filters.created_after,
            filters.published_after,
            filters.container,
            filters.doi_prefix,
        ]
        .iter()
        .any(|s| !s.is_empty())
    {
        query.filters = Some(filters);
    }
    Call::search(&query, args.limit as u16, "")
}

impl Server {
    pub(super) async fn find_topics(&self, args: EnhancedSearchArgs) -> String {
        match self.answer(call(&args), Use::Read("Enhanced search")).await {
            Ok(page) => render(&page, &args),
            Err(error) => error,
        }
    }
}

fn names(counts: BTreeMap<String, usize>) -> String {
    let mut pairs: Vec<_> = counts.into_iter().collect();
    pairs.sort_by(|(_, l), (_, r)| r.cmp(l));
    if pairs.is_empty() {
        return "unknown".into();
    }
    pairs
        .iter()
        .take(20)
        .map(|(a, n)| format!("{a} ({n})"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn render(page: &Answer, args: &EnhancedSearchArgs) -> String {
    let Some(row) = page.rows.first() else {
        return exchange::no_results(page);
    };
    if row.candidates.is_empty() {
        return exchange::no_results(page);
    }
    let mut authors = BTreeMap::new();
    let mut topics = BTreeMap::new();
    let mut counts = Vec::new();
    let mut lines = vec![format!(
        "{} matches on this page, offset {}, generation {}.",
        row.candidates.len(),
        args.offset,
        page.generation
    )];
    if page.outcome == Outcome::Incomplete || row.omitted > 0 || exchange::issue(row).is_some() {
        lines.push(format!(
            "Incomplete search. Results may be missing ({} known omissions).",
            row.omitted
        ));
    }
    if !page.current() {
        lines.push("Notice status unchecked. Known warnings still apply.".into());
    }
    for (i, hit) in row.candidates.iter().enumerate() {
        let m = hit.metadata.as_ref();
        let title = one_line(m["title"].as_str().unwrap_or("?"));
        let journal = one_line(m["journal"].as_str().unwrap_or("?"));
        let doi = one_line(m["doi"].as_str().unwrap_or("?"));
        let year = m["date"]["year"]
            .as_i64()
            .map(|v| format!(" ({v})"))
            .unwrap_or_default();
        lines.push(format!(
            "{}. [score:{:.2}] {title}{year} | {} | {journal} | doi:{doi}{}",
            args.offset as usize + i + 1,
            hit.score,
            one_line(&format_author_list(m)),
            hit.origin_name()
                .map(|name| format!(" | via {name}"))
                .unwrap_or_default()
        ));
        for note in exchange::notices(m).into_iter().flatten() {
            lines.push(format!("Notice: {}", note.line()));
        }
        if args.include_authors {
            let unique: BTreeSet<_> = m["authors"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| {
                    let parts = [
                        a["given"].as_str().unwrap_or(""),
                        a["family"].as_str().unwrap_or(""),
                    ];
                    let name = parts.join(" ");
                    one_line(if name.trim().is_empty() {
                        a["literal"].as_str().unwrap_or("")
                    } else {
                        name.trim()
                    })
                })
                .filter(|s| !s.is_empty())
                .collect();
            for a in unique {
                *authors.entry(a).or_default() += 1;
            }
        }
        if args.include_categories {
            let unique: BTreeSet<_> = m["topics"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|t| t.as_str())
                .collect();
            for t in unique {
                *topics.entry(one_line(t)).or_default() += 1;
            }
        }
        if args.include_citation_stats {
            if let Some(n) = m["cited_by_count"].as_u64() {
                counts.push(n);
            }
        }
    }
    if args.include_authors {
        lines.push(format!("Authors on this page: {}", names(authors)));
    }
    if args.include_categories {
        lines.push(format!("Topics on this page: {}", names(topics)));
    }
    if args.include_citation_stats {
        let missing = row.candidates.len() - counts.len();
        let total: u128 = counts.iter().copied().map(u128::from).sum();
        let stats = if counts.is_empty() {
            "unknown".to_owned()
        } else {
            format!("{total} total for {} works", counts.len())
        };
        lines.push(format!(
            "Citations on this page: {stats}. Missing counts: {missing}."
        ));
    }
    lines.join("\n")
}
