//! Window semantics at the edges: `upcoming` hours, `list` dates and RFC 3339
//! instants, `search` windows, and local time.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{NOW, edge_profile, midnight_profile, query, run_with, seeded};

#[test]
fn upcoming_window_edges() {
    let temp = edge_profile("window-edges");
    // Default 24 hours: the event that ended exactly at now is out; the one that
    // starts exactly at now, the zero-length one and the one two hours out are in.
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

    // One hour: [20:00, 21:00).
    let hour = query(&temp, &["upcoming", "--hours", "1"]);
    assert_eq!(
        hour.stdout,
        "\
2026-12-15 20:00\t2026-12-15 21:00\tStarted\t\tme@example.com\tc\tstarted
2026-12-15 20:30\t2026-12-15 20:30\tZero\t\tme@example.com\tc\tzero
"
    );

    // Two hours: [20:00, 22:00); the event at 22:00 is at the exclusive end.
    let two = query(&temp, &["upcoming", "--hours", "2"]);
    assert_eq!(two.stdout, hour.stdout);

    // Four hours reach it.
    let four = query(&temp, &["upcoming", "--hours", "4"]);
    assert_eq!(four.stdout, result.stdout);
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
            NOW,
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
        &["--profile", &profile, "--now", NOW, "upcoming"],
        "EST5",
        &[],
    );
    assert_eq!(est.status, 0, "{}", est.stderr);
    assert_eq!(
        est.stdout,
        "\
2026-12-15 14:00\t2026-12-15 16:00\tStandup\tRoom 1\tme@example.com\tprimary\te1
2026-12-15 15:15\t2026-12-15 15:45\tAlready warned\tRoom 2\tme@example.com\twork\te10
2026-12-15 15:30\t2026-12-15 16:30\tFastmail lunch\tCafé\tfastmail\tpersonal\tf1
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
2026-12-15 20:30\t2026-12-15 21:30\tFastmail lunch\tCafé\tfastmail\tpersonal\tf1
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
