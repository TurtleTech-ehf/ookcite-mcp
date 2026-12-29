//! Check the same transport, bounded decoder and formatting used by the tools.
use super::{
    exchange::{self, Use},
    test_peer::{self as peer, Action},
    Server,
};
use crate::named_record::TextMatch;
use crate::resolve_helpers::metadata_doi;
use capnp::{message, serialize};
use ookcite_mcp::{
    citation_capnp as wire,
    citations::{Answer, Call, Query, MAX_REPLY, MIME},
};
use serde_json::json;
use wire::{Intent, Match, NoticeState, Operation, Outcome, Reason};
use wiremock::{Mock, MockServer, ResponseTemplate};

async fn failure(status: u16, bytes: Vec<u8>) -> String {
    let mock = MockServer::start().await;
    let media = if status == 200 { MIME } else { "text/plain" };
    Mock::given(peer::is(Action::Ranking))
        .respond_with(ResponseTemplate::new(status).set_body_raw(bytes, media))
        .expect(1)
        .mount(&mock)
        .await;
    let q = Query::new(Intent::Citation, "bounded read");
    Server::new_with_base(mock.uri())
        .answer(Call::search(&q, 20, ""), Use::Reverse)
        .await
        .expect_err("a refusal or invalid frame must reach the caller")
}

#[tokio::test]
async fn reverse_lookup_does_not_turn_client_failures_into_an_empty_result() {
    let unauthorized = failure(401, b"expired token".to_vec()).await;
    assert!(unauthorized.starts_with("ACCESS DENIED:"), "{unauthorized}");
    assert!(unauthorized.contains("expired token"), "{unauthorized}");
    let invalid_request = failure(400, b"invalid filter".to_vec()).await;
    assert!(
        invalid_request.starts_with("CLIENT ERROR:"),
        "{invalid_request}"
    );
    assert!(
        invalid_request.contains("invalid filter"),
        "{invalid_request}"
    );
}

#[tokio::test]
async fn reverse_lookup_rejects_a_malformed_success_body() {
    let error = failure(200, b"not a frame".to_vec()).await;
    assert!(error.contains("invalid citation response size"), "{error}");
}

#[tokio::test]
async fn reverse_lookup_rejects_an_oversized_success_body() {
    let error = failure(200, vec![0; MAX_REPLY + 1]).await;
    assert!(
        error.contains(&format!("exceeds {MAX_REPLY} bytes")),
        "{error}"
    );
}

const TITLE: &str = "Changes in ocean currents through the North Atlantic";

/// The selection names a key in each ordered row. Supply a key outside the
/// row to check rejection, even when that edition is in the dictionary.
fn sample(decision: Match, selection: &str, count: u32, ids: &[&str]) -> anyhow::Result<Answer> {
    let query = || Query::new(Intent::Citation, TITLE);
    let call = Call::resolve(&[query(), query()])?;
    let mut message = message::Builder::new_default();
    let mut p = message.init_root::<wire::reply::Builder<'_>>();
    p.set_version(1);
    p.set_request_id(call.id());
    p.set_operation(Operation::Resolve);
    p.set_outcome(Outcome::Ok);
    p.set_generation(1);
    p.set_policy(1);
    p.set_notice_state(NoticeState::Current);
    p.set_checked(42);
    p.set_through(42);
    p.set_notice_sequence(1);
    let mut editions = p.reborrow().init_editions(ids.len() as u32);
    for (i, id) in ids.iter().enumerate() {
        let mut e = editions.reborrow().get(i as u32);
        e.set_key(format!("item:{i}").as_str());
        e.set_revision(1);
        e.set_title(TITLE);
        if !id.is_empty() {
            let mut d = e.init_ids(1).get(0);
            d.set_scheme("doi");
            d.set_value(*id);
        }
    }
    let mut rows = p.init_rows(2);
    for i in 0..2 {
        let mut row = rows.reborrow().get(i);
        row.set_position(i);
        row.set_decision(decision);
        row.set_reason(if decision == Match::Verified {
            Reason::Agreement
        } else {
            Reason::Weak
        });
        row.set_selected(selection);
        let mut hits = row.init_candidates(count);
        for j in 0..count {
            let mut hit = hits.reborrow().get(j);
            hit.set_key(format!("item:{j}").as_str());
            hit.set_evidence(2);
            hit.set_raw_score(999.0);
        }
    }
    call.decode(&serialize::write_message_to_words(&message))
}

#[test]
fn ambiguity_survives_a_matching_title_in_every_position() {
    for decision in [
        Match::Ambiguous,
        Match::Partial,
        Match::Unresolved,
        Match::Failed,
        Match::Manual,
        Match::Ranked,
        Match::Unset,
    ] {
        let ids = ["10.5050/water"];
        assert!(sample(decision, "item:0", 1, &ids).is_err(), "{decision:?}");
        let read = sample(decision, "", 1, &ids);
        if matches!(decision, Match::Manual | Match::Ranked | Match::Unset) {
            assert!(read.is_err(), "{decision:?}");
            continue;
        }
        let answer = read.unwrap();
        for row in &answer.rows {
            assert!(row.verified().is_none());
            assert!(matches!(
                exchange::choice(TITLE, row),
                TextMatch::Closest(_)
            ));
        }
        let lines = exchange::batch_lines(&[TITLE.into(), TITLE.into()], &answer);
        assert_eq!(lines.lines().count(), 2);
        for (index, line) in lines.lines().enumerate() {
            let status = if matches!(decision, Match::Partial | Match::Failed) {
                "ERROR"
            } else {
                "NO CONFIDENT MATCH"
            };
            assert!(
                line.starts_with(&format!("{}. {status}", index + 1)),
                "{line}"
            );
            assert!(line.contains(TITLE), "{line}");
        }
    }
}

#[test]
fn a_resolver_answer_the_ranker_also_lists_is_kept() {
    let ids = ["10.1145/3626772.3657906", "10.1145/2009916.2010048"];
    let answer = sample(Match::Verified, "item:1", 2, &ids).unwrap();
    for row in &answer.rows {
        assert_eq!(row.verified().unwrap().metadata["doi"], ids[1]);
    }
}

#[test]
fn a_resolver_answer_absent_from_the_ranking_loses() {
    let ids = [
        "10.1007/978-3-030-15712-8_23",
        "10.18653/v1/d19-1612",
        "10.18653/v1/d19-1261",
    ];
    assert!(sample(Match::Verified, "item:2", 2, &ids).is_err());
}

#[test]
fn an_empty_ranking_cannot_authorize_a_selection() {
    let ids = ["10.1145/2009916.2010048"];
    assert!(sample(Match::Verified, "item:0", 0, &ids).is_err());
    assert!(sample(Match::Verified, "item:0", 1, &ids).is_ok());
}

#[test]
fn an_answer_without_a_doi_is_left_alone() {
    let answer = sample(Match::Verified, "item:0", 1, &[""]).unwrap();
    let chosen = answer.rows[0].verified().unwrap();
    assert_eq!(chosen.metadata["title"], TITLE);
    assert!(metadata_doi(&chosen.metadata).is_none());
}

#[test]
fn doi_comparison_ignores_case_and_the_doi_prefix() {
    let resolved = json!({"doi":"DOI:10.1145/2009916.2010048"});
    assert_eq!(
        metadata_doi(&resolved).as_deref(),
        Some("10.1145/2009916.2010048")
    );
    assert_eq!(
        metadata_doi(&json!({"doi": " doi:10.1/AB "})).as_deref(),
        Some("10.1/ab")
    );
}

fn ranked(payload: serde_json::Value) -> String {
    let call = Call::resolve(&[Query::new(Intent::Citation, "short reference")]).unwrap();
    let input = peer::Input {
        id: call.id(),
        action: Action::Words,
        data: serde_json::Value::Null,
    };
    let answer = call.decode(&peer::send(&input, &payload)).unwrap();
    exchange::ranked("short reference", &answer, &answer.rows[0], false)
}

#[test]
fn resolve_payload_does_not_repeat_the_chosen_paper() {
    let title = "Nanometre-scale thermometry in a living cell";
    let record = json!({"title":title,"journal":"RePEc: Research Papers in Economics"});
    let out = ranked(
        json!({"paper":record,"verification":{"status":"verified"},"candidates":[{"score":10000.0,"metadata":record}]}),
    );
    assert_eq!(out.matches(title).count(), 1, "{out}");
    assert_eq!(
        out.lines().filter(|l| l.contains("[score:")).count(),
        1,
        "{out}"
    );
    assert!(out.contains("Verified selection: 1."), "{out}");
}

#[test]
fn resolve_payload_keeps_genuinely_distinct_candidates() {
    let a = json!({"title":"A","doi":"10.1/a"});
    let out = ranked(
        json!({"paper":a,"verification":{"status":"verified"},"candidates":[
           {"score":9.0,"metadata":a},{"score":5.0,"metadata":{"title":"B","doi":"10.1/b"}}
        ]}),
    );
    let lines: Vec<_> = out.lines().filter(|l| l.contains("[score:")).collect();
    assert_eq!(lines.len(), 2, "{out}");
    assert!(lines[1].starts_with("2. ") && lines[1].contains("title: B"));
    assert!(lines[0].contains("[score:9.00]") && lines[0].contains("title: A"));
}

#[test]
fn reverse_lookup_payload_names_score_and_title() {
    let out = ranked(json!({"candidates":[{"score":95.0,"metadata":{
        "title":"Stimulated Optical Radiation in Ruby","doi":"10.1038/187493a0",
        "journal":"Nature","authors":[{"family":"Maiman","given":"T. H."}]
    }}]}));
    assert!(out.contains("[score:95.00]"));
    assert!(out.contains("title: Stimulated Optical Radiation in Ruby"));
    assert!(!out.contains("[confidence:"));
    assert!(!out.contains("Verified selection"));
}
