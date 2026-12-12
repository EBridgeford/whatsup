#![allow(clippy::unwrap_used, clippy::expect_used)]

//! CalDAV end to end against a fake server: add, sync, reconcile, delete.

mod common;

use std::collections::BTreeSet;

use whatsup_core::caldav::basic_auth;
use whatsup_core::event::Status;
use whatsup_core::time::parse_rfc3339;
use whatsup_store::Reader;

const QUERY_DEFAULT: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_default.xml");
const QUERY_PERSONAL: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_personal.xml");

const UID: &str = "add65fb2-ebdb-455b-b346-8c8673064b27";
const PASSWORD: &str = "hunter2";

#[test]
fn caldav_sync_mirrors_the_server_and_reconciles_deleted_events() {
    let temp = common::Temp::new("caldav", "sync");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);

    let add = common::add_caldav(
        &temp,
        "example",
        &fake.base(),
        "kittens@example.com",
        PASSWORD,
    );
    add.success();
    assert_eq!(
        add.stdout,
        "account=example added kind=caldav access=read-only\n"
    );

    let secret = temp.profile().join("secrets").join("example.json");
    let text = std::fs::read_to_string(&secret).unwrap();
    assert!(text.contains(PASSWORD), "{text}");

    let sync = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    sync.success();
    assert_eq!(
        sync.stdout,
        "account=example ok=true events=6 upserted=6 deleted=0 incomplete=0 warnings=0\n"
    );
    assert_eq!(sync.stderr, "");

    // Every CalDAV request carried the Basic credentials.
    let expected_auth = basic_auth("kittens@example.com", PASSWORD);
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
    // The account's own URL was the CalDAV root the binary was given.
    assert!(
        requests
            .iter()
            .any(|request| request.target == "/" && request.method == "PROPFIND"),
        "{requests:?}"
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
        (
            common::CALDAV_DEFAULT,
            UID.to_owned(),
            "Weekly sync".to_owned(),
        ),
        (
            common::CALDAV_DEFAULT,
            format!("{UID}#20261216T200000Z"),
            "Weekly sync".to_owned(),
        ),
        (
            common::CALDAV_DEFAULT,
            format!("{UID}#20261217T200000Z"),
            "Weekly sync (moved)".to_owned(),
        ),
        (
            common::CALDAV_DEFAULT,
            format!("{UID}#20261218T200000Z"),
            "Weekly sync".to_owned(),
        ),
        (
            common::CALDAV_DEFAULT,
            "9b2f0c1e-5a4d-4e77-9c1b-2f8e6d0a3c11".to_owned(),
            "Ada's birthday".to_owned(),
        ),
        (
            common::CALDAV_PERSONAL,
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
        vec![
            common::CALDAV_DEFAULT.to_owned(),
            common::CALDAV_PERSONAL.to_owned()
        ]
    );

    // A second sync of unchanged data changes nothing.
    let again = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    again.success();
    assert_eq!(
        again.stdout,
        "account=example ok=true events=6 upserted=0 deleted=0 incomplete=0 warnings=0\n"
    );

    // The server drops one resource; the next sync deletes the event it held.
    fake.reset();
    common::register_caldav(
        &fake,
        &common::without_resource(QUERY_DEFAULT, "9b2f0c1e"),
        QUERY_PERSONAL,
    );
    let dropped = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    dropped.success();
    assert_eq!(
        dropped.stdout,
        "account=example ok=true events=5 upserted=0 deleted=1 incomplete=0 warnings=0\n"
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
    assert_eq!(state[0].account, "example");
    assert!(state[0].ok);
    assert_eq!(state[0].events, 5);
    assert_eq!(state[0].at, common::now_epoch());
}

/// A principal answer that points the sync at another host than the account's own.
const OFF_ORIGIN_PRINCIPAL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:multistatus xmlns:D="DAV:">
  <D:response>
    <D:href>/</D:href>
    <D:propstat>
      <D:prop>
        <D:current-user-principal>
          <D:href>https://other.example.com/dav/principals/user/kittens@example.com/</D:href>
        </D:current-user-principal>
      </D:prop>
      <D:status>HTTP/1.1 200 OK</D:status>
    </D:propstat>
  </D:response>
</D:multistatus>"#;

#[test]
fn a_sync_with_an_off_origin_principal_fails_without_sending_the_sign_in_there() {
    let temp = common::Temp::new("caldav", "off-origin");
    let fake = common::Fake::start();
    fake.on_path("PROPFIND", "/", 207, common::XML, OFF_ORIGIN_PRINCIPAL);

    common::add_caldav(
        &temp,
        "example",
        &fake.base(),
        "kittens@example.com",
        PASSWORD,
    )
    .success();

    let sync = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    sync.failed();
    assert_eq!(
        sync.stdout,
        "account=example ok=false events=0 upserted=0 deleted=0 incomplete=0 warnings=0\n"
    );
    assert!(
        sync.stderr.contains("pointed at another server"),
        "{}",
        sync.stderr
    );
    assert!(
        sync.stderr.contains("https://other.example.com:443"),
        "{}",
        sync.stderr
    );
    assert!(!sync.stderr.contains(PASSWORD), "{}", sync.stderr);
    assert!(
        !sync
            .stderr
            .contains(&basic_auth("kittens@example.com", PASSWORD)),
        "{}",
        sync.stderr
    );
    let requests = fake.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(requests[0].method, "PROPFIND");
    assert_eq!(requests[0].target, "/");
}

#[test]
fn syncing_one_named_account_leaves_the_others_alone() {
    let temp = common::Temp::new("caldav", "one-account");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);

    common::add_caldav(
        &temp,
        "example",
        &fake.base(),
        "kittens@example.com",
        PASSWORD,
    )
    .success();
    common::add_caldav(
        &temp,
        "other",
        "http://127.0.0.1:9/dav",
        "kittens@example.com",
        PASSWORD,
    )
    .success();

    let sync = common::run(
        &temp.profile(),
        Some(common::NOW),
        &["sync", "--account", "example"],
    );
    sync.success();
    assert_eq!(
        sync.stdout,
        "account=example ok=true events=6 upserted=6 deleted=0 incomplete=0 warnings=0\n"
    );

    let reader = Reader::open(&temp.profile()).unwrap();
    let states = reader.sync_states().unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].account, "example");

    let unknown = common::run(
        &temp.profile(),
        Some(common::NOW),
        &["sync", "--account", "nobody"],
    );
    unknown.failed();
    assert_eq!(unknown.stdout, "");
    assert!(
        unknown.stderr.contains("there is no account named nobody"),
        "{}",
        unknown.stderr
    );
}
