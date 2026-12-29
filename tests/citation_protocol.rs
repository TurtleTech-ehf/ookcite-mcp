//! Independent service frames. The candidate sort order has no authority.
use capnp::{message, serialize};
use ookcite_mcp::citation_capnp as wire;
use ookcite_mcp::citations::{Call, Query, MAX_REPLY};
use wire::{Intent, Match, Operation, Outcome, Reason};

const KEY: &str = "doi:10.1234/a";

fn reply(call: &Call, fill: impl FnOnce(wire::reply::Builder<'_>)) -> Vec<u8> {
    let mut message = message::Builder::new_default();
    let mut p = message.init_root::<wire::reply::Builder<'_>>();
    p.set_version(1);
    p.set_request_id(call.id());
    p.set_operation(call.operation());
    p.set_generation(u64::MAX - 8);
    p.set_policy(3);
    p.set_outcome(Outcome::Ok);
    fill(p);
    serialize::write_message_to_words(&message)
}

fn pair(mut p: wire::reply::Builder<'_>) {
    let mut record = p.reborrow().init_editions(1).get(0);
    record.set_key(KEY);
    record.set_revision(u64::MAX - 1);
    record.set_title("A whole title and its exact punctuation");
    record.set_article("00012");
    let mut id = record.init_ids(1).get(0);
    id.set_scheme("doi");
    id.set_value("10.1234/a");
    let mut rows = p.init_rows(2);
    for i in 0..2 {
        let mut r = rows.reborrow().get(i);
        r.set_position(i);
        if i == 0 {
            r.set_decision(Match::Ambiguous);
            r.set_reason(Reason::Weak);
        } else {
            r.set_decision(Match::Verified);
            r.set_reason(Reason::Identifier);
            r.set_selected(KEY);
        }
        let mut hit = r.init_candidates(1).get(0);
        hit.set_key(KEY);
        hit.set_origin(if i == 0 {
            wire::Origin::Vector
        } else {
            wire::Origin::Crossref
        });
        hit.set_evidence(1);
        hit.set_raw_score(9999.);
    }
}

fn request() -> Call {
    Call::resolve(&[
        Query::new(Intent::Title, "A whole title and its exact punctuation"),
        Query::new(Intent::Doi, "10.1234/a"),
    ])
    .unwrap()
}

#[test]
fn one_public_record_can_be_uncertain_and_verified_in_the_same_batch() {
    let call = request();
    let input = serialize::read_message(call.bytes(), message::ReaderOptions::new()).unwrap();
    let r = input.get_root::<wire::request::Reader<'_>>().unwrap();
    assert_eq!(r.get_request_id(), call.id());
    assert_eq!(r.get_version(), 1);
    assert!(!r.has_retry_key());
    let wire::request::Resolve(items) = r.which().unwrap() else {
        panic!("wrong operation")
    };
    let items = items.unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items.get(0).get_intent().unwrap(), Intent::Title);
    assert_eq!(
        items.get(1).get_text().unwrap().to_str().unwrap(),
        "10.1234/a"
    );
    let answer = call.decode(&reply(&call, pair)).unwrap();
    assert_eq!(answer.generation, u64::MAX - 8);
    assert_eq!(answer.rows.len(), 2);
    assert_eq!(answer.rows[0].decision, Match::Ambiguous);
    assert!(answer.rows[0].verified().is_none());
    let hit = answer.rows[1].verified().unwrap();
    assert_eq!(hit.revision, u64::MAX - 1);
    assert_eq!(hit.metadata["eid"], "00012");
    assert!(hit.metadata.get("pages").is_none());
    assert_eq!(hit.calibrated, None);
    assert_eq!(hit.score, 9999.);
    assert_eq!(answer.rows[0].candidates[0].origin, wire::Origin::Vector);
    assert_eq!(hit.origin, wire::Origin::Crossref);
    assert_eq!(hit.origin_name(), Some("Crossref"));
    assert!(hit.metadata.get("origin").is_none());
    assert!(!answer.current());
}

#[test]
fn malformed_or_conflicting_answers_cannot_invent_a_match_or_move_it_to_another_row() {
    let call = request();
    for case in 0..12 {
        let data = reply(&call, |mut p| {
            pair(p.reborrow());
            match case {
                0 => p.set_version(2),
                1 => p.set_operation(Operation::Search),
                2 => p.set_request_id(0),
                3 => p.set_policy(0),
                4 => p.get_rows().unwrap().get(0).set_position(1),
                5 => p.get_rows().unwrap().get(1).set_position(2),
                6 => p.get_rows().unwrap().get(1).set_selected("wrong"),
                7 => p.get_rows().unwrap().get(1).set_omitted(1),
                8 => p
                    .get_rows()
                    .unwrap()
                    .get(1)
                    .get_candidates()
                    .unwrap()
                    .get(0)
                    .set_contradictions(2),
                9 => p
                    .get_rows()
                    .unwrap()
                    .get(1)
                    .get_candidates()
                    .unwrap()
                    .get(0)
                    .set_evidence(0),
                10 => p.set_notice_state(wire::NoticeState::Current),
                _ => {
                    p.init_rows(1);
                }
            }
        });
        assert!(call.decode(&data).is_err(), "{case}");
    }
    let mut data = reply(&call, pair);
    data.extend_from_slice(&[0; 8]);
    assert!(call.decode(&data).is_err());
    assert!(call.decode(&vec![0; MAX_REPLY + 1]).is_err());
    assert!(call.decode(&[255; 120]).is_err());
}

#[test]
fn bounded_text_and_filters_stay_structured() {
    assert!(Call::resolve(&[]).is_err());
    let mut q = Query::new(Intent::Citation, "Édition");
    assert!(Call::resolve(&vec![q.clone(); 51]).is_err());
    q.year_min = 2018;
    q.year_max = 2025;
    q.authors = vec!["Thorsen"];
    q.orcid = "0000-0002-1825-0097";
    q.live = true;
    let call = Call::search(&q, 10, "next").unwrap();
    let m = serialize::read_message(call.bytes(), message::ReaderOptions::new()).unwrap();
    let r = m.get_root::<wire::request::Reader<'_>>().unwrap();
    let wire::request::Search(data) = r.which().unwrap() else {
        panic!("wrong operation")
    };
    let data = data.unwrap();
    assert_eq!(data.get_cursor().unwrap().to_str().unwrap(), "next");
    let query = data.get_query().unwrap();
    assert_eq!(query.get_year_min(), 2018);
    assert_eq!(query.get_year_max(), 2025);
    assert_eq!(
        query
            .get_authors()
            .unwrap()
            .get(0)
            .unwrap()
            .to_str()
            .unwrap(),
        "Thorsen"
    );
    assert_eq!(query.get_orcid().unwrap().to_str().unwrap(), q.orcid);
    assert!(query.get_live());
    assert!(Call::search(&q, 51, "").is_err());
    q.year_max = 2001;
    assert!(Call::search(&q, 10, "").is_err());
}

#[tokio::test]
async fn receive_only_bounded_binary_messages_and_reuse_the_request_on_a_retry() {
    use ookcite_mcp::citations::MIME;
    let call = request();
    let client = reqwest::Client::new();
    for _ in 0..2 {
        let req = call
            .attach(client.post("https://example.invalid/api/citations"))
            .build()
            .unwrap();
        assert_eq!(req.headers()["Accept"], MIME);
        assert_eq!(req.headers()["Content-Type"], MIME);
        assert_eq!(req.body().unwrap().as_bytes().unwrap(), call.bytes());
    }
    let response = |mime: &str, size: usize| {
        reqwest::Response::from(
            http::Response::builder()
                .header("Content-Type", mime)
                .body(vec![0; size])
                .unwrap(),
        )
    };
    assert!(Call::receive(response("application/json", 128))
        .await
        .is_err());
    assert!(Call::receive(response(MIME, MAX_REPLY + 1)).await.is_err());
    let good = reply(&call, pair);
    let r = reqwest::Response::from(
        http::Response::builder()
            .header("Content-Type", "Application/X-Capnp; charset=binary")
            .body(good.clone())
            .unwrap(),
    );
    assert_eq!(Call::receive(r).await.unwrap(), good);
}

#[test]
fn a_partial_or_stale_notice_stream_cannot_clear_a_warning() {
    let call = request();
    for (outcome, state, cleared) in [
        (Outcome::Incomplete, wire::NoticeState::Current, false),
        (Outcome::Ok, wire::NoticeState::Stale, false),
        (Outcome::Ok, wire::NoticeState::Current, true),
    ] {
        let raw = reply(&call, |mut p| {
            pair(p.reborrow());
            p.set_outcome(outcome);
            p.set_notice_state(state);
            p.set_notice_sequence(2);
            p.set_through(19);
            p.set_checked(20);
            let mut notes = p.init_notices(2);
            for i in 0..2 {
                let mut n = notes.reborrow().get(i);
                n.set_id(["withdraw", "restore"][i as usize]);
                n.set_kind(
                    [
                        wire::NoticeKind::Withdrawal,
                        wire::NoticeKind::Reinstatement,
                    ][i as usize],
                );
                n.set_sequence(u64::from(i + 1));
                n.set_source("Publisher");
                n.set_observed(u64::from(i + 10));
                n.set_target(KEY);
                if i == 1 {
                    n.set_supersedes("withdraw");
                }
            }
        });
        let answer = call.decode(&raw).unwrap();
        let item = &answer.rows[0].candidates[0].metadata;
        assert_eq!(answer.current(), cleared);
        assert_eq!(item["notices"][0]["superseded"], cleared);
        assert_eq!(item["retracted"].as_bool().unwrap_or(false), !cleared);
    }
}

#[test]
fn a_printing_request_keeps_locators_and_does_not_serialize_private_state() {
    use serde_json::json;
    let article = json!({"entry_type":"Article","id":"private-id","title":"A","doi":"10.1234/a",
      "eid":"00007","date":{"year":2008,"month":9},"authors":[{"family":"North","given":"A."}],
      "access_link":"private-link","user_id":"private-user","notes":"private-note"});
    let chapter = json!({"entry_type":"InCollection","title":"B","booktitle":"Book",
        "isbn":"9780262033848","chapter":"6","pages":"22-49"});
    let call = Call::compose(&[article, chapter], "apa", "en-US", false).unwrap();
    let msg = serialize::read_message(call.bytes(), message::ReaderOptions::new()).unwrap();
    let request = msg.get_root::<wire::request::Reader<'_>>().unwrap();
    let wire::request::Compose(body) = request.which().unwrap() else {
        panic!("wrong operation")
    };
    let body = body.unwrap();
    assert!(!body.get_complete());
    assert!(!body.has_indices());
    let rows = body.get_records().unwrap();
    assert_eq!(rows.len(), 2);
    let item = rows.get(0).get_edition().unwrap();
    assert_eq!(item.get_month(), 9);
    assert_eq!(
        item.get_authors()
            .unwrap()
            .get(0)
            .get_family()
            .unwrap()
            .to_str()
            .unwrap(),
        "North"
    );
    let wire::edition::Article(number) = item.which().unwrap() else {
        panic!("lost article number")
    };
    assert_eq!(number.unwrap().to_str().unwrap(), "00007");
    let other = rows.get(1).get_edition().unwrap();
    assert_eq!(other.get_container().unwrap().to_str().unwrap(), "Book");
    assert_eq!(
        other
            .get_ids()
            .unwrap()
            .get(0)
            .get_scheme()
            .unwrap()
            .to_str()
            .unwrap(),
        "container-isbn"
    );
    assert!(!String::from_utf8_lossy(call.bytes()).contains("private-"));
    let valid = reply(&call, |mut p| {
        let mut printed = p.reborrow().init_printing();
        printed.set_plain("Both");
        let mut items = printed.init_entries(2);
        for i in 0..2 {
            let mut item = items.reborrow().get(i);
            item.set_key(rows.get(i).get_id().unwrap());
            item.set_bib_plain("One");
            item.set_intext_plain("(North)");
        }
    });
    let printed = call.printing(&valid).unwrap();
    assert_eq!(printed.plain, "Both");
    assert_eq!(printed.entries[1].intext, "(North)");
    let short = reply(&call, |p| {
        p.init_printing().init_entries(1);
    });
    assert!(call.printing(&short).is_err());
    assert!(Call::compose(&[], "apa", "en-US", true).is_err());
}

#[test]
fn styles_segments_and_import_are_distinct_bounded_reads() {
    let styles = Call::styles("physics", 80, 20).unwrap();
    assert!(Call::styles("physics", 0, 0).is_err());
    let raw = reply(&styles, |p| {
        let mut a = p.init_styles(1).get(0);
        a.set_id("aps");
        a.set_title("Physical Review");
    });
    assert_eq!(styles.style_list(&raw).unwrap()[0].id, "aps");
    let parse = Call::segment("North. Ice. 2024").unwrap();
    assert!(parse.fragments(&raw).is_err());
    let raw = reply(&parse, |p| {
        let mut f = p.init_fragments(1).get(0);
        f.set_source("North. Ice. 2024");
        f.set_family("apa");
        let mut d = f.init_record().init_edition();
        d.set_key("local:0");
        d.set_revision(1);
        d.set_title("Ice");
        d.set_year(2024);
    });
    let lines = parse.fragments(&raw).unwrap();
    assert_eq!(lines[0].source, "North. Ice. 2024");
    assert_eq!(lines[0].record.as_ref().unwrap()["title"], "Ice");
    let normal = Call::normalize("ris", "TY  - BOOK\nTI  - Ice\nER  -").unwrap();
    assert!(Call::normalize("unknown", "Ice").is_err());
    let raw = reply(&normal, |p| {
        let mut n = p.init_normalized();
        n.set_bibtex("@book{ice, title={Ice}}");
        n.set_count(1);
        let mut issue = n.init_unread_dates(1).get(0);
        issue.set_line(2);
        issue.set_reason("date");
    });
    let data = normal.normalized(&raw).unwrap();
    assert_eq!(data.count, 1);
    assert_eq!(data.unread_dates[0].line, 2);
    assert_eq!(data.bibtex, "@book{ice, title={Ice}}");
}

#[test]
fn a_verified_identifier_must_belong_to_the_requested_work() {
    for other in ["10.1234/b", "10.1234/a-extra"] {
        let call = Call::resolve(&[
            Query::new(Intent::Title, "A title"),
            Query::new(Intent::Doi, other),
        ])
        .unwrap();
        assert!(call.decode(&reply(&call, pair)).is_err());
    }
}

#[test]
fn quota_details_are_bound_to_the_call_and_never_become_a_result() {
    let call = request();
    let body = reply(&call, |mut p| {
        p.set_outcome(Outcome::Quota);
        let mut f = p.init_fault();
        f.set_kind(wire::FaultKind::Allowance);
        f.set_limit(250);
        f.set_remaining(0);
        f.set_reset_seconds(601);
    });
    let detail = call.refusal(&body).unwrap();
    assert!(detail.contains("250") && detail.contains("601"), "{detail}");
    assert!(call.decode(&body).is_err());
    assert!(request().refusal(&body).is_err());
    assert!(call.refusal(&reply(&call, pair)).is_err());
}

#[test]
fn filters_and_source_facts_have_no_effect_on_edition_identity() {
    use ookcite_mcp::citations::Filters;
    let mut q = Query::new(Intent::Topic, "*");
    q.filters = Some(Filters {
        container: "Journal of Ice",
        doi_prefix: "10.1234",
        created_after: "2026",
        published_after: "2025-02",
        offset: 12,
        newest: true,
    });
    assert!(Call::resolve(&[q.clone()]).is_err());
    let call = Call::search(&q, 1, "").unwrap();
    let body = reply(&call, |mut p| {
        let mut e = p.reborrow().init_editions(1).get(0);
        e.set_key(KEY);
        e.set_revision(7);
        let mut fact = p.reborrow().init_indexed(1).get(0);
        fact.set_key(KEY);
        fact.set_registered_ms(1798164000000);
        fact.init_topics(1).set(0, "Cryosphere");
        let mut r = p.init_rows(1).get(0);
        r.set_decision(Match::Ranked);
        r.set_reason(Reason::Discovery);
        r.init_candidates(1).get(0).set_key(KEY);
    });
    let answer = call.decode(&body).unwrap();
    let row = &answer.rows[0];
    assert!(row.verified().is_none());
    let hit = &row.candidates[0];
    assert_eq!(hit.revision, 7);
    assert_eq!(hit.metadata["topics"][0], "Cryosphere");
    assert_eq!(hit.metadata["registered_ms"], 1798164000000_u64);
}

#[test]
fn a_cached_record_can_only_be_current_at_a_matching_publication() {
    let status = Call::status().unwrap();
    let point = status
        .coverage(&reply(&status, |mut p| {
            p.set_notice_state(wire::NoticeState::Current);
            p.set_notice_sequence(21);
            p.set_through(12);
            p.set_checked(19);
        }))
        .unwrap();
    assert!(point.covers(u64::MAX - 8, 3, 21));
    assert!(!point.covers(u64::MAX - 9, 3, 21));
    assert!(!point.covers(u64::MAX - 8, 2, 21));
    assert!(!point.covers(u64::MAX - 8, 3, 20));
    assert!(!status
        .coverage(&reply(&status, |_| {}))
        .unwrap()
        .covers(u64::MAX - 8, 3, 0));
}
