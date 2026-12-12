//! The durable change feed: exact text and JSON, paging, filters and the three
//! cursor refusals.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use common::{ME, Temp, account, add_account, at, calendar, query, seeded, state, sync, titled};
use whatsup_store::Store;

/// Build a profile with one deterministic history: two events first seen, then one
/// changed and one removed while another is added, then a failing sync, a working one
/// and finally the account's removal. Sequence numbers 1 to 8.
fn history(name: &str) -> Temp {
    let temp = Temp::new(name);
    add_account(&temp.profile(), &account(ME));
    let mut store = Store::open(&temp.profile()).unwrap();
    let calendars = [calendar("primary", "Primary")];
    let standup = titled(
        ME,
        "primary",
        "e1",
        at("2026-12-15T10:00:00Z"),
        at("2026-12-15T11:00:00Z"),
        "Standup",
    );
    let lunch = titled(
        ME,
        "primary",
        "e2",
        at("2026-12-15T12:00:00Z"),
        at("2026-12-15T13:00:00Z"),
        "Lunch",
    );
    sync(
        &mut store,
        ME,
        &calendars,
        vec![standup.clone(), lunch],
        state(ME, at("2026-12-15T18:00:00Z"), true, "ok", 2),
    );

    let mut extended = standup;
    extended.title = "Standup (extended)".to_owned();
    let review = titled(
        ME,
        "primary",
        "e3",
        at("2026-12-15T14:00:00Z"),
        at("2026-12-15T15:00:00Z"),
        "Review",
    );
    sync(
        &mut store,
        ME,
        &calendars,
        vec![extended, review],
        state(ME, at("2026-12-15T19:00:00Z"), true, "ok", 2),
    );

    store
        .record_sync(&state(
            ME,
            at("2026-12-15T20:00:00Z"),
            false,
            "sign-in is needed again: token expired",
            2,
        ))
        .unwrap();
    store
        .record_sync(&state(ME, at("2026-12-15T21:00:00Z"), true, "", 2))
        .unwrap();
    store
        .remove_account(ME, at("2026-12-15T22:00:00Z"))
        .unwrap();
    temp
}

/// This database's feed id.
fn feed(temp: &Temp) -> String {
    Store::open(&temp.profile()).unwrap().feed().unwrap()
}

/// The "cursor=<cursor> has_more=<bool>" line changes writes to stderr.
fn cursor_line(stderr: &str) -> (String, bool) {
    let line = stderr.trim_end();
    let rest = line
        .strip_prefix("cursor=")
        .unwrap_or_else(|| panic!("no cursor line: {stderr:?}"));
    let (cursor, has_more) = rest
        .split_once(" has_more=")
        .unwrap_or_else(|| panic!("no has_more field: {stderr:?}"));
    (cursor.to_owned(), has_more == "true")
}

#[test]
fn changes_text_is_one_line_per_change() {
    let temp = history("changes-text");
    let result = query(&temp, &["changes"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        "\
1\t2026-12-15 18:00\tevent.added\tme@example.com\tprimary\te1\t2026-12-15 10:00\tStandup
2\t2026-12-15 18:00\tevent.added\tme@example.com\tprimary\te2\t2026-12-15 12:00\tLunch
3\t2026-12-15 19:00\tevent.removed\tme@example.com\tprimary\te2\t2026-12-15 12:00\tLunch
4\t2026-12-15 19:00\tevent.changed\tme@example.com\tprimary\te1\t2026-12-15 10:00\tStandup (extended)
5\t2026-12-15 19:00\tevent.added\tme@example.com\tprimary\te3\t2026-12-15 14:00\tReview
6\t2026-12-15 20:00\taccount.trouble\tme@example.com\t\t\t\tsign-in is needed again: token expired
7\t2026-12-15 21:00\taccount.recovered\tme@example.com\t\t\t\t
8\t2026-12-15 22:00\taccount.removed\tme@example.com\t\t\t\t
"
    );
    assert_eq!(
        result.stderr,
        format!("cursor={}-8 has_more=false\n", feed(&temp))
    );
}

#[test]
fn changes_json_is_one_document() {
    let temp = history("changes-json");
    let expected = r#"{"changes":[{"account":"me@example.com","at":"2026-12-15T18:00:00Z","calendar":"primary","cursor":"FEED-1","event":{"account":"me@example.com","all_day":false,"busy":true,"calendar":"primary","description":"","end":"2026-12-15T11:00:00Z","end_local":"2026-12-15 11:00","id":"e1","location":"","response":"accepted","start":"2026-12-15T10:00:00Z","start_local":"2026-12-15 10:00","status":"confirmed","title":"Standup","uid":"e1@example.com","url":""},"id":"e1","seq":1,"start":"2026-12-15T10:00:00Z","type":"event.added"},{"account":"me@example.com","at":"2026-12-15T18:00:00Z","calendar":"primary","cursor":"FEED-2","event":{"account":"me@example.com","all_day":false,"busy":true,"calendar":"primary","description":"","end":"2026-12-15T13:00:00Z","end_local":"2026-12-15 13:00","id":"e2","location":"","response":"accepted","start":"2026-12-15T12:00:00Z","start_local":"2026-12-15 12:00","status":"confirmed","title":"Lunch","uid":"e2@example.com","url":""},"id":"e2","seq":2,"start":"2026-12-15T12:00:00Z","type":"event.added"},{"account":"me@example.com","at":"2026-12-15T19:00:00Z","calendar":"primary","cursor":"FEED-3","event":{"account":"me@example.com","all_day":false,"busy":true,"calendar":"primary","description":"","end":"2026-12-15T13:00:00Z","end_local":"2026-12-15 13:00","id":"e2","location":"","response":"accepted","start":"2026-12-15T12:00:00Z","start_local":"2026-12-15 12:00","status":"confirmed","title":"Lunch","uid":"e2@example.com","url":""},"id":"e2","seq":3,"start":"2026-12-15T12:00:00Z","type":"event.removed"},{"account":"me@example.com","at":"2026-12-15T19:00:00Z","calendar":"primary","cursor":"FEED-4","event":{"account":"me@example.com","all_day":false,"busy":true,"calendar":"primary","description":"","end":"2026-12-15T11:00:00Z","end_local":"2026-12-15 11:00","id":"e1","location":"","response":"accepted","start":"2026-12-15T10:00:00Z","start_local":"2026-12-15 10:00","status":"confirmed","title":"Standup (extended)","uid":"e1@example.com","url":""},"id":"e1","seq":4,"start":"2026-12-15T10:00:00Z","type":"event.changed"},{"account":"me@example.com","at":"2026-12-15T19:00:00Z","calendar":"primary","cursor":"FEED-5","event":{"account":"me@example.com","all_day":false,"busy":true,"calendar":"primary","description":"","end":"2026-12-15T15:00:00Z","end_local":"2026-12-15 15:00","id":"e3","location":"","response":"accepted","start":"2026-12-15T14:00:00Z","start_local":"2026-12-15 14:00","status":"confirmed","title":"Review","uid":"e3@example.com","url":""},"id":"e3","seq":5,"start":"2026-12-15T14:00:00Z","type":"event.added"},{"account":"me@example.com","at":"2026-12-15T20:00:00Z","cursor":"FEED-6","message":"sign-in is needed again: token expired","seq":6,"type":"account.trouble"},{"account":"me@example.com","at":"2026-12-15T21:00:00Z","cursor":"FEED-7","seq":7,"type":"account.recovered"},{"account":"me@example.com","at":"2026-12-15T22:00:00Z","cursor":"FEED-8","seq":8,"type":"account.removed"}],"cursor":"FEED-8","has_more":false}
"#;
    let result = query(&temp, &["changes", "--json"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert!(result.stderr.is_empty(), "{}", result.stderr);
    let expected = expected.replace("FEED", &feed(&temp));
    assert_eq!(result.stdout, expected);
}

#[test]
fn changes_paging_visits_every_row_once() {
    let temp = history("changes-paging");
    let mut seen: Vec<i64> = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..10 {
        let mut args = vec!["changes", "--limit", "3"];
        if let Some(after) = after.as_deref() {
            args.push("--after");
            args.push(after);
        }
        let result = query(&temp, &args);
        assert_eq!(result.status, 0, "{:?}: {}", args, result.stderr);
        seen.extend(
            result
                .stdout
                .lines()
                .map(|line| line.split('\t').next().unwrap().parse::<i64>().unwrap()),
        );
        let (cursor, has_more) = cursor_line(&result.stderr);
        if !has_more {
            assert_eq!(cursor, format!("{}-8", feed(&temp)));
            break;
        }
        after = Some(cursor);
    }
    assert_eq!(seen, vec![1, 2, 3, 4, 5, 6, 7, 8]);
}

#[test]
fn changes_filters_by_type() {
    let temp = history("changes-type-filter");
    let trouble = query(&temp, &["changes", "--type", "account.trouble"]);
    assert_eq!(trouble.status, 0, "{}", trouble.stderr);
    assert_eq!(
        trouble.stdout,
        "6\t2026-12-15 20:00\taccount.trouble\tme@example.com\t\t\t\tsign-in is needed again: token expired\n"
    );

    let events = query(
        &temp,
        &[
            "changes",
            "--type",
            "event.added",
            "--type",
            "event.removed",
        ],
    );
    assert_eq!(events.status, 0, "{}", events.stderr);
    assert_eq!(
        events
            .stdout
            .lines()
            .map(|line| line.split('\t').next().unwrap().to_owned())
            .collect::<Vec<String>>(),
        vec!["1", "2", "3", "5"]
    );

    let none = query(&temp, &["changes", "--json", "--type", "account.recovered"]);
    let value: serde_json::Value = serde_json::from_str(&none.stdout).unwrap();
    assert_eq!(value["changes"].as_array().unwrap().len(), 1);
    assert_eq!(value["changes"][0]["seq"], 7);
    assert_eq!(value["cursor"], format!("{}-7", feed(&temp)));
    assert_eq!(value["has_more"], false);
}

#[test]
fn changes_filters_by_account() {
    let temp = seeded("changes-account-filter");
    let result = query(&temp, &["changes", "--account", common::CALDAV]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    // The CalDAV account's only sync failed, so its feed holds its one event and the
    // account.trouble row that sync appended.
    assert_eq!(
        result.stdout,
        "\
11\t2026-12-15 18:30\tevent.added\tcaldav@example.com\tpersonal\tf1\t2026-12-15 20:30\tTeam lunch
12\t2026-12-15 18:30\taccount.trouble\tcaldav@example.com\t\t\t\tsign-in is needed again: token expired
"
    );
    // The filters stay in force across pages: asking after that row returns nothing.
    let (cursor, has_more) = cursor_line(&result.stderr);
    assert!(!has_more);
    let next = query(
        &temp,
        &["changes", "--account", common::CALDAV, "--after", &cursor],
    );
    assert_eq!(next.status, 0, "{}", next.stderr);
    assert_eq!(next.stdout, "");
    assert!(!cursor_line(&next.stderr).1);
}

#[test]
fn changes_refuses_an_unreadable_cursor() {
    let temp = history("changes-unreadable");
    let result = query(&temp, &["changes", "--after", "not-a-cursor"]);
    assert_eq!(result.status, 1);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        "whatsupctl: That cursor is not one whatsup issued.\n"
    );
}

#[test]
fn changes_refuses_a_cursor_from_another_feed() {
    let temp = history("changes-other-feed");
    let first = query(&temp, &["changes", "--limit", "1"]);
    assert_eq!(first.status, 0, "{}", first.stderr);
    let (cursor, has_more) = cursor_line(&first.stderr);
    assert!(has_more);

    // Recreating the profile gives the database a new feed id.
    fs::remove_dir_all(temp.profile()).unwrap();
    Store::open(&temp.profile()).unwrap();
    assert_eq!(
        whatsup_store::load_accounts(&temp.profile()).unwrap().len(),
        0,
        "the profile is fresh"
    );

    let result = query(&temp, &["changes", "--after", &cursor]);
    assert_eq!(result.status, 1);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        "whatsupctl: That cursor is from a different whatsup database: the local cache was \
         recreated since it was issued. Read the current state with list_events, then call \
         list_changes without after to start a new cursor.\n"
    );
}

#[test]
fn changes_refuses_a_cursor_whose_rows_were_dropped() {
    let temp = history("changes-expired");
    let first = query(&temp, &["changes", "--limit", "1"]);
    assert_eq!(first.status, 0, "{}", first.stderr);
    let (cursor, _has_more) = cursor_line(&first.stderr);

    // Retention drops the five rows recorded before 19:30.
    let mut store = Store::open(&temp.profile()).unwrap();
    store
        .prune(0, at("2026-12-15T19:30:00Z"))
        .expect("pruning the feed");

    let result = query(&temp, &["changes", "--after", &cursor]);
    assert_eq!(result.status, 1);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        "whatsupctl: Changes after that cursor have been dropped by retention. Read the current \
         state with list_events, then call list_changes without after.\n"
    );

    // Without a cursor the retained rows are still readable.
    let rest = query(&temp, &["changes"]);
    assert_eq!(rest.status, 0, "{}", rest.stderr);
    assert_eq!(
        rest.stdout
            .lines()
            .map(|line| line.split('\t').next().unwrap().to_owned())
            .collect::<Vec<String>>(),
        vec!["6", "7", "8"]
    );
}
