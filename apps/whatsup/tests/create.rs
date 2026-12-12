#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Creating one event upstream through the MCP server and the local fake server:
//! google and caldav requests, the one-request rule, the refusals that send nothing,
//! and the sync that makes the new event visible to the read tools.

mod common;

use std::path::Path;

use serde_json::{Value, json};
use whatsup_core::create::{self, event_id};
use whatsup_core::event::{Calendar, NewEvent};
use whatsup_core::sync::SyncPlan;
use whatsup_core::time::parse_rfc3339;
use whatsup_store::{Access, Account, AccountKind, Store, SyncState};

const QUERY_DEFAULT: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_default.xml");
const QUERY_PERSONAL: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_personal.xml");

const JSON: &str = "application/json";
const TOKEN_ANSWER: &str =
    r#"{"access_token":"at-1","expires_in":3599,"token_type":"Bearer","refresh_token":"rt-1"}"#;
const CALENDAR_LIST: &str = r#"{"items":[{"id":"me@example.com","summary":"Me"}]}"#;

/// Puts a google account and its secret straight into a profile.
fn seed_google(profile: &Path, base: &str, access: Access) {
    std::fs::create_dir_all(profile.join("secrets")).unwrap();
    std::fs::write(
        profile.join("secrets").join("work.json"),
        r#"{"client_id":"id.apps.example.com","client_secret":"client-secret","refresh_token":"rt-1"}"#,
    )
    .unwrap();
    let lock = whatsup_store::ProfileLock::acquire(profile).unwrap();
    whatsup_store::put_account(
        &lock,
        &Account {
            name: "work".to_owned(),
            kind: AccountKind::Google,
            url: base.to_owned(),
            username: String::new(),
            access,
            secret: "file:work.json".to_owned(),
        },
    )
    .unwrap();
}

/// Puts a google account whose API base is `base` and its secret straight into a profile,
/// and caches the one calendar a create must find there, all without any network.
fn seed_google_at(profile: &Path, base: &str) {
    std::fs::create_dir_all(profile.join("secrets")).unwrap();
    std::fs::write(
        profile.join("secrets").join("work.json"),
        r#"{"client_id":"id.apps.example.com","client_secret":"client-secret","refresh_token":"rt-1"}"#,
    )
    .unwrap();
    let lock = whatsup_store::ProfileLock::acquire(profile).unwrap();
    whatsup_store::put_account(
        &lock,
        &Account {
            name: "work".to_owned(),
            kind: AccountKind::Google,
            url: base.to_owned(),
            username: String::new(),
            access: Access::Modify,
            secret: "file:work.json".to_owned(),
        },
    )
    .unwrap();
    let mut store = Store::open(profile).unwrap();
    store
        .apply_sync(
            "work",
            &[Calendar {
                id: "me@example.com".to_owned(),
                name: "Me".to_owned(),
            }],
            &SyncPlan {
                upsert: Vec::new(),
                delete: Vec::new(),
            },
            &SyncState {
                account: "work".to_owned(),
                at: 1_796_500_000,
                ok: true,
                message: String::new(),
                events: 0,
            },
        )
        .unwrap();
}

/// The token, calendar list and event list answers one google sync needs.
fn register_google(fake: &common::Fake, events: &str) {
    fake.on(
        "POST",
        |target| target.ends_with("/token"),
        200,
        JSON,
        TOKEN_ANSWER,
    );
    fake.on(
        "GET",
        |target| target.contains("/calendarList?"),
        200,
        JSON,
        CALENDAR_LIST,
    );
    fake.on(
        "GET",
        |target| target.contains("/events?"),
        200,
        JSON,
        events,
    );
}

fn register_insert(fake: &common::Fake, status: u16, body: &str) {
    fake.on(
        "POST",
        |target| target.contains("/events?sendUpdates=none"),
        status,
        JSON,
        body,
    );
}

/// One google event resource, as `events.insert` answers it.
fn event_body(id: &str, title: &str) -> String {
    format!(
        r#"{{"id":"{id}","iCalUID":"{id}","summary":"{title}","location":"Room 1","description":"Bring notes","start":{{"dateTime":"2026-12-15T14:00:00Z"}},"end":{{"dateTime":"2026-12-15T15:00:00Z"}},"status":"confirmed","htmlLink":"https://example.com/e"}}"#
    )
}

/// The event every google create test asks for.
fn lunch() -> NewEvent {
    NewEvent {
        calendar: "me@example.com".to_owned(),
        title: "Lunch with Sam".to_owned(),
        location: "Room 1".to_owned(),
        description: "Bring notes".to_owned(),
        start: parse_rfc3339("2026-12-15T14:00:00Z").unwrap(),
        end: parse_rfc3339("2026-12-15T15:00:00Z").unwrap(),
        all_day: false,
    }
}

/// The `create_event` arguments for `new`.
fn arguments(new: &NewEvent) -> Value {
    json!({
        "account": "work",
        "calendar": new.calendar,
        "title": new.title,
        "start": "2026-12-15T14:00:00Z",
        "end": "2026-12-15T15:00:00Z",
        "location": new.location,
        "description": new.description,
    })
}

/// The insert requests the fake saw.
fn inserts(fake: &common::Fake) -> Vec<common::Recorded> {
    fake.requests()
        .into_iter()
        .filter(|request| {
            request.method == "POST" && request.target.contains("/events?sendUpdates=none")
        })
        .collect()
}

/// Seeds an account, syncs so its one calendar is cached, and grants `opencode`.
fn prepared(temp: &common::Temp, fake: &common::Fake, access: Access) {
    seed_google(&temp.profile(), &fake.base(), access);
    register_google(fake, r#"{"items":[]}"#);
    common::run(&temp.profile(), Some(common::NOW), &["sync"]).success();
    common::write_grant(&temp.profile(), "opencode", true);
}

#[test]
fn a_granted_client_creates_one_event_and_the_sync_makes_it_visible() {
    let temp = common::Temp::new("create", "google");
    let fake = common::Fake::start();
    prepared(&temp, &fake, Access::Modify);

    let new = lunch();
    let id = event_id(&new);
    let body = event_body(&id, "Lunch with Sam");
    fake.reset();
    register_google(&fake, &format!(r#"{{"items":[{body}]}}"#));
    register_insert(&fake, 200, &body);

    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    let answer = mcp.structured(json!(1), "create_event", arguments(&new));
    assert_eq!(answer["status"], "created", "{answer}");
    assert_eq!(answer["account"], "work");
    assert_eq!(answer["calendar"], "me@example.com");
    assert_eq!(answer["id"], id);
    assert_eq!(answer["event"]["title"], "Lunch with Sam", "{answer}");
    assert_eq!(answer["event"]["description"], "Bring notes", "{answer}");
    assert_eq!(answer["sync"]["accounts"][0]["account"], "work", "{answer}");
    assert_eq!(answer["sync"]["accounts"][0]["ok"], true, "{answer}");

    // The cache is filled by the sync the create ran, not by the create itself.
    let shown = mcp.structured(
        json!(2),
        "get_event",
        json!({"account": "work", "calendar": "me@example.com", "id": id}),
    );
    assert_eq!(shown["event"]["title"], "Lunch with Sam", "{shown}");

    let sent = inserts(&fake);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let request = &sent[0];
    assert!(
        request.target.ends_with("/events?sendUpdates=none"),
        "{}",
        request.target
    );
    assert_eq!(request.header("authorization"), Some("Bearer at-1"));
    assert_eq!(request.header("content-type"), Some("application/json"));
    let fields: Value = serde_json::from_str(&request.body).unwrap();
    assert_eq!(fields["id"], id);
    assert_eq!(fields["summary"], "Lunch with Sam");
    assert_eq!(fields["location"], "Room 1");
    assert_eq!(fields["description"], "Bring notes");
    assert_eq!(fields["start"]["dateTime"], "2026-12-15T14:00:00Z");
    assert_eq!(fields["end"]["dateTime"], "2026-12-15T15:00:00Z");
    assert_eq!(
        fields["extendedProperties"]["private"]["whatsup"],
        "created"
    );
    assert!(fields.get("attendees").is_none(), "{fields}");
    assert!(fields.get("recurrence").is_none(), "{fields}");
    assert_eq!(request.body.matches(&id).count(), 1, "{}", request.body);

    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn a_conflict_answers_exists_and_writes_nothing() {
    let temp = common::Temp::new("create", "google-conflict");
    let fake = common::Fake::start();
    prepared(&temp, &fake, Access::Modify);

    let new = lunch();
    let id = event_id(&new);
    fake.reset();
    register_google(&fake, r#"{"items":[]}"#);
    register_insert(&fake, 409, "{}");

    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    let answer = mcp.structured(json!(1), "create_event", arguments(&new));
    assert_eq!(answer["status"], "exists", "{answer}");
    assert_eq!(answer["id"], id);
    assert!(
        answer.get("event").is_none(),
        "an existing event is not reported as created: {answer}"
    );
    assert_eq!(answer["sync"]["accounts"][0]["account"], "work", "{answer}");
    assert_eq!(inserts(&fake).len(), 1);
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn a_google_base_off_this_machine_is_refused_before_the_secret_or_a_request() {
    let temp = common::Temp::new("create", "google-off-machine");
    seed_google_at(&temp.profile(), "https://evil.example/base");
    common::write_grant(&temp.profile(), "opencode", true);

    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    let refusal = mcp.refused(json!(1), "create_event", arguments(&lunch()));
    // The base check, not a transport failure and not a secret read.
    assert_eq!(
        refusal,
        "this account's API base is not on this machine, so whatsup will not send its \
         sign-in there; add the account again without --api-base"
    );
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn a_read_only_account_is_refused_and_the_server_sees_nothing() {
    let temp = common::Temp::new("create", "google-read-only");
    let fake = common::Fake::start();
    prepared(&temp, &fake, Access::ReadOnly);

    let new = lunch();
    fake.reset();
    let before = fake.requests().len();
    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    let refusal = mcp.refused(json!(1), "create_event", arguments(&new));
    assert_eq!(
        refusal,
        "The account work is read-only: whatsup may not create events in it."
    );
    assert_eq!(fake.requests().len(), before, "{:?}", fake.requests());
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn no_grant_file_is_refused_and_the_server_sees_nothing() {
    let temp = common::Temp::new("create", "google-no-grant");
    let fake = common::Fake::start();
    seed_google(&temp.profile(), &fake.base(), Access::Modify);
    register_google(&fake, r#"{"items":[]}"#);
    common::run(&temp.profile(), Some(common::NOW), &["sync"]).success();

    let new = lunch();
    fake.reset();
    let before = fake.requests().len();
    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    let refusal = mcp.refused(json!(1), "create_event", arguments(&new));
    assert_eq!(
        refusal,
        "Creating events is off for the client opencode. Only a person can turn it on, by running `whatsup agents allow opencode` in a terminal."
    );
    assert_eq!(fake.requests().len(), before, "{:?}", fake.requests());
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn a_server_started_without_a_client_is_refused_and_reaches_nothing() {
    let temp = common::Temp::new("create", "google-no-client");
    let fake = common::Fake::start();
    prepared(&temp, &fake, Access::Modify);

    let new = lunch();
    fake.reset();
    let before = fake.requests().len();
    let mut mcp = common::Mcp::start(&temp.profile(), common::NOW);
    let refusal = mcp.refused(json!(1), "create_event", arguments(&new));
    assert!(
        refusal.starts_with("Creating events is off: this server was started without --client"),
        "{refusal}"
    );
    assert!(refusal.contains("whatsup agents allow NAME"), "{refusal}");
    assert_eq!(fake.requests().len(), before, "{:?}", fake.requests());
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn an_uncached_calendar_is_refused_and_reaches_nothing() {
    let temp = common::Temp::new("create", "google-unknown-calendar");
    let fake = common::Fake::start();
    prepared(&temp, &fake, Access::Modify);

    let mut new = lunch();
    new.calendar = "nope@example.com".to_owned();
    fake.reset();
    let before = fake.requests().len();
    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    let refusal = mcp.refused(json!(1), "create_event", arguments(&new));
    assert_eq!(
        refusal,
        "The account work has no calendar with id nope@example.com in the cache. Call list_calendars, after sync if it is new."
    );
    assert_eq!(fake.requests().len(), before, "{:?}", fake.requests());
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn a_grant_revoked_while_the_server_runs_stops_the_next_call() {
    let temp = common::Temp::new("create", "google-revoked");
    let fake = common::Fake::start();
    prepared(&temp, &fake, Access::Modify);

    let new = lunch();
    fake.reset();
    register_google(&fake, r#"{"items":[]}"#);
    register_insert(&fake, 409, "{}");

    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    let first = mcp.structured(json!(1), "create_event", arguments(&new));
    assert_eq!(first["status"], "exists", "{first}");
    common::remove_grants(&temp.profile());
    let refusal = mcp.refused(json!(2), "create_event", arguments(&new));
    assert_eq!(
        refusal,
        "Creating events is off for the client opencode. Only a person can turn it on, by running `whatsup agents allow opencode` in a terminal."
    );
    assert_eq!(inserts(&fake).len(), 1, "the revoked call wrote again");
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn a_caldav_create_puts_one_resource_and_a_conflict_answers_exists() {
    let temp = common::Temp::new("create", "caldav");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    common::add_caldav_with_access(
        &temp,
        "example",
        &fake.base(),
        "kittens@example.com",
        "hunter2",
        "modify",
    )
    .success();
    common::run(&temp.profile(), Some(common::NOW), &["sync"]).success();
    common::write_grant(&temp.profile(), "opencode", true);

    let new = NewEvent {
        calendar: common::CALDAV_DEFAULT.to_owned(),
        title: "Planning".to_owned(),
        location: String::new(),
        description: String::new(),
        start: parse_rfc3339("2026-12-16T10:00:00Z").unwrap(),
        end: parse_rfc3339("2026-12-16T11:00:00Z").unwrap(),
        all_day: false,
    };
    let id = event_id(&new);
    let target = format!("{}/{id}.ics", common::CALDAV_DEFAULT);
    let arguments = json!({
        "account": "example",
        "calendar": new.calendar,
        "title": new.title,
        "start": "2026-12-16T10:00:00Z",
        "end": "2026-12-16T11:00:00Z",
    });
    let path = target.clone();
    fake.on("PUT", move |seen| seen == path, 201, "text/plain", "");

    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    let answer = mcp.structured(json!(1), "create_event", arguments.clone());
    assert_eq!(answer["status"], "created", "{answer}");
    assert_eq!(answer["account"], "example");
    assert_eq!(answer["id"], id);
    assert_eq!(answer["event"]["title"], "Planning", "{answer}");
    assert_eq!(
        answer["sync"]["accounts"][0]["account"], "example",
        "{answer}"
    );

    let puts: Vec<common::Recorded> = fake
        .requests()
        .into_iter()
        .filter(|request| request.method == "PUT")
        .collect();
    assert_eq!(puts.len(), 1, "{puts:?}");
    let put = &puts[0];
    assert_eq!(put.target, target);
    assert_eq!(put.header("if-none-match"), Some("*"));
    assert_eq!(
        put.header("content-type"),
        Some("text/calendar; charset=utf-8")
    );
    assert!(put.header("authorization").is_some(), "{:?}", put.headers);
    for needle in [
        "BEGIN:VCALENDAR",
        &format!("UID:{id}"),
        "SUMMARY:Planning",
        "X-WHATSUP-CREATED:1",
        "END:VCALENDAR",
    ] {
        assert!(put.body.contains(needle), "{}: {}", needle, put.body);
    }
    assert!(put.body.contains("\r\n"), "{}", put.body);

    // A second create of the same event is refused upstream: 412 means it exists.
    fake.reset();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    let path = target.clone();
    fake.on("PUT", move |seen| seen == path, 412, "text/plain", "");
    let puts_before = fake
        .requests()
        .into_iter()
        .filter(|request| request.method == "PUT")
        .count();
    let again = mcp.structured(json!(2), "create_event", arguments);
    assert_eq!(again["status"], "exists", "{again}");
    assert_eq!(again["id"], id);
    assert!(again.get("event").is_none(), "{again}");
    assert_eq!(
        fake.requests()
            .into_iter()
            .filter(|request| request.method == "PUT")
            .count(),
        puts_before + 1,
        "the conflict was one more PUT and nothing else"
    );
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
}

#[test]
fn the_arguments_are_checked_before_either_tier_or_calendar() {
    let temp = common::Temp::new("create", "arguments");
    let fake = common::Fake::start();
    prepared(&temp, &fake, Access::Modify);
    fake.reset();
    let before = fake.requests().len();
    let mut mcp = common::Mcp::start_with_client(&temp.profile(), common::NOW, "opencode");
    // Mixed time forms are the invalid-arguments path, not a refusal, and send nothing.
    let answer = mcp.request(
        json!(1),
        "tools/call",
        json!({
            "name": "create_event",
            "arguments": {
                "account": "work",
                "calendar": "me@example.com",
                "title": "Lunch",
                "start": "2026-12-15T14:00:00Z",
                "end": "2026-12-16",
            },
            "_meta": common::meta(),
        }),
    );
    assert_eq!(answer["error"]["code"], -32602, "{answer}");
    assert_eq!(
        answer["error"]["message"],
        "start and end must both be RFC 3339 instants or both YYYY-MM-DD dates",
        "{answer}"
    );
    assert_eq!(fake.requests().len(), before, "{:?}", fake.requests());
    let (status, _answers, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
    // `create` itself is reachable for the core's own checks.
    assert!(create::check(&lunch()).is_ok());
}
