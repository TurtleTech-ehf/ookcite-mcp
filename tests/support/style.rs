//! Styles peer shared by the in-process and child-process transport tests.
use std::time::Duration;

use capnp::{message, serialize};
use ookcite_mcp::{citation_capnp as wire, citations::MIME};
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

pub async fn mount(api: &MockServer, text: &'static str, delay: Duration, calls: u64) {
    Mock::given(method("POST"))
        .and(path("/api/citations"))
        .and(header("content-type", MIME))
        .and(header("accept", MIME))
        .respond_with(move |request: &Request| {
            let mut source = request.body.as_slice();
            let input =
                serialize::read_message(&mut source, message::ReaderOptions::new()).unwrap();
            assert!(source.is_empty());
            let req = input.get_root::<wire::request::Reader<'_>>().unwrap();
            assert_eq!(req.get_version(), 1);
            assert_ne!(req.get_request_id(), 0);
            let wire::request::Styles(page) = req.which().unwrap() else {
                panic!("expected a style page");
            };
            let page = page.unwrap();
            assert_eq!(page.get_text().unwrap().to_str().unwrap(), text);
            assert_eq!(page.get_offset(), 0);
            assert_eq!(page.get_limit(), if text.is_empty() { 50 } else { 15 });

            let mut out = message::Builder::new_default();
            let mut p = out.init_root::<wire::reply::Builder<'_>>();
            p.set_version(1);
            p.set_request_id(req.get_request_id());
            p.set_operation(wire::Operation::Styles);
            p.set_generation(7);
            p.set_policy(3);
            p.set_outcome(wire::Outcome::Ok);
            p.set_notice_state(wire::NoticeState::Current);
            p.set_notice_sequence(1);
            p.set_checked(12345);
            p.set_through(12345);
            let mut style = p.init_styles(1).get(0);
            style.set_id("ieee");
            style.set_title("IEEE");
            style.set_category("Numeric");
            ResponseTemplate::new(200)
                .set_delay(delay)
                .set_body_raw(serialize::write_message_to_words(&out), MIME)
        })
        .expect(calls)
        .mount(api)
        .await;
}
