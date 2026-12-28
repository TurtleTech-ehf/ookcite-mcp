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
