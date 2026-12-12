//! Every command, in text and JSON form, against the seeded fixture, with the exact
//! bytes each prints.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use common::{CALDAV, ME, Temp, account_only, accounts_only, query, run, seeded};

/// Run args with the fixture profile and assert the exact outcome.
fn expect(temp: &common::Temp, args: &[&str], stdout: &str, stderr: &str, status: i32) {
    let result = query(temp, args);
    assert_eq!(
        result.status, status,
        "exit code of {args:?}; stderr: {}",
        result.stderr
    );
    assert_eq!(result.stdout, stdout, "stdout of {args:?}");
    assert_eq!(result.stderr, stderr, "stderr of {args:?}");
}

#[test]
fn upcoming_text_is_one_line_per_event() {
    let temp = seeded("upcoming-text");
    // Start-paged: the Standup that began at 19:00 is not repeated, the cancelled
    // event is out, and the all-day Offsite starts after the window.
    expect(
        &temp,
        &["upcoming"],
        "\
2026-12-15 20:15\t2026-12-15 20:45\tDesign review\tRoom 2\tme@example.com\twork\te10
2026-12-15 20:30\t2026-12-15 21:30\tTeam lunch\tCafé\tcaldav@example.com\tpersonal\tf1
2026-12-15 23:00\t2026-12-15 23:30\tDeclined meeting\t\tme@example.com\twork\te4
2026-12-16 01:00\t2026-12-16 02:00\tCafé ☕ 会議\tZoom\tme@example.com\twork\te5
2026-12-16 03:00\t2026-12-16 04:00\tTab here Line  ESC[31mred\tLoc with newline\tme@example.com\twork\te6
",
        "",
        0,
    );
}

#[test]
fn upcoming_json_is_one_document() {
    let temp = seeded("upcoming-json");
    expect(
        &temp,
        &["upcoming", "--json"],
        "{\"after\":\"2026-12-15T19:59:59Z\",\"events\":[{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"work\",\"end\":\"2026-12-15T20:45:00Z\",\"end_local\":\"2026-12-15 20:45\",\"id\":\"e10\",\"location\":\"Room 2\",\"response\":\"accepted\",\"start\":\"2026-12-15T20:15:00Z\",\"start_local\":\"2026-12-15 20:15\",\"status\":\"confirmed\",\"title\":\"Design review\",\"uid\":\"e10@example.com\",\"url\":\"\"},{\"account\":\"caldav@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"personal\",\"end\":\"2026-12-15T21:30:00Z\",\"end_local\":\"2026-12-15 21:30\",\"id\":\"f1\",\"location\":\"Café\",\"response\":\"accepted\",\"start\":\"2026-12-15T20:30:00Z\",\"start_local\":\"2026-12-15 20:30\",\"status\":\"confirmed\",\"title\":\"Team lunch\",\"uid\":\"f1@example.com\",\"url\":\"\"},{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"work\",\"end\":\"2026-12-15T23:30:00Z\",\"end_local\":\"2026-12-15 23:30\",\"id\":\"e4\",\"location\":\"\",\"response\":\"declined\",\"start\":\"2026-12-15T23:00:00Z\",\"start_local\":\"2026-12-15 23:00\",\"status\":\"confirmed\",\"title\":\"Declined meeting\",\"uid\":\"e4@example.com\",\"url\":\"\"},{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"work\",\"end\":\"2026-12-16T02:00:00Z\",\"end_local\":\"2026-12-16 02:00\",\"id\":\"e5\",\"location\":\"Zoom\",\"response\":\"accepted\",\"start\":\"2026-12-16T01:00:00Z\",\"start_local\":\"2026-12-16 01:00\",\"status\":\"confirmed\",\"title\":\"Café ☕ 会議\",\"uid\":\"e5@example.com\",\"url\":\"\"},{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"work\",\"end\":\"2026-12-16T04:00:00Z\",\"end_local\":\"2026-12-16 04:00\",\"id\":\"e6\",\"location\":\"Loc\\twith\\nnewline\",\"response\":\"accepted\",\"start\":\"2026-12-16T03:00:00Z\",\"start_local\":\"2026-12-16 03:00\",\"status\":\"confirmed\",\"title\":\"Tab\\there\\nLine\\r\\nESC\\u001b[31mred\",\"uid\":\"e6@example.com\",\"url\":\"\"}],\"next_after\":\"2026-12-16T20:00:00Z\",\"truncated\":false,\"until\":\"2026-12-16T20:00:00Z\"}\n",
        "",
        0,
    );
}

#[test]
fn list_text_includes_the_all_day_event_last() {
    let temp = seeded("list-text");
    expect(
        &temp,
        &["list"],
        "\
2026-12-15 19:00\t2026-12-15 21:00\tStandup\tRoom 1\tme@example.com\tprimary\te1
2026-12-15 20:15\t2026-12-15 20:45\tDesign review\tRoom 2\tme@example.com\twork\te10
2026-12-15 20:30\t2026-12-15 21:30\tTeam lunch\tCafé\tcaldav@example.com\tpersonal\tf1
2026-12-15 23:00\t2026-12-15 23:30\tDeclined meeting\t\tme@example.com\twork\te4
2026-12-16 01:00\t2026-12-16 02:00\tCafé ☕ 会議\tZoom\tme@example.com\twork\te5
2026-12-16 03:00\t2026-12-16 04:00\tTab here Line  ESC[31mred\tLoc with newline\tme@example.com\twork\te6
2026-12-17\t2026-12-18\tOffsite\tHQ\tme@example.com\tprimary\te2
",
        "",
        0,
    );
}

#[test]
fn list_json_shows_all_day_events_as_dates() {
    let temp = seeded("list-json");
    expect(
        &temp,
        &["list", "--json"],
        "{\"events\":[{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"primary\",\"end\":\"2026-12-15T21:00:00Z\",\"end_local\":\"2026-12-15 21:00\",\"id\":\"e1\",\"location\":\"Room 1\",\"response\":\"accepted\",\"start\":\"2026-12-15T19:00:00Z\",\"start_local\":\"2026-12-15 19:00\",\"status\":\"confirmed\",\"title\":\"Standup\",\"uid\":\"e1@example.com\",\"url\":\"https://calendar.example.com/e1\"},{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"work\",\"end\":\"2026-12-15T20:45:00Z\",\"end_local\":\"2026-12-15 20:45\",\"id\":\"e10\",\"location\":\"Room 2\",\"response\":\"accepted\",\"start\":\"2026-12-15T20:15:00Z\",\"start_local\":\"2026-12-15 20:15\",\"status\":\"confirmed\",\"title\":\"Design review\",\"uid\":\"e10@example.com\",\"url\":\"\"},{\"account\":\"caldav@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"personal\",\"end\":\"2026-12-15T21:30:00Z\",\"end_local\":\"2026-12-15 21:30\",\"id\":\"f1\",\"location\":\"Café\",\"response\":\"accepted\",\"start\":\"2026-12-15T20:30:00Z\",\"start_local\":\"2026-12-15 20:30\",\"status\":\"confirmed\",\"title\":\"Team lunch\",\"uid\":\"f1@example.com\",\"url\":\"\"},{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"work\",\"end\":\"2026-12-15T23:30:00Z\",\"end_local\":\"2026-12-15 23:30\",\"id\":\"e4\",\"location\":\"\",\"response\":\"declined\",\"start\":\"2026-12-15T23:00:00Z\",\"start_local\":\"2026-12-15 23:00\",\"status\":\"confirmed\",\"title\":\"Declined meeting\",\"uid\":\"e4@example.com\",\"url\":\"\"},{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"work\",\"end\":\"2026-12-16T02:00:00Z\",\"end_local\":\"2026-12-16 02:00\",\"id\":\"e5\",\"location\":\"Zoom\",\"response\":\"accepted\",\"start\":\"2026-12-16T01:00:00Z\",\"start_local\":\"2026-12-16 01:00\",\"status\":\"confirmed\",\"title\":\"Café ☕ 会議\",\"uid\":\"e5@example.com\",\"url\":\"\"},{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"work\",\"end\":\"2026-12-16T04:00:00Z\",\"end_local\":\"2026-12-16 04:00\",\"id\":\"e6\",\"location\":\"Loc\\twith\\nnewline\",\"response\":\"accepted\",\"start\":\"2026-12-16T03:00:00Z\",\"start_local\":\"2026-12-16 03:00\",\"status\":\"confirmed\",\"title\":\"Tab\\there\\nLine\\r\\nESC\\u001b[31mred\",\"uid\":\"e6@example.com\",\"url\":\"\"},{\"account\":\"me@example.com\",\"all_day\":true,\"busy\":true,\"calendar\":\"primary\",\"end\":\"2026-12-18\",\"end_local\":\"2026-12-18\",\"id\":\"e2\",\"location\":\"HQ\",\"response\":\"accepted\",\"start\":\"2026-12-17\",\"start_local\":\"2026-12-17\",\"status\":\"confirmed\",\"title\":\"Offsite\",\"uid\":\"e2@example.com\",\"url\":\"\"}]}\n",
        "",
        0,
    );
}

#[test]
fn search_text_matches_the_description_and_percent_stays_literal() {
    let temp = seeded("search-text");
    let expected = "\
2026-12-01 10:00\t2026-12-01 11:00\tRetrospective\tRoom 5\tme@example.com\tprimary\te7
";
    expect(&temp, &["search", "retro"], expected, "", 0);
    expect(&temp, &["search", "100%"], expected, "", 0);
    expect(&temp, &["search", "%"], expected, "", 0);
    expect(&temp, &["search", "room 5"], expected, "", 0);
}

#[test]
fn search_json_is_one_document() {
    let temp = seeded("search-json");
    expect(
        &temp,
        &["search", "retro", "--json"],
        "{\"events\":[{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"primary\",\"end\":\"2026-12-01T11:00:00Z\",\"end_local\":\"2026-12-01 11:00\",\"id\":\"e7\",\"location\":\"Room 5\",\"response\":\"accepted\",\"start\":\"2026-12-01T10:00:00Z\",\"start_local\":\"2026-12-01 10:00\",\"status\":\"confirmed\",\"title\":\"Retrospective\",\"uid\":\"e7@example.com\",\"url\":\"\"}]}\n",
        "",
        0,
    );
    expect(&temp, &["search", "zzz"], "", "", 0);
    expect(
        &temp,
        &["search", "zzz", "--json"],
        "{\"events\":[]}\n",
        "",
        0,
    );
}

#[test]
fn list_text_drops_c1_controls_and_bidi_overrides() {
    let temp = Temp::new("list-hostile-unicode");
    common::add_account(&temp.profile(), &common::account(ME));
    let mut store = whatsup_store::Store::open(&temp.profile()).unwrap();
    // U+009B is the 8-bit CSI and U+202E a right-to-left override: a title carrying
    // them must not reach the terminal, but the rest of it must.
    let poisoned = common::titled(
        ME,
        "primary",
        "x1",
        common::at("2026-12-15T20:00:00Z"),
        common::at("2026-12-15T21:00:00Z"),
        "a\u{9b}31mb\u{202e}c",
    );
    common::sync(
        &mut store,
        ME,
        &[common::calendar("primary", "Primary")],
        vec![poisoned],
        common::state(ME, common::at("2026-12-15T19:00:00Z"), true, "ok", 1),
    );
    drop(store);
    let result = query(&temp, &["list"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert!(!result.stdout.contains('\u{9b}'), "{}", result.stdout);
    assert!(!result.stdout.contains('\u{202e}'), "{}", result.stdout);
    assert_eq!(
        result.stdout,
        "2026-12-15 20:00\t2026-12-15 21:00\ta31mbc\t\tme@example.com\tprimary\tx1\n"
    );
}

#[test]
fn show_text_prints_key_value_lines_with_the_description() {
    let temp = seeded("show-text");
    expect(
        &temp,
        &["show", ME, "primary", "e1"],
        "\
account: me@example.com
calendar: primary
id: e1
uid: e1@example.com
title: Standup
location: Room 1
start: 2026-12-15T19:00:00Z
end: 2026-12-15T21:00:00Z
start_local: 2026-12-15 19:00
end_local: 2026-12-15 21:00
all_day: false
status: confirmed
response: accepted
busy: true
url: https://calendar.example.com/e1
description: Daily sync
",
        "",
        0,
    );
}

#[test]
fn show_json_carries_the_description() {
    let temp = seeded("show-json");
    expect(
        &temp,
        &["show", ME, "primary", "e1", "--json"],
        "{\"event\":{\"account\":\"me@example.com\",\"all_day\":false,\"busy\":true,\"calendar\":\"primary\",\"description\":\"Daily sync\",\"end\":\"2026-12-15T21:00:00Z\",\"end_local\":\"2026-12-15 21:00\",\"id\":\"e1\",\"location\":\"Room 1\",\"response\":\"accepted\",\"start\":\"2026-12-15T19:00:00Z\",\"start_local\":\"2026-12-15 19:00\",\"status\":\"confirmed\",\"title\":\"Standup\",\"uid\":\"e1@example.com\",\"url\":\"https://calendar.example.com/e1\"}}\n",
        "",
        0,
    );
}

#[test]
fn show_of_a_missing_key_exits_one() {
    let temp = seeded("show-missing");
    expect(
        &temp,
        &["show", ME, "primary", "nope"],
        "",
        "whatsupctl: no event me@example.com primary nope\n",
        1,
    );
}

#[test]
fn show_prints_hostile_text_on_one_line() {
    let temp = seeded("show-hostile");
    let result = query(&temp, &["show", ME, "work", "e6"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    // Every control character is gone: tabs, newlines, carriage returns and escapes.
    assert!(result.stdout.contains("title: TabhereLineESC[31mred\n"));
    assert!(result.stdout.contains("location: Locwithnewline\n"));
    assert!(
        result
            .stdout
            .contains("description: desc with bell and [2Jclear\n")
    );
    assert!(
        !result
            .stdout
            .chars()
            .any(|c| c.is_ascii_control() && c != '\n'),
        "{}",
        result.stdout
    );
}

#[test]
fn accounts_text_and_json() {
    let temp = seeded("accounts");
    expect(
        &temp,
        &["accounts"],
        "\
caldav@example.com\tcaldav\taccess=read-only
me@example.com\tgoogle\taccess=read-only
",
        "",
        0,
    );
    expect(
        &temp,
        &["accounts", "--json"],
        "{\"accounts\":[{\"kind\":\"caldav\",\"name\":\"caldav@example.com\",\"rights\":{\"remote_writes\":false},\"url\":\"https://caldav.example.com\",\"username\":\"caldav@example.com\"},{\"kind\":\"google\",\"name\":\"me@example.com\",\"rights\":{\"remote_writes\":false},\"url\":\"\",\"username\":\"me@example.com\"}]}\n",
        "",
        0,
    );
}

#[test]
fn status_text_and_json_with_the_feed_id() {
    let temp = seeded("status");
    expect(
        &temp,
        &["status"],
        "\
caldav@example.com\t2026-12-15 18:30\tfailed\tsign-in is needed again: token expired\t1\taccess=read-only
me@example.com\t2026-12-15 19:00\tok\tok\t10\taccess=read-only
",
        "",
        0,
    );
    // The feed id is random per database, so the document is compared by value.
    let result = query(&temp, &["status", "--json"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    let document: serde_json::Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(
        document["accounts"],
        serde_json::json!([
            {"account": "caldav@example.com", "at": "2026-12-15T18:30:00Z", "events": 1, "message": "sign-in is needed again: token expired", "ok": false, "rights": {"remote_writes": false}},
            {"account": "me@example.com", "at": "2026-12-15T19:00:00Z", "events": 10, "message": "ok", "ok": true, "rights": {"remote_writes": false}},
        ])
    );
    assert_eq!(document["now"], "2026-12-15T20:00:00Z");
    let feed = document["feed"].as_str().unwrap();
    assert_eq!(feed.len(), 16, "{feed:?}");
    assert!(
        feed.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "{feed:?}"
    );
}

#[test]
fn status_of_an_account_never_synced() {
    let temp = account_only("status-never");
    expect(
        &temp,
        &["status"],
        "never@example.com\t-\tnever\t-\t0\taccess=read-only\n",
        "",
        0,
    );
    let result = query(&temp, &["status", "--json"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    let document: serde_json::Value = serde_json::from_str(&result.stdout).unwrap();
    assert_eq!(
        document["accounts"],
        serde_json::json!([
            {"account": "never@example.com", "at": null, "events": 0, "message": "", "ok": null, "rights": {"remote_writes": false}},
        ])
    );
}

#[test]
fn accounts_work_without_a_database_and_status_needs_one() {
    let temp = accounts_only("accounts-no-database");
    expect(
        &temp,
        &["accounts"],
        "new@example.com\tgoogle\taccess=modify\n",
        "",
        0,
    );
    expect(
        &temp,
        &["accounts", "--json"],
        "{\"accounts\":[{\"kind\":\"google\",\"name\":\"new@example.com\",\"rights\":{\"remote_writes\":true},\"url\":\"\",\"username\":\"new@example.com\"}]}\n",
        "",
        0,
    );
    // status reports last sync: a profile with no cache has nothing to report.
    let profile = temp.profile_arg();
    let status = query(&temp, &["status"]);
    assert_eq!(status.status, 1);
    assert!(status.stdout.is_empty());
    assert_eq!(
        status.stderr,
        format!("whatsupctl: no whatsup profile at {profile}; run `whatsup sync` first\n")
    );
}

#[test]
fn a_database_from_another_build_is_reported_verbatim() {
    let temp = seeded("schema-mismatch");
    // seeded() dropped its writer; drop the write-ahead companions too so the main
    // file alone is read. Stamping an older schema version on it is all an older
    // build would have left behind.
    let db = temp.profile().join(whatsup_store::DB_FILE);
    for suffix in ["-wal", "-shm"] {
        let mut name = db.as_os_str().to_owned();
        name.push(suffix);
        match fs::remove_file(std::path::PathBuf::from(name)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("could not remove {suffix}: {error}"),
        }
    }
    let mut header = fs::read(&db).unwrap();
    assert_eq!(&header[..16], b"SQLite format 3\0");
    header[60..64].copy_from_slice(&2i32.to_be_bytes());
    fs::write(&db, &header).unwrap();

    let profile = temp.profile_arg();
    let status = query(&temp, &["status"]);
    assert_eq!(status.status, 1);
    assert!(status.stdout.is_empty());
    assert_eq!(
        status.stderr,
        format!(
            "whatsupctl: the database at {profile} was written by a different whatsup \
             build; the next `whatsup sync` replaces it and fetches everything again \
             (accounts are kept; change-feed cursors start over)\n"
        )
    );
    // Accounts live in their own file, so the cache's version does not hide them.
    expect(
        &temp,
        &["accounts"],
        "\
caldav@example.com\tcaldav\taccess=read-only
me@example.com\tgoogle\taccess=read-only
",
        "",
        0,
    );
}

#[test]
fn a_malformed_accounts_file_is_one_sentence_naming_it() {
    let temp = Temp::new("accounts-malformed");
    let profile = temp.profile();
    fs::create_dir_all(&profile).unwrap();
    fs::write(
        profile.join(whatsup_store::ACCOUNTS_FILE),
        "{\"accounts\":[{\"name\":\"a\",\"kind\":\"google\",\"url\":\"\",\
         \"username\":\"a\",\"access\":\"read-only\"}]}",
    )
    .unwrap();

    let result = query(&temp, &["accounts"]);
    assert_eq!(result.status, 1);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        format!(
            "whatsupctl: {}/accounts.json: the accounts file's entry 1 has no \"secret\"\n",
            profile.display()
        )
    );
}

#[test]
fn help_version_and_usage_errors() {
    let help = run(&["help"]);
    assert_eq!(help.status, 0);
    assert!(help.stderr.is_empty());
    assert!(
        help.stdout.starts_with("usage: whatsupctl "),
        "{}",
        help.stdout
    );
    assert!(help.stdout.contains("  accounts\n"));
    assert!(help.stdout.contains("  changes [--after CURSOR]"));
    assert_eq!(run(&["--help"]).stdout, help.stdout);

    let version = run(&["--version"]);
    assert_eq!(version.status, 0);
    assert_eq!(
        version.stdout,
        format!(
            "whatsupctl {} rev={} schema={}\n",
            env!("CARGO_PKG_VERSION"),
            option_env!("WHATSUP_REV").unwrap_or("unknown"),
            whatsup_store::SCHEMA,
        )
    );
    assert!(version.stderr.is_empty());

    // An unknown command and an unknown flag print one sentence and then the usage.
    let unknown_command = run(&["bogus"]);
    assert_eq!(unknown_command.status, 1);
    assert!(unknown_command.stdout.is_empty());
    assert_eq!(
        unknown_command.stderr,
        format!("whatsupctl: unknown command bogus\n{}", help.stdout)
    );

    let unknown_flag = run(&["list", "--limit", "3"]);
    assert_eq!(unknown_flag.status, 1);
    assert!(unknown_flag.stdout.is_empty());
    assert_eq!(
        unknown_flag.stderr,
        format!("whatsupctl: unexpected argument --limit\n{}", help.stdout)
    );

    let no_command = run(&[]);
    assert_eq!(no_command.status, 1);
    assert_eq!(
        no_command.stderr,
        format!("whatsupctl: no command given\n{}", help.stdout)
    );

    let bad_hours = run(&["upcoming", "--hours", "0"]);
    assert_eq!(bad_hours.status, 1);
    assert_eq!(
        bad_hours.stderr,
        format!(
            "whatsupctl: --hours must be from 1 to 744, got 0\n{}",
            help.stdout
        )
    );

    let bad_type = run(&["changes", "--type", "event.moved"]);
    assert_eq!(bad_type.status, 1);
    assert!(bad_type.stderr.starts_with(
        "whatsupctl: --type must name one of event.added, event.changed, event.removed, \
         account.trouble, account.recovered, account.removed, not \"event.moved\"\n"
    ));
    assert!(bad_type.stderr.contains("usage: whatsupctl "));
}

#[test]
fn malformed_instants_exit_one_without_usage() {
    let temp = seeded("bad-instant");
    let result = query(&temp, &["list", "--from", "nonsense"]);
    assert_eq!(result.status, 1);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        "whatsupctl: invalid time: not an RFC 3339 instant: \"nonsense\"\n"
    );

    let bad_now = run(&["--now", "tomorrow", "status"]);
    assert_eq!(bad_now.status, 1);
    assert!(bad_now.stderr.starts_with("whatsupctl: invalid time: "));
    assert!(bad_now.stderr.contains("usage: whatsupctl "));
}

#[test]
fn every_query_uses_the_supplied_now() {
    let temp = seeded("now");
    // At 05:00 UTC the next day, only the all-day Offsite (17th) starts inside a 24
    // hour window: the timed events of the fixture are all in the past by then.
    let profile = temp.profile_arg();
    let result = run(&[
        "--profile",
        &profile,
        "--now",
        "2026-12-16T05:00:00Z",
        "upcoming",
    ]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert_eq!(
        result.stdout,
        "2026-12-17\t2026-12-18\tOffsite\tHQ\tme@example.com\tprimary\te2\n"
    );
}

#[test]
fn list_narrows_by_account_and_calendar() {
    let temp = seeded("list-filters");
    expect(
        &temp,
        &["list", "--account", CALDAV],
        "2026-12-15 20:30\t2026-12-15 21:30\tTeam lunch\tCafé\tcaldav@example.com\tpersonal\tf1\n",
        "",
        0,
    );
    expect(
        &temp,
        &["list", "--calendar", "primary"],
        "\
2026-12-15 19:00\t2026-12-15 21:00\tStandup\tRoom 1\tme@example.com\tprimary\te1
2026-12-17\t2026-12-18\tOffsite\tHQ\tme@example.com\tprimary\te2
",
        "",
        0,
    );
    // A calendar outside the window still holds nothing.
    expect(
        &temp,
        &["list", "--account", ME, "--calendar", "personal"],
        "",
        "",
        0,
    );
}

#[test]
fn calendars_text_and_json() {
    let temp = seeded("calendars");
    expect(
        &temp,
        &["calendars"],
        "\
caldav@example.com\tpersonal\tPersonal
me@example.com\tprimary\tPrimary
me@example.com\twork\tWork
",
        "",
        0,
    );
    expect(
        &temp,
        &["calendars", "--json"],
        "{\"calendars\":[{\"account\":\"caldav@example.com\",\"id\":\"personal\",\"name\":\"Personal\"},{\"account\":\"me@example.com\",\"id\":\"primary\",\"name\":\"Primary\"},{\"account\":\"me@example.com\",\"id\":\"work\",\"name\":\"Work\"}]}\n",
        "",
        0,
    );
}
