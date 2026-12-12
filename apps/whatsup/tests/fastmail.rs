#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Fastmail CalDAV end to end against a fake server: add, sync, dedup, delete.

mod common;

use std::collections::BTreeSet;

use whatsup_core::caldav::basic_auth;
use whatsup_core::event::Status;
use whatsup_core::time::parse_rfc3339;
use whatsup_store::Reader;

const PRINCIPAL: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/propfind_principal.xml");
const HOME: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/propfind_home.xml");
const CALENDARS: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/propfind_calendars.xml");
const QUERY_DEFAULT: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_default.xml");
const QUERY_PERSONAL: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_personal.xml");

const XML: &str = "application/xml; charset=utf-8";
const DEFAULT_CALENDAR: &str = "/dav/calendars/user/kittens@example.com/Default";
const PERSONAL_CALENDAR: &str = "/dav/calendars/user/kittens@example.com/Personal";
const UID: &str = "add65fb2-ebdb-455b-b346-8c8673064b27";

/// Serves the CalDAV fixtures, with `default_answer` standing in for the Default REPORT.
fn register(fake: &common::Fake, default_answer: &str) {
    fake.on_path("PROPFIND", "/", 207, XML, PRINCIPAL);
    fake.on_path(
        "PROPFIND",
        "/dav/principals/user/kittens@example.com/",
        207,
        XML,
        HOME,
    );
    fake.on_path(
        "PROPFIND",
        "/dav/calendars/user/kittens@example.com/",
        207,
        XML,
        CALENDARS,
    );
    fake.on_path(
        "REPORT",
        "/dav/calendars/user/kittens@example.com/Default/",
        207,
        XML,
        default_answer,
    );
    fake.on_path(
        "REPORT",
        "/dav/calendars/user/kittens@example.com/Personal/",
        207,
        XML,
        QUERY_PERSONAL,
    );
}

/// The Default REPORT answer with the Ada's-birthday resource cut out.
fn without_ada() -> String {
    let marker = QUERY_DEFAULT.find("9b2f0c1e").unwrap();
    let start = QUERY_DEFAULT[..marker].rfind("<D:response>").unwrap();
    let close =
        QUERY_DEFAULT[marker..].find("</D:response>").unwrap() + marker + "</D:response>".len();
    format!("{}{}", &QUERY_DEFAULT[..start], &QUERY_DEFAULT[close..])
}

#[test]
fn fastmail_sync_mirrors_caldav_and_reconciles_deleted_events() {
    let temp = common::Temp::new("fastmail", "sync");
    let fake = common::Fake::start();
    register(&fake, QUERY_DEFAULT);

    let add = common::run_with_stdin(
        &temp.profile(),
        None,
        &[
            "account",
            "add",
            "fastmail",
            "personal",
            "--user",
            "kittens@example.com",
            "--url",
            &fake.base(),
        ],
        "hunter2\n",
    );
    add.success();

    let secret = temp.profile().join("secrets").join("personal.json");
    let text = std::fs::read_to_string(&secret).unwrap();
    assert!(text.contains("hunter2"), "{text}");

    let sync = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    sync.success();
    assert_eq!(
        sync.stdout,
        "account=personal ok=true events=6 upserted=6 deleted=0 warnings=0\n"
    );
    assert_eq!(sync.stderr, "");

    // Every CalDAV request carried the Basic credentials.
    let expected_auth = basic_auth("kittens@example.com", "hunter2");
    let requests = fake.requests();
    assert!(requests.len() >= 5, "{} requests", requests.len());
    for request in &requests {
        assert_eq!(
            request.header("authorization"),
            Some(expected_auth.as_str()),
            "{} {}",
            request.method,
            request.target
        );
    }
    assert!(
        requests
            .iter()
            .any(|request| request.method == "REPORT" && request.body.contains("<C:expand"))
    );

    let reader = Reader::open(&temp.profile()).unwrap();
    let events = reader.all_events().unwrap();
    assert_eq!(events.len(), 6);
    let seen: BTreeSet<(String, String, String)> = events
        .iter()
        .map(|event| {
            (
                event.key.calendar.clone(),
                event.key.id.clone(),
                event.title.clone(),
            )
        })
        .collect();
    let expected: BTreeSet<(String, String, String)> = [
        (DEFAULT_CALENDAR, UID.to_owned(), "Weekly sync".to_owned()),
        (
            DEFAULT_CALENDAR,
            format!("{UID}#20261216T200000Z"),
            "Weekly sync".to_owned(),
        ),
        (
            DEFAULT_CALENDAR,
            format!("{UID}#20261217T200000Z"),
            "Weekly sync (moved)".to_owned(),
        ),
        (
            DEFAULT_CALENDAR,
            format!("{UID}#20261218T200000Z"),
            "Weekly sync".to_owned(),
        ),
        (
            DEFAULT_CALENDAR,
            "9b2f0c1e-5a4d-4e77-9c1b-2f8e6d0a3c11".to_owned(),
            "Ada's birthday".to_owned(),
        ),
        (
            PERSONAL_CALENDAR,
            "6d0a3f8b-2c1e-4a7b-9f10-111213141516".to_owned(),
            "Dentist".to_owned(),
        ),
    ]
    .into_iter()
    .map(|(calendar, id, title)| (calendar.to_owned(), id, title))
    .collect();
    assert_eq!(seen, expected);

    let by_id = |id: &str| {
        events
            .iter()
            .find(|event| event.key.id == id)
            .unwrap_or_else(|| panic!("no event with id {id}"))
    };
    let first = by_id(UID);
    assert_eq!(first.start, parse_rfc3339("2026-12-15T20:00:00Z").unwrap());
    assert_eq!(first.end, parse_rfc3339("2026-12-15T21:00:00Z").unwrap());
    assert!(!first.all_day);
    assert_eq!(first.status, Status::Confirmed);
    let moved = by_id(&format!("{UID}#20261217T200000Z"));
    assert_eq!(moved.start, parse_rfc3339("2026-12-17T21:30:00Z").unwrap());
    assert_eq!(moved.title, "Weekly sync (moved)");
    let cancelled = by_id(&format!("{UID}#20261218T200000Z"));
    assert_eq!(cancelled.status, Status::Cancelled);
    let birthday = by_id("9b2f0c1e-5a4d-4e77-9c1b-2f8e6d0a3c11");
    assert!(birthday.all_day);
    assert_eq!(
        birthday.start,
        parse_rfc3339("2026-12-24T00:00:00Z").unwrap()
    );
    assert_eq!(birthday.end, parse_rfc3339("2026-12-25T00:00:00Z").unwrap());
    assert!(!birthday.busy);
    let dentist = by_id("6d0a3f8b-2c1e-4a7b-9f10-111213141516");
    assert_eq!(dentist.location, "12 Oak Street");

    let calendars = reader.calendars().unwrap();
    let ids: Vec<String> = calendars
        .iter()
        .map(|(_, calendar)| calendar.id.clone())
        .collect();
    assert_eq!(
        ids,
        vec![DEFAULT_CALENDAR.to_owned(), PERSONAL_CALENDAR.to_owned()]
    );

    // A second sync of unchanged data changes nothing.
    let again = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    again.success();
    assert_eq!(
        again.stdout,
        "account=personal ok=true events=6 upserted=0 deleted=0 warnings=0\n"
    );

    // The server drops one resource; the next sync deletes the event it held.
    fake.reset();
    register(&fake, &without_ada());
    let dropped = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    dropped.success();
    assert_eq!(
        dropped.stdout,
        "account=personal ok=true events=5 upserted=0 deleted=1 warnings=0\n"
    );
    let reader = Reader::open(&temp.profile()).unwrap();
    let events = reader.all_events().unwrap();
    assert_eq!(events.len(), 5);
    assert!(
        events.iter().all(|event| event.title != "Ada's birthday"),
        "the dropped event is still cached"
    );

    let state = reader.sync_states().unwrap();
    assert_eq!(state.len(), 1);
    assert_eq!(state[0].account, "personal");
    assert!(state[0].ok);
    assert_eq!(state[0].events, 5);
    assert_eq!(state[0].at, common::now_epoch());
}
