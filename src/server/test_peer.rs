//! Test peer for the public citation profile. Check the operation and decoded
//! fields, echo the request ID, and send independent response frames.
use capnp::{message, serialize};
use ookcite_mcp::{citation_capnp as wire, citations::MIME};
use serde_json::{json, Value};
use wire::{Intent, Match, NoticeKind, NoticeState, Operation, Outcome, Reason};
use wiremock::{Request, ResponseTemplate};

#[derive(PartialEq, Debug, Clone, Copy)]
pub(crate) enum Action {
    Doi,
    Isbn,
    Words,
    Ranking,
    Topic,
    Batch,
    Compose,
    Group,
    Parse,
    Status,
}
use Action::*;

pub(crate) struct Input {
    pub id: u64,
    pub action: Action,
    pub data: Value,
}

impl Input {
    fn operation(&self) -> Operation {
        match self.action {
            Doi | Isbn | Words | Batch => Operation::Resolve,
            Topic | Ranking => Operation::Search,
            Compose | Group => Operation::Compose,
            Parse => Operation::Segment,
            Status => Operation::Status,
        }
    }
}

fn string(v: capnp::Result<capnp::text::Reader<'_>>) -> String {
    v.unwrap().to_str().unwrap().to_owned()
}

fn query(q: wire::query::Reader<'_>) -> Value {
    let mut v = json!({
        "intent":format!("{:?}",q.get_intent().unwrap()),
        "text":string(q.get_text()),"live":q.get_live(),
        "title":string(q.get_title()),"venue":string(q.get_venue()),"year":q.get_year(),
        "authors":q.get_authors().unwrap().iter().map(string).collect::<Vec<_>>(),
        "orcid":string(q.get_orcid())
    });
    if q.has_filters() {
        let f = q.get_filters().unwrap();
        v["filters"] = json!({"created_after":string(f.get_created_after()),"published_after":string(f.get_published_after()),
        "container":string(f.get_container()),"doi_prefix":string(f.get_doi_prefix()),"offset":f.get_offset(),"newest":f.get_newest()});
    }
    v
}

fn composition(p: wire::composition::Reader<'_>) -> Value {
    assert!(!p.get_complete());
    let mut entries = Vec::new();
    for d in p.get_records().unwrap().iter() {
        let e = d.get_edition().unwrap();
        assert_eq!(string(e.get_key()), format!("local:{}", entries.len()));
        assert_eq!(string(d.get_id()), string(e.get_key()));
        let kind = string(e.get_kind());
        let mut m = json!({"id":string(e.get_key()),"entry_type":kind,"title":string(e.get_title()),
            "authors":e.get_authors().unwrap().iter().map(|a|json!({"given":string(a.get_given()),"family":string(a.get_family())})).collect::<Vec<_>>()});
        for id in e.get_ids().unwrap().iter() {
            m[string(id.get_scheme())] = string(id.get_value()).into();
        }
        entries.push(m);
    }
    json!({"entries":entries,"style":string(p.get_style()),"locale":string(p.get_locale()),
        "indices":p.get_indices().unwrap().iter().collect::<Vec<_>>()})
}

pub(crate) fn decode(request: &Request) -> Option<Input> {
    if request.url.path() != "/api/citations" || request.method.as_str() != "POST" {
        return None;
    }
    assert_eq!(request.headers.get("content-type").unwrap(), MIME);
    assert_eq!(request.headers.get("accept").unwrap(), MIME);
    assert!(request.url.query().is_none());
    let mut bytes = request.body.as_slice();
    let message = serialize::read_message(&mut bytes, message::ReaderOptions::new()).unwrap();
    assert!(bytes.is_empty());
    let r = message.get_root::<wire::request::Reader<'_>>().unwrap();
    assert_eq!(r.get_version(), 1);
    assert_ne!(r.get_request_id(), 0);
    let (action, data) = match r.which().unwrap() {
        wire::request::Resolve(v) => {
            let list = v.unwrap();
            let action = if list.len() != 1 {
                Batch
            } else {
                match list.get(0).get_intent().unwrap() {
                    Intent::Doi => Doi,
                    Intent::Isbn => Isbn,
                    Intent::Citation => Words,
                    _ => panic!("unexpected resolution intent"),
                }
            };
            let rows: Vec<_> = list.iter().map(query).collect();
            (action, json!({"inputs":rows}))
        }
        wire::request::Search(v) => {
            let s = v.unwrap();
            let q = s.get_query().unwrap();
            let a = match q.get_intent().unwrap() {
                Intent::Topic => Topic,
                Intent::Citation => Ranking,
                _ => panic!("unexpected search intent"),
            };
            let mut d = query(q);
            d["limit"] = s.get_limit().into();
            d["cursor"] = string(s.get_cursor()).into();
            (a, d)
        }
        wire::request::Compose(v) => {
            let p = v.unwrap();
            let action = if p.get_indices().unwrap().is_empty() {
                Compose
            } else {
                Group
            };
            (action, composition(p))
        }
        wire::request::Segment(v) => (Parse, json!({"text":string(v.unwrap().get_content())})),
        wire::request::Status(()) => (Status, Value::Null),
        _ => panic!("unexpected citation request"),
    };
    Some(Input {
        id: r.get_request_id(),
        action,
        data,
    })
}

pub(crate) fn is(a: Action) -> impl Fn(&Request) -> bool {
    move |req| decode(req).is_some_and(|p| p.action == a)
}

pub(crate) fn checks(
    f: impl Fn(&Value) -> bool + Send + Sync + 'static,
) -> impl Fn(&Request) -> bool {
    move |req| decode(req).is_some_and(|p| f(&p.data))
}

pub(crate) fn has(text: &str) -> impl Fn(&Request) -> bool + Send + Sync + 'static {
    let text = text.to_string();
    checks(move |v| {
        v["inputs"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|q| q["text"].as_str().is_some_and(|s| s.contains(&text)))
            || v["text"].as_str().is_some_and(|s| s.contains(&text))
            || v["entries"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|e| e["title"].as_str().is_some_and(|s| s.contains(&text)) || e["doi"] == text)
    })
}

fn field<'a>(m: &'a Value, key: &str) -> &'a str {
    m[key].as_str().unwrap_or_default()
}

fn edition(mut e: wire::edition::Builder<'_>, key: &str, m: &Value) {
    e.set_key(key);
    e.set_revision(1);
    e.set_title(field(m, "title"));
    e.set_venue(field(m, "journal"));
    e.set_kind(
        m["entry_type"]["Other"]
            .as_str()
            .unwrap_or_else(|| field(m, "entry_type")),
    );
    e.set_publisher(field(m, "publisher"));
    e.set_volume(field(m, "volume"));
    e.set_issue(field(m, "issue"));
    e.set_pages(field(m, "pages"));
    e.set_url(field(m, "url"));
    if let Some(year) = m["date"]["year"].as_u64().or_else(|| m["year"].as_u64()) {
        e.set_year(year.try_into().unwrap());
        e.set_month(m["date"]["month"].as_u64().unwrap_or_default() as u8);
        e.set_day(m["date"]["day"].as_u64().unwrap_or_default() as u8);
    }
    if let Some(authors) = m["authors"].as_array() {
        let mut people = e.reborrow().init_authors(authors.len() as u32);
        for (i, a) in authors.iter().enumerate() {
            let mut person = people.reborrow().get(i as u32);
            person.set_family(a.as_str().unwrap_or_else(|| field(a, "family")));
            person.set_given(field(a, "given"));
            person.set_literal(field(a, "literal"));
        }
    }
    let identifiers: Vec<_> = ["doi", "isbn", "issn", "pmid", "arxiv"]
        .into_iter()
        .filter_map(|scheme| m[scheme].as_str().map(|v| (scheme, v)))
        .chain(
            m["alternative_ids"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|id| (field(id, "kind"), field(id, "value"))),
        )
        .collect();
    let mut ids = e.init_ids(identifiers.len() as u32);
    for (i, (name, value)) in identifiers.iter().enumerate() {
        let mut id = ids.reborrow().get(i as u32);
        id.set_scheme(*name);
        id.set_value(*value);
    }
}

fn render(mut p: wire::reply::Builder<'_>, input: &Input, data: &Value) {
    let mut result = p.reborrow().init_printing();
    result.set_plain(field(data, "plain"));
    if input.action == Group {
        return;
    }
    let mut rows = result.init_entries(input.data["entries"].as_array().unwrap().len() as u32);
    for i in 0..rows.len() as usize {
        let mut row = rows.reborrow().get(i as u32);
        row.set_key(format!("local:{i}").as_str());
        let entry = &data["entries"][i];
        row.set_intext_plain(
            entry["intext_plain"]
                .as_str()
                .unwrap_or_else(|| field(&data["citations"][i], "plain")),
        );
        row.set_bib_plain(
            entry["bib_plain"]
                .as_str()
                .unwrap_or_else(|| field(data, "plain")),
        );
        row.set_citation_key(data["keys"][i].as_str().unwrap_or_default());
    }
}

fn fragments(p: wire::reply::Builder<'_>, data: &Value) {
    let items = data["citations"].as_array().unwrap();
    let mut out = p.init_fragments(items.len() as u32);
    for (i, m) in items.iter().enumerate() {
        let mut row = out.reborrow().get(i as u32);
        row.set_source(
            m["source_text"]
                .as_str()
                .unwrap_or_else(|| field(m, "cleaned_text")),
        );
        row.set_family(field(m, "style_family"));
        if let Some(text) = m["cleaned_text"].as_str() {
            let mut query = row.reborrow().init_query();
            query.set_intent(Intent::Citation);
            query.set_text(text);
        }
        if let Some(hints) = m.get("hints") {
            edition(
                row.init_record().init_edition(),
                &format!("local:{i}"),
                hints,
            );
        }
    }
}

fn local(input: &Input, data: &Value) -> Vec<Value> {
    input.data["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| {
            let key = format!("doi:{}", q["text"].as_str().unwrap());
            let mut m = data["items"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|item| item["id"] == key)
                .cloned();
            if m.is_none()
                && data["clean"]
                    .as_array()
                    .is_some_and(|ids| ids.iter().any(|id| id == &key))
            {
                m = Some(json!({}));
            }
            match m {
                Some(mut record) => {
                    record["doi"] = q["text"].clone();
                    json!({"paper":record,"verification":{"status":"verified"}})
                }
                None => Value::Null,
            }
        })
        .collect()
}

fn replies(input: &Input, data: &Value) -> Vec<Value> {
    if data.get("items").is_some() || data.get("unchecked").is_some() || data.get("clean").is_some()
    {
        return local(input, data);
    }
    if let Some(rows) = data["results"].as_array() {
        return rows.clone();
    }
    match input.action {
        Doi | Isbn if data.is_object() => {
            vec![json!({"paper":data,"verification":{"status":"verified"}})]
        }
        Topic => vec![json!({"candidates":data["matches"]})],
        Ranking => vec![json!({"candidates":data})],
        _ => vec![data.get("final_response").unwrap_or(data).clone()],
    }
}

fn row_data(mut p: wire::reply::Builder<'_>, input: &Input, data: &Value) {
    let replies = replies(input, data);
    let mut records: Vec<(&Value, String)> = Vec::new();
    let mut rows = p.reborrow().init_rows(replies.len() as u32);
    for (i, answer) in replies.iter().enumerate() {
        let mut r = rows.reborrow().get(i as u32);
        r.set_position(answer["index"].as_u64().unwrap_or(i as u64) as u32);
        let selected = answer.get("paper").filter(|p| p.is_object()).or_else(|| {
            let index = answer["verification"]["selected_index"].as_u64()?;
            let item = &answer["candidates"][index as usize]["metadata"];
            assert!(item.is_object(), "selected metadata");
            Some(item)
        });
        let mut candidates: Vec<_> = answer["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|h| {
                (
                    h.get("metadata").unwrap_or(h),
                    h["score"].as_f64().unwrap_or_default(),
                )
            })
            .collect();
        if let Some(m) = selected {
            if !candidates.iter().any(|(v, _)| *v == m) {
                candidates.push((m, answer["confidence"].as_f64().unwrap_or_default()));
            }
        }
        let verified = answer["verification"]["status"] == "verified" && selected.is_some();
        let (decision, reason) = if input.operation() == Operation::Search {
            (Match::Ranked, Reason::Discovery)
        } else if answer["status"] == "error" {
            (Match::Failed, Reason::Unavailable)
        } else if verified {
            (
                Match::Verified,
                if matches!(input.action, Doi | Isbn | Batch) {
                    Reason::Identifier
                } else {
                    Reason::Agreement
                },
            )
        } else if candidates.is_empty() {
            (Match::Unresolved, Reason::NoCandidate)
        } else {
            (Match::Ambiguous, Reason::Weak)
        };
        r.set_decision(decision);
        r.set_reason(reason);
        let mut c = r.reborrow().init_candidates(candidates.len() as u32);
        let mut winner = None;
        for (j, (m, score)) in candidates.iter().enumerate() {
            let key = format!("record:{i}:{j}");
            let mut hit = c.reborrow().get(j as u32);
            hit.set_key(key.as_str());
            hit.set_evidence(if reason == Reason::Identifier { 1 } else { 2 });
            hit.set_raw_score(*score);
            if verified && selected == Some(*m) {
                winner = Some(key.clone());
            }
            records.push((m, key));
        }
        if let Some(key) = winner {
            r.set_selected(key.as_str());
        }
    }
    let mut editions = p.reborrow().init_editions(records.len() as u32);
    let mut notices = Vec::new();
    for (i, (m, key)) in records.iter().enumerate() {
        edition(editions.reborrow().get(i as u32), key, m);
        for n in m["notices"].as_array().into_iter().flatten() {
            notices.push((key, n));
        }
    }
    let mut list = p.init_notices(notices.len() as u32);
    for (i, (key, n)) in notices.into_iter().enumerate() {
        let mut notice = list.reborrow().get(i as u32);
        let id = format!("n{i}");
        notice.set_doi(field(n, "doi"));
        if let Some(date) = n["date"].as_str() {
            notice.set_effective(
                chrono::NaiveDate::parse_from_str(date, "%Y-%m-%d")
                    .unwrap()
                    .and_hms_opt(0, 0, 0)
                    .unwrap()
                    .and_utc()
                    .timestamp() as u64,
            );
        }
        notice.set_id(id.as_str());
        notice.set_target(key.as_str());
        notice.set_source("ookcite-corpus");
        notice.set_kind(match field(n, "kind") {
            "correction" => NoticeKind::Correction,
            "concern" | "expression-of-concern" => NoticeKind::Concern,
            "withdrawal" => NoticeKind::Withdrawal,
            "retraction" => NoticeKind::Retraction,
            "future-notice-kind" => NoticeKind::Unset,
            name => panic!("unrecognized notice {name}"),
        });
        notice.set_sequence(1);
    }
}

pub(crate) fn send(input: &Input, data: &Value) -> Vec<u8> {
    let mut out = message::Builder::new_default();
    let mut p = out.init_root::<wire::reply::Builder<'_>>();
    p.set_version(1);
    p.set_request_id(input.id);
    p.set_operation(input.operation());
    p.set_generation(7);
    p.set_policy(3);
    p.set_outcome(Outcome::Ok);
    p.set_notice_state(if data["stale"] == true {
        NoticeState::Stale
    } else {
        NoticeState::Current
    });
    p.set_notice_sequence(1);
    p.set_checked(12345);
    p.set_through(12345);
    match input.action {
        Status => {}
        Compose | Group => render(p, input, data),
        Parse => fragments(p, data),
        _ => row_data(p, input, data),
    }
    serialize::write_message_to_words(&out)
}

pub(crate) fn reply(
    data: impl Into<Value>,
) -> impl Fn(&Request) -> ResponseTemplate + Send + Sync + 'static {
    let data = data.into();
    move |req| {
        let input = decode(req).expect("typed request");
        ResponseTemplate::new(200).set_body_raw(send(&input, &data), MIME)
    }
}
