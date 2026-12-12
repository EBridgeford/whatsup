#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Reminders: announce once, stay quiet afterwards, and only record a successful notifier.

mod common;

use std::path::Path;

use whatsup_core::time::parse_rfc3339;

/// A notifier that appends its argv, one argument per line, to `log`.
fn logging_notifier(temp: &common::Temp, log: &Path) -> std::path::PathBuf {
    common::script(
        temp.path(),
        "notify.sh",
        &format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n", log.display()),
    )
}

fn calls(log: &Path) -> Vec<String> {
    match std::fs::read_to_string(log) {
        Ok(text) => text.lines().map(str::to_owned).collect(),
        Err(_) => Vec::new(),
    }
}

#[test]
fn a_due_event_is_announced_once_and_never_again() {
    let temp = common::Temp::new("remind", "dedup");
    let log = temp.file("calls.txt");
    let notifier = logging_notifier(&temp, &log);
    let start = parse_rfc3339("2026-12-12T12:30:00Z").unwrap();
    common::seed(
        &temp.profile(),
        "example",
        &[common::event("evt", "Standup", start, start + 1_800)],
    );

    let first = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--notifier",
            notifier.to_str().unwrap(),
        ],
    );
    first.success();
    assert_eq!(first.stdout, "due=1 notified=1\n");
    assert_eq!(first.stderr, "");
    let logged = calls(&log);
    assert_eq!(logged.len(), 3, "{logged:?}");
    assert_eq!(logged[0], "--app-name=whatsup");
    assert!(
        logged[1].starts_with("Standup at "),
        "unexpected title {:?}",
        logged[1]
    );
    assert_eq!(logged[2], "Room 1");

    // A second run of the same process shape stays quiet.
    let second = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--notifier",
            notifier.to_str().unwrap(),
        ],
    );
    second.success();
    assert_eq!(second.stdout, "due=0\n");
    assert_eq!(calls(&log).len(), 3, "the notifier ran again");

    // A brand-new process on the same profile is just as quiet: the dedup is durable.
    let third = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--notifier",
            notifier.to_str().unwrap(),
        ],
    );
    third.success();
    assert_eq!(third.stdout, "due=0\n");
    assert_eq!(calls(&log).len(), 3);
}

#[test]
fn a_dry_run_prints_the_reminder_and_marks_nothing() {
    let temp = common::Temp::new("remind", "dry-run");
    let log = temp.file("calls.txt");
    let notifier = logging_notifier(&temp, &log);
    let start = parse_rfc3339("2026-12-12T12:30:00Z").unwrap();
    common::seed(
        &temp.profile(),
        "example",
        &[common::event("evt", "Standup", start, start + 1_800)],
    );

    let dry = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--dry-run",
            "--notifier",
            notifier.to_str().unwrap(),
        ],
    );
    dry.success();
    let mut lines = dry.stdout.lines();
    assert_eq!(lines.next(), Some("due=1"));
    let title = lines.next().unwrap();
    assert!(title.starts_with("title=Standup at "), "{title}");
    assert_eq!(lines.next(), Some("body=Room 1"));
    assert!(calls(&log).is_empty(), "a dry run ran the notifier");

    let real = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--notifier",
            notifier.to_str().unwrap(),
        ],
    );
    real.success();
    assert_eq!(
        real.stdout, "due=1 notified=1\n",
        "the dry run marked something"
    );
    assert_eq!(calls(&log).len(), 3);
}

#[test]
fn a_failing_notifier_marks_nothing_and_the_next_run_retries() {
    let temp = common::Temp::new("remind", "failing");
    let failing = common::script(temp.path(), "fail.sh", "#!/bin/sh\nexit 1\n");
    let log = temp.file("calls.txt");
    let working = logging_notifier(&temp, &log);
    let start = parse_rfc3339("2026-12-12T12:30:00Z").unwrap();
    common::seed(
        &temp.profile(),
        "example",
        &[common::event("evt", "Standup", start, start + 1_800)],
    );

    let failed = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--notifier",
            failing.to_str().unwrap(),
        ],
    );
    failed.failed();
    assert!(failed.stderr.contains("exit"), "{}", failed.stderr);
    assert!(calls(&log).is_empty());

    let retry = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--notifier",
            working.to_str().unwrap(),
        ],
    );
    retry.success();
    assert_eq!(retry.stdout, "due=1 notified=1\n");
    assert_eq!(calls(&log).len(), 3);
}

#[test]
fn nothing_due_prints_one_line_and_runs_nothing() {
    let temp = common::Temp::new("remind", "nothing");
    let log = temp.file("calls.txt");
    let notifier = logging_notifier(&temp, &log);
    // An event far outside the lead and the grace period.
    let start = parse_rfc3339("2026-12-12T20:00:00Z").unwrap();
    common::seed(
        &temp.profile(),
        "example",
        &[common::event("evt", "Later", start, start + 1_800)],
    );
    let run = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--notifier",
            notifier.to_str().unwrap(),
        ],
    );
    run.success();
    assert_eq!(run.stdout, "due=0\n");
    assert!(calls(&log).is_empty());

    // A closer lead makes it due, proving --lead is applied.
    let wide = common::run(
        &temp.profile(),
        Some(common::NOW),
        &[
            "remind",
            "--no-sync",
            "--lead",
            "9h",
            "--notifier",
            notifier.to_str().unwrap(),
        ],
    );
    wide.success();
    assert_eq!(wide.stdout, "due=1 notified=1\n");
}
