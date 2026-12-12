//! Window semantics at the edges: upcoming's start paging, list dates and RFC 3339
//! instants, search windows, and local time.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{
    ME, Temp, account, add_account, at, calendar, edge_profile, midnight_profile, query, run_with,
    seeded, state, sync, titled,
};
use whatsup_store::Store;

#[test]
fn upcoming_window_edges() {
    let temp = edge_profile("window-edges");
    // Start paging: the event that ended exactly at now never starts inside the window,
    // the one that starts exactly at now does, and so do the zero-length one and the
    // one two hours out.
    let result = query(&temp, &["upcoming"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        "\
2026-12-15 20:00\t2026-12-15 21:00\tStarted\t\tme@example.com\tc\tstarted
2026-12-15 20:30\t2026-12-15 20:30\tZero\t\tme@example.com\tc\tzero
2026-12-15 22:00\t2026-12-15 23:00\tNext\t\tme@example.com\tc\tnext
"
    );
    assert!(!result.stdout.contains("Ended"));
    assert!(result.stderr.is_empty(), "{}", result.stderr);

    // One hour: (19:59:59, 21:00].
    let hour = query(&temp, &["upcoming", "--hours", "1"]);
    assert_eq!(
        hour.stdout,
        "\
2026-12-15 20:00\t2026-12-15 21:00\tStarted\t\tme@example.com\tc\tstarted
2026-12-15 20:30\t2026-12-15 20:30\tZero\t\tme@example.com\tc\tzero
"
    );

    // Two hours reach the 22:00 event: the end of the range is inclusive.
    let two = query(&temp, &["upcoming", "--hours", "2"]);
    assert_eq!(two.stdout, result.stdout);

    // The window is relative to now, not to after.
    let late = query(
        &temp,
        &[
            "upcoming",
            "--after",
            "2026-12-15T20:10:00Z",
            "--hours",
            "2",
        ],
    );
    assert_eq!(
        late.stdout,
        "\
2026-12-15 20:30\t2026-12-15 20:30\tZero\t\tme@example.com\tc\tzero
2026-12-15 22:00\t2026-12-15 23:00\tNext\t\tme@example.com\tc\tnext
"
    );

    // An after at or past the end of the window is a usage-free error.
    let behind = query(
        &temp,
        &[
            "upcoming",
            "--after",
            "2026-12-15T21:00:00Z",
            "--hours",
            "1",
        ],
    );
    assert_eq!(behind.status, 1);
    assert_eq!(
        behind.stderr,
        "whatsupctl: --after must be before the end of the window, which is now plus 1 hours (2026-12-15T21:00:00Z)\n"
    );
}

#[test]
fn upcoming_limit_truncates_and_reports_next_after_on_stderr() {
    let temp = seeded("upcoming-limit");
    let first = query(&temp, &["upcoming", "--limit", "1"]);
    assert_eq!(first.status, 0, "{}", first.stderr);
    assert_eq!(
        first.stdout,
        "2026-12-15 20:15\t2026-12-15 20:45\tDesign review\tRoom 2\tme@example.com\twork\te10\n"
    );
    assert_eq!(first.stderr, "next_after=2026-12-15T20:15:00Z\n");

    let document = query(&temp, &["upcoming", "--limit", "1", "--json"]);
    assert_eq!(document.status, 0, "{}", document.stderr);
    assert!(document.stderr.is_empty(), "{}", document.stderr);
    let value: serde_json::Value = serde_json::from_str(&document.stdout).unwrap();
    assert_eq!(value["truncated"], true);
    assert_eq!(value["next_after"], "2026-12-15T20:15:00Z");
    assert_eq!(value["after"], "2026-12-15T19:59:59Z");
    assert_eq!(value["until"], "2026-12-16T20:00:00Z");
    assert_eq!(value["events"].as_array().unwrap().len(), 1);
    assert_eq!(value["events"][0]["id"], "e10");
}

/// Events spread over three days, two of them starting at the very same instant, one
/// before the range and one after it.
fn paging_profile(name: &str) -> Temp {
    let temp = Temp::new(name);
    add_account(&temp.profile(), &account(ME));
    let mut store = Store::open(&temp.profile()).unwrap();
    let events = vec![
        titled(
            ME,
            "c",
            "before",
            at("2026-12-15T10:00:00Z"),
            at("2026-12-15T11:00:00Z"),
            "Before",
        ),
        titled(
            ME,
            "c",
            "a1",
            at("2026-12-15T21:00:00Z"),
            at("2026-12-15T21:30:00Z"),
            "A1",
        ),
        titled(
            ME,
            "c",
            "b1",
            at("2026-12-16T08:00:00Z"),
            at("2026-12-16T08:30:00Z"),
            "B1",
        ),
        titled(
            ME,
            "c",
            "b2",
            at("2026-12-16T08:00:00Z"),
            at("2026-12-16T08:30:00Z"),
            "B2",
        ),
        titled(
            ME,
            "c",
            "c1",
            at("2026-12-16T09:00:00Z"),
            at("2026-12-16T09:30:00Z"),
            "C1",
        ),
        titled(
            ME,
            "c",
            "d1",
            at("2026-12-17T12:00:00Z"),
            at("2026-12-17T12:30:00Z"),
            "D1",
        ),
        titled(
            ME,
            "c",
            "e1",
            at("2026-12-18T19:00:00Z"),
            at("2026-12-18T19:30:00Z"),
            "E1",
        ),
        titled(
            ME,
            "c",
            "after",
            at("2026-12-18T21:00:00Z"),
            at("2026-12-18T21:30:00Z"),
            "After",
        ),
    ];
    sync(
        &mut store,
        ME,
        &[calendar("c", "C")],
        events,
        state(ME, at("2026-12-15T19:00:00Z"), true, "ok", 8),
    );
    temp
}

#[test]
fn upcoming_after_chaining_covers_the_range_once() {
    let temp = paging_profile("upcoming-chain");
    let mut collected: Vec<String> = Vec::new();
    let mut after: Option<String> = None;
    for _ in 0..20 {
        let mut args = vec!["upcoming", "--hours", "72", "--limit", "1"];
        if let Some(after) = after.as_deref() {
            args.push("--after");
            args.push(after);
        }
        let result = query(&temp, &args);
        assert_eq!(result.status, 0, "{:?}: {}", args, result.stderr);
        for line in result.stdout.lines() {
            collected.push(line.rsplit('\t').next().unwrap().to_owned());
        }
        match result.stderr.strip_prefix("next_after=") {
            Some(next) => after = Some(next.trim().to_owned()),
            None => {
                assert!(result.stderr.is_empty(), "{}", result.stderr);
                break;
            }
        }
    }
    // Two events share a start instant, so limit 1 returns both and the next page can
    // never repeat or skip one.
    assert_eq!(collected, vec!["a1", "b1", "b2", "c1", "d1", "e1"]);

    // The whole range in one call is that same set, in that same order.
    let whole = query(&temp, &["upcoming", "--hours", "72"]);
    assert_eq!(whole.status, 0, "{}", whole.stderr);
    let ids: Vec<String> = whole
        .stdout
        .lines()
        .map(|line| line.rsplit('\t').next().unwrap().to_owned())
        .collect();
    assert_eq!(ids, collected);
}

#[test]
fn list_accepts_dates_and_rfc3339() {
    let temp = seeded("list-window");
    let offsite = "2026-12-17\t2026-12-18\tOffsite\tHQ\tme@example.com\tprimary\te2\n";
    let dates = query(
        &temp,
        &["list", "--from", "2026-12-17", "--to", "2026-12-18"],
    );
    assert_eq!(dates.status, 0, "{}", dates.stderr);
    assert_eq!(dates.stdout, offsite);

    // The same window written as RFC 3339 with a -06:00 offset.
    let instants = query(
        &temp,
        &[
            "list",
            "--from",
            "2026-12-16T18:00:00-06:00",
            "--to",
            "2026-12-17T18:00:00-06:00",
        ],
    );
    assert_eq!(instants.stdout, offsite);

    let retrospective = "\
2026-12-01 10:00\t2026-12-01 11:00\tRetrospective\tRoom 5\tme@example.com\tprimary\te7
";
    let rfc3339 = query(
        &temp,
        &[
            "list",
            "--from",
            "2026-12-01T04:00:00-06:00",
            "--to",
            "2026-12-01T05:30:00-06:00",
        ],
    );
    assert_eq!(rfc3339.stdout, retrospective);

    // An inverted window holds nothing.
    let inverted = query(
        &temp,
        &["list", "--from", "2026-12-18", "--to", "2026-12-17"],
    );
    assert_eq!(inverted.status, 0);
    assert_eq!(inverted.stdout, "");
}

#[test]
fn dates_mean_local_midnight() {
    let temp = midnight_profile("local-midnight");
    let both = "\
2026-12-16 03:00\t2026-12-16 03:30\tEarly\t\tme@example.com\tc\tearly
2026-12-16 06:00\t2026-12-16 06:30\tLate\t\tme@example.com\tc\tlate
";
    let utc = query(
        &temp,
        &["list", "--from", "2026-12-16", "--to", "2026-12-17"],
    );
    assert_eq!(utc.status, 0, "{}", utc.stderr);
    assert_eq!(utc.stdout, both);

    // Five hours west of UTC, 2026-12-16 starts at 05:00Z, so the 03:00Z event is out.
    let profile = temp.profile_arg();
    let est = run_with(
        &[
            "--profile",
            &profile,
            "--now",
            common::NOW,
            "list",
            "--from",
            "2026-12-16",
            "--to",
            "2026-12-17",
        ],
        "EST5",
        &[],
    );
    assert_eq!(est.status, 0, "{}", est.stderr);
    assert_eq!(
        est.stdout,
        "2026-12-16 01:00\t2026-12-16 01:30\tLate\t\tme@example.com\tc\tlate\n"
    );
}

#[test]
fn text_output_uses_the_local_zone() {
    let temp = seeded("local-zone");
    let profile = temp.profile_arg();
    let est = run_with(
        &["--profile", &profile, "--now", common::NOW, "upcoming"],
        "EST5",
        &[],
    );
    assert_eq!(est.status, 0, "{}", est.stderr);
    assert_eq!(
        est.stdout,
        "\
2026-12-15 15:15\t2026-12-15 15:45\tDesign review\tRoom 2\tme@example.com\twork\te10
2026-12-15 15:30\t2026-12-15 16:30\tTeam lunch\tCafé\tcaldav@example.com\tpersonal\tf1
2026-12-15 18:00\t2026-12-15 18:30\tDeclined meeting\t\tme@example.com\twork\te4
2026-12-15 20:00\t2026-12-15 21:00\tCafé ☕ 会議\tZoom\tme@example.com\twork\te5
2026-12-15 22:00\t2026-12-15 23:00\tTab here Line  ESC[31mred\tLoc with newline\tme@example.com\twork\te6
"
    );
}

#[test]
fn search_windows_default_to_the_last_thirty_and_next_366_days() {
    let temp = seeded("search-window");
    let ancient = "2026-10-01 10:00\t2026-10-01 11:00\tAncient\t\tme@example.com\tprimary\te8\n";
    let future = "2028-01-01 10:00\t2028-01-01 11:00\tFar future\t\tme@example.com\tprimary\te9\n";

    // Outside the default window on both sides.
    assert_eq!(query(&temp, &["search", "Ancient"]).stdout, "");
    assert_eq!(query(&temp, &["search", "Far future"]).stdout, "");

    // Inside once the window is widened explicitly.
    assert_eq!(
        query(
            &temp,
            &[
                "search",
                "Ancient",
                "--from",
                "2026-09-01",
                "--to",
                "2026-11-01"
            ]
        )
        .stdout,
        ancient
    );
    assert_eq!(
        query(
            &temp,
            &[
                "search",
                "Far future",
                "--from",
                "2027-12-01",
                "--to",
                "2028-02-01"
            ]
        )
        .stdout,
        future
    );

    // A window that excludes the match returns nothing.
    assert_eq!(
        query(
            &temp,
            &[
                "search",
                "Retrospective",
                "--from",
                "2026-12-02",
                "--to",
                "2026-12-03"
            ]
        )
        .stdout,
        ""
    );
}

#[test]
fn search_folds_case_over_title_location_and_description() {
    let temp = seeded("search-case");
    let dialects = "\
2026-12-15 20:30\t2026-12-15 21:30\tTeam lunch\tCafé\tcaldav@example.com\tpersonal\tf1
2026-12-16 01:00\t2026-12-16 02:00\tCafé ☕ 会議\tZoom\tme@example.com\twork\te5
";
    assert_eq!(query(&temp, &["search", "CAFÉ"]).stdout, dialects);
    assert_eq!(
        query(&temp, &["search", "ZOOM"]).stdout,
        "2026-12-16 01:00\t2026-12-16 02:00\tCafé ☕ 会議\tZoom\tme@example.com\twork\te5\n"
    );
    assert_eq!(
        query(&temp, &["search", "100%"]).stdout,
        "2026-12-01 10:00\t2026-12-01 11:00\tRetrospective\tRoom 5\tme@example.com\tprimary\te7\n"
    );
    // "line" is in "Declined meeting" as well as in the hostile title.
    let line = query(&temp, &["search", "line"]);
    assert!(line.stdout.contains("Declined meeting"));
    assert!(line.stdout.contains("Tab here Line  ESC[31mred"));
}

#[test]
fn event_lines_never_carry_control_characters() {
    let temp = seeded("control-characters");
    let result = query(&temp, &["list"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert!(
        result
            .stdout
            .chars()
            .all(|c| c == '\t' || c == '\n' || !c.is_ascii_control()),
        "{}",
        result.stdout
    );
    assert!(!result.stdout.contains('\u{1b}'));
    // The escape became harmless text and the tab and newline became spaces.
    assert!(
        result
            .stdout
            .contains("Tab here Line  ESC[31mred\tLoc with newline")
    );
}
