#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The durable change feed, driven through the real binary and a fake CalDAV server:
//! additions, removals and changes, trouble and recovery, incomplete calendars, the
//! rolling window, and a cursor from a recreated database.

mod common;

use serde_json::{Value, json};
use whatsup_core::feed::CursorError;
use whatsup_core::time::format_rfc3339_utc;
use whatsup_store::Reader;

const QUERY_DEFAULT: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_default.xml");
const QUERY_PERSONAL: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_personal.xml");

const PASSWORD: &str = "hunter2";
const ADA: &str = "9b2f0c1e-5a4d-4e77-9c1b-2f8e6d0a3c11";

/// Adds the one CalDAV account these tests use and returns the temp profile's owner.
fn account(temp: &common::Temp, base: &str) {
    common::add_caldav(temp, "example", base, "kittens@example.com", PASSWORD).success();
}

/// One `list_changes` call, returning its structured content.
fn list_changes(mcp: &mut common::Mcp, id: i64, arguments: Value) -> Value {
    mcp.structured(json!(id), "list_changes", arguments)
}

/// The change rows of one page.
fn rows(page: &Value) -> Vec<Value> {
    page["changes"]
        .as_array()
        .unwrap_or_else(|| panic!("no changes array in {page}"))
        .clone()
}

/// The cursor of one page.
fn cursor_of(page: &Value) -> String {
    page["cursor"]
        .as_str()
        .unwrap_or_else(|| panic!("no cursor in {page}"))
        .to_owned()
}

#[test]
fn the_feed_reports_added_removed_and_changed_events_through_the_binary() {
    let temp = common::Temp::new("feed", "end-to-end");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    account(&temp, &fake.base());

    let first = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    first.success();
    assert_eq!(
        first.stdout,
        "account=example ok=true events=6 upserted=6 deleted=0 incomplete=0 warnings=0\n"
    );

    let mut mcp = common::Mcp::start(&temp.profile(), common::NOW);
    let page = list_changes(&mut mcp, 1, json!({}));
    let added = rows(&page);
    assert_eq!(added.len(), 6, "one event.added per synced event: {page}");
    for row in &added {
        assert_eq!(row["type"], "event.added", "{row}");
        assert_eq!(row["account"], "example", "{row}");
        assert_eq!(row["event"]["account"], "example", "{row}");
    }
    let ids: Vec<&str> = added
        .iter()
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&ADA), "{ids:?}");
    assert!(
        ids.iter().any(|id| id.ends_with("#20261217T200000Z")),
        "{ids:?}"
    );
    assert_eq!(page["has_more"], false);
    let after_first = cursor_of(&page);

    // A second, identical sync appends nothing and hands the same cursor back.
    let again = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    again.success();
    assert_eq!(
        again.stdout,
        "account=example ok=true events=6 upserted=0 deleted=0 incomplete=0 warnings=0\n"
    );
    let page = list_changes(&mut mcp, 2, json!({"after": after_first}));
    assert_eq!(page["changes"], json!([]), "{page}");
    assert_eq!(cursor_of(&page), after_first);

    // The server drops one resource: exactly one event.removed, with the last known form.
    fake.reset();
    common::register_caldav(
        &fake,
        &common::without_resource(QUERY_DEFAULT, ADA),
        QUERY_PERSONAL,
    );
    let dropped = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    dropped.success();
    assert_eq!(
        dropped.stdout,
        "account=example ok=true events=5 upserted=0 deleted=1 incomplete=0 warnings=0\n"
    );
    let page = list_changes(&mut mcp, 3, json!({"after": after_first}));
    let removed = rows(&page);
    assert_eq!(removed.len(), 1, "{page}");
    assert_eq!(removed[0]["type"], "event.removed", "{}", removed[0]);
    assert_eq!(removed[0]["account"], "example");
    assert_eq!(removed[0]["calendar"], common::CALDAV_DEFAULT);
    assert_eq!(removed[0]["id"], ADA);
    assert_eq!(removed[0]["start"], "2026-12-24");
    assert_eq!(removed[0]["event"]["id"], ADA);
    assert_eq!(removed[0]["event"]["title"], "Ada's birthday");
    let after_removal = cursor_of(&page);

    // The server renames an event: one event.changed carrying the new title.
    fake.reset();
    common::register_caldav(
        &fake,
        &common::without_resource(QUERY_DEFAULT, ADA)
            .replace("Weekly sync (moved)", "Weekly sync (renamed)"),
        QUERY_PERSONAL,
    );
    let renamed = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    renamed.success();
    assert_eq!(
        renamed.stdout,
        "account=example ok=true events=5 upserted=1 deleted=0 incomplete=0 warnings=0\n"
    );
    let page = list_changes(&mut mcp, 4, json!({"after": after_removal}));
    let changed = rows(&page);
    assert_eq!(changed.len(), 1, "{page}");
    assert_eq!(changed[0]["type"], "event.changed", "{}", changed[0]);
    assert_eq!(
        changed[0]["id"],
        "add65fb2-ebdb-455b-b346-8c8673064b27#20261217T200000Z"
    );
    assert_eq!(changed[0]["event"]["title"], "Weekly sync (renamed)");

    let (status, requests, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
    assert_eq!(requests, 4);
    assert_eq!(stderr, "");
}

#[test]
fn a_failing_sync_is_one_trouble_and_recovery_is_one_recovered() {
    let temp = common::Temp::new("feed", "trouble");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    account(&temp, &fake.base());

    let good = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    good.success();
    let mut mcp = common::Mcp::start(&temp.profile(), common::NOW);
    let cursor = cursor_of(&list_changes(&mut mcp, 1, json!({})));

    // The server starts answering 500.
    fake.reset();
    fake.on_path("PROPFIND", "/", 500, "text/plain", "boom");
    let failing = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    failing.failed();
    assert!(
        failing.stdout.starts_with(
            "account=example ok=false events=0 upserted=0 deleted=0 incomplete=0 warnings=0"
        ),
        "{}",
        failing.stdout
    );
    assert!(
        failing.stderr.contains("answered 500"),
        "{}",
        failing.stderr
    );
    let page = list_changes(&mut mcp, 2, json!({"after": cursor}));
    let troubled = rows(&page);
    assert_eq!(troubled.len(), 1, "{page}");
    assert_eq!(troubled[0]["type"], "account.trouble", "{}", troubled[0]);
    assert_eq!(troubled[0]["account"], "example");
    assert!(
        troubled[0]["message"]
            .as_str()
            .unwrap()
            .contains("answered 500"),
        "{}",
        troubled[0]
    );
    let after_trouble = cursor_of(&page);

    // A second failing sync appends nothing: the feed reports the transition only.
    let failing_again = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    failing_again.failed();
    let page = list_changes(&mut mcp, 3, json!({"after": after_trouble}));
    assert_eq!(page["changes"], json!([]), "{page}");
    assert_eq!(cursor_of(&page), after_trouble);

    // The server works again: one account.recovered, and nothing else changed.
    fake.reset();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    let recovered = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    recovered.success();
    assert_eq!(
        recovered.stdout,
        "account=example ok=true events=6 upserted=0 deleted=0 incomplete=0 warnings=0\n"
    );
    let page = list_changes(&mut mcp, 4, json!({"after": after_trouble}));
    let recovered_rows = rows(&page);
    assert_eq!(recovered_rows.len(), 1, "{page}");
    assert_eq!(recovered_rows[0]["type"], "account.recovered");

    let (status, requests, _stderr) = mcp.finish();
    assert!(status.success());
    assert_eq!(requests, 4);
}

#[test]
fn an_incomplete_calendar_is_never_a_reason_to_delete() {
    let temp = common::Temp::new("feed", "incomplete");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    account(&temp, &fake.base());

    let good = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    good.success();
    let mut mcp = common::Mcp::start(&temp.profile(), common::NOW);
    let cursor = cursor_of(&list_changes(&mut mcp, 1, json!({})));

    // One calendar's REPORT is refused while the other still answers.
    fake.reset();
    common::register_caldav_discovery(&fake);
    common::refuse_default_report(&fake, 403);
    fake.on_path(
        "REPORT",
        &format!("{}/", common::CALDAV_PERSONAL),
        207,
        common::XML,
        QUERY_PERSONAL,
    );
    let partial = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    partial.success();
    assert_eq!(
        partial.stdout,
        "account=example ok=true events=1 upserted=0 deleted=0 incomplete=1 warnings=1\n"
    );

    // Nothing was deleted from the incomplete calendar ...
    let page = list_changes(&mut mcp, 2, json!({"after": cursor}));
    assert_eq!(page["changes"], json!([]), "{page}");
    // ... and its events are all still cached.
    let listed = mcp.structured(
        json!(3),
        "list_events",
        json!({
            "from": "2026-12-14T00:00:00Z",
            "to": "2026-12-27T00:00:00Z",
            "include_cancelled": true,
        }),
    );
    let ids: Vec<&str> = listed["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 6, "{listed}");
    assert!(ids.contains(&ADA), "{ids:?}");
    assert!(
        ids.iter().any(|id| id.ends_with("#20261217T200000Z")),
        "{ids:?}"
    );

    let (status, requests, _stderr) = mcp.finish();
    assert!(status.success());
    assert_eq!(requests, 3);
}

#[test]
fn the_rolling_window_moving_on_is_not_an_upstream_deletion() {
    let temp = common::Temp::new("feed", "window");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    account(&temp, &fake.base());

    let good = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    good.success();
    let mut mcp = common::Mcp::start(&temp.profile(), common::NOW);
    let cursor = cursor_of(&list_changes(&mut mcp, 1, json!({})));

    // Forty days later the sync window has moved past every fixture event, while the
    // server still answers with the same data.
    let later = common::now_epoch() + 40 * 86_400;
    let later_text = format_rfc3339_utc(later);
    let aged = common::run(&temp.profile(), Some(&later_text), &["sync"]);
    aged.success();
    assert_eq!(
        aged.stdout,
        "account=example ok=true events=0 upserted=0 deleted=0 incomplete=0 warnings=0\n"
    );

    let page = list_changes(&mut mcp, 2, json!({"after": cursor}));
    let rows = rows(&page);
    assert!(
        rows.is_empty(),
        "aging out of the window is not an upstream change: {page}"
    );

    // Whatever is left in the cache aged out locally, without a feed row.
    let reader = Reader::open(&temp.profile()).unwrap();
    for event in reader.all_events().unwrap() {
        assert!(
            event.end >= later - 30 * 86_400,
            "{} ended before the prune horizon",
            event.key.id
        );
    }

    let (status, requests, _stderr) = mcp.finish();
    assert!(status.success());
    assert_eq!(requests, 2);
}

#[test]
fn a_cursor_from_a_deleted_and_recreated_profile_is_refused() {
    let temp = common::Temp::new("feed", "recreated");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    account(&temp, &fake.base());
    common::run(&temp.profile(), Some(common::NOW), &["sync"]).success();

    let old_cursor = {
        let mut mcp = common::Mcp::start(&temp.profile(), common::NOW);
        let cursor = cursor_of(&list_changes(&mut mcp, 1, json!({})));
        let (status, _requests, _stderr) = mcp.finish();
        assert!(status.success());
        cursor
    };

    // Deleting the profile and syncing again is the supported way across a change: the
    // recreated database has its own feed id, so the old cursor cannot be read after.
    std::fs::remove_dir_all(temp.profile()).unwrap();
    account(&temp, &fake.base());
    common::run(&temp.profile(), Some(common::NOW), &["sync"]).success();

    let mut mcp = common::Mcp::start(&temp.profile(), common::NOW);
    let sentence = mcp.refused(json!(1), "list_changes", json!({"after": old_cursor}));
    assert_eq!(sentence, CursorError::OtherFeed.to_string());

    // A fresh call starts a new cursor under the new feed id.
    let page = list_changes(&mut mcp, 2, json!({}));
    let fresh = cursor_of(&page);
    assert_ne!(
        fresh.split('-').next().unwrap(),
        old_cursor.split('-').next().unwrap()
    );
    assert!(!rows(&page).is_empty(), "{page}");

    let (status, requests, _stderr) = mcp.finish();
    assert!(status.success());
    assert_eq!(requests, 2);
}
