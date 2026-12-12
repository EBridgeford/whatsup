//! The read-only guarantees: the profile is untouched, a missing profile is not
//! created, the sources never mention a write path, and the dependency list is the
//! four offline crates.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::time::SystemTime;

use common::{Temp, accounts_only, modes, query, run, run_with, seeded, snapshot};

/// Every command, in both output forms.
const COMMANDS: &[&[&str]] = &[
    &["upcoming"],
    &["upcoming", "--json"],
    &["upcoming", "--hours", "4", "--limit", "2"],
    &[
        "upcoming",
        "--after",
        "2026-12-15T21:00:00Z",
        "--hours",
        "6",
    ],
    &["list"],
    &["list", "--json"],
    &[
        "list",
        "--from",
        "2026-12-01",
        "--to",
        "2026-12-31",
        "--include-cancelled",
    ],
    &[
        "list",
        "--account",
        "me@example.com",
        "--calendar",
        "primary",
    ],
    &["search", "retro"],
    &["search", "%", "--json"],
    &[
        "search",
        "Ancient",
        "--from",
        "2026-09-01",
        "--to",
        "2026-11-01",
    ],
    &["show", "me@example.com", "primary", "e1"],
    &["show", "me@example.com", "work", "e6", "--json"],
    &["changes"],
    &["changes", "--json"],
    &["changes", "--limit", "2", "--type", "event.added"],
    &["changes", "--account", "me@example.com"],
    &["calendars"],
    &["calendars", "--json"],
    &["accounts"],
    &["accounts", "--json"],
    &["status"],
    &["status", "--json"],
];

/// The only stderr text a successful command may write: the paging positions.
fn progress_only(stderr: &str) -> bool {
    stderr
        .lines()
        .all(|line| line.starts_with("cursor=") || line.starts_with("next_after="))
}

/// Run every command, follow a cursor, then run one failing query and the commands
/// that need no profile.
fn execute_all(temp: &Temp) {
    for args in COMMANDS {
        let result = query(temp, args);
        assert_eq!(result.status, 0, "{args:?}: {}", result.stderr);
        assert!(progress_only(&result.stderr), "{args:?}: {}", result.stderr);
    }
    // Following the feed is a read too.
    let first = query(temp, &["changes", "--limit", "1"]);
    assert_eq!(first.status, 0, "{}", first.stderr);
    let cursor = first
        .stderr
        .trim_end()
        .strip_prefix("cursor=")
        .and_then(|line| line.split_once(" has_more="))
        .map(|(cursor, _)| cursor.to_owned())
        .expect("changes prints its cursor on stderr");
    let followed = query(temp, &["changes", "--after", &cursor]);
    assert_eq!(followed.status, 0, "{}", followed.stderr);
    assert!(progress_only(&followed.stderr), "{}", followed.stderr);

    let missing = query(temp, &["show", "me@example.com", "primary", "nope"]);
    assert_eq!(missing.status, 1);
    assert!(missing.stderr.starts_with("whatsupctl: no event "));
    let unknown = query(temp, &["frobnicate"]);
    assert_eq!(unknown.status, 1);
    assert_eq!(run(&["help"]).status, 0);
    assert_eq!(run(&["--version"]).status, 0);
}

/// The accounts file, byte for byte and mtime included: whatsupctl never writes it.
fn assert_accounts_untouched(
    before: &BTreeMap<String, (u64, u64, SystemTime)>,
    after: &BTreeMap<String, (u64, u64, SystemTime)>,
) {
    let name = whatsup_store::ACCOUNTS_FILE;
    let before_entry = before
        .get(name)
        .unwrap_or_else(|| panic!("the fixture has no {name}"));
    let after_entry = after
        .get(name)
        .unwrap_or_else(|| panic!("{name} disappeared"));
    assert_eq!(before_entry, after_entry, "the accounts file moved");
}

/// The whole profile, file by file. SQLite's -shm WAL index is shared memory, not
/// database content: every connection that attaches to a WAL database rewrites its
/// read-mark slots (the read-only binary included), so its bytes cannot take part in a
/// byte-identity check. Everything else must not move: the same files, the same bytes
/// in the database and its write-ahead log, and the same mtime on the database.
fn assert_unchanged(
    before: &BTreeMap<String, (u64, u64, SystemTime)>,
    after: &BTreeMap<String, (u64, u64, SystemTime)>,
) {
    let names = |files: &BTreeMap<String, (u64, u64, SystemTime)>| {
        files.keys().cloned().collect::<Vec<String>>()
    };
    assert_eq!(
        names(before),
        names(after),
        "the profile's file list changed"
    );
    for (name, (length, hash, modified)) in before {
        let (length_after, hash_after, modified_after) = after
            .get(name)
            .unwrap_or_else(|| panic!("{name} disappeared"));
        assert_eq!(length, length_after, "{name} changed length");
        if name != "whatsup.sqlite-shm" {
            assert_eq!(hash, hash_after, "{name} changed contents");
        }
        if name == whatsup_store::DB_FILE {
            assert_eq!(modified, modified_after, "the database mtime changed");
        }
    }
}

#[test]
fn every_command_leaves_a_quiescent_profile_untouched() {
    let temp = seeded("read-only-quiescent");
    let before = snapshot(&temp.profile());
    assert!(before.contains_key(whatsup_store::DB_FILE));
    assert!(before.contains_key(whatsup_store::ACCOUNTS_FILE));
    // The fixture is as private as a write path leaves a profile.
    let modes_before = modes(&temp.profile());
    assert_eq!(modes_before["."], 0o700, "the profile is shared");
    assert_eq!(modes_before[whatsup_store::DB_FILE], 0o600);
    assert_eq!(modes_before[whatsup_store::ACCOUNTS_FILE], 0o600);

    execute_all(&temp);
    assert_unchanged(&before, &snapshot(&temp.profile()));
    assert_accounts_untouched(&before, &snapshot(&temp.profile()));
    // Reading never chmods, a database companion SQLite rewrites included.
    assert_eq!(
        modes(&temp.profile()),
        modes_before,
        "reading changed a mode"
    );
    // A second pass proves the outcome is stable, not a one-off warm-up.
    execute_all(&temp);
    assert_unchanged(&before, &snapshot(&temp.profile()));
    assert_accounts_untouched(&before, &snapshot(&temp.profile()));
    assert_eq!(
        modes(&temp.profile()),
        modes_before,
        "reading changed a mode"
    );
}

#[test]
fn every_command_leaves_an_open_profile_untouched() {
    let temp = seeded("read-only-open");
    // A live writer handle: WAL mode, the WAL-index in place. Reads must still leave
    // every database byte alone.
    let _store = whatsup_store::Store::open(&temp.profile()).unwrap();
    assert_eq!(
        whatsup_store::load_accounts(&temp.profile()).unwrap().len(),
        2,
        "the handle is live"
    );
    let before = snapshot(&temp.profile());
    let modes_before = modes(&temp.profile());
    execute_all(&temp);
    assert_unchanged(&before, &snapshot(&temp.profile()));
    assert_accounts_untouched(&before, &snapshot(&temp.profile()));
    assert_eq!(
        modes(&temp.profile()),
        modes_before,
        "reading changed a mode"
    );
}

#[test]
fn accounts_reads_the_accounts_file_without_a_database() {
    let temp = accounts_only("read-only-accounts-only");
    let before = snapshot(&temp.profile());
    let modes_before = modes(&temp.profile());
    assert!(before.contains_key(whatsup_store::ACCOUNTS_FILE));
    assert!(!before.contains_key(whatsup_store::DB_FILE));

    let result = query(&temp, &["accounts"]);
    assert_eq!(result.status, 0, "{}", result.stderr);
    assert_eq!(result.stdout, "new@example.com\tgoogle\taccess=modify\n");
    let document = query(&temp, &["accounts", "--json"]);
    assert_eq!(document.status, 0, "{}", document.stderr);

    let after = snapshot(&temp.profile());
    assert_unchanged(&before, &after);
    assert_accounts_untouched(&before, &after);
    assert_eq!(
        modes(&temp.profile()),
        modes_before,
        "reading changed a mode"
    );
    assert!(
        !temp.profile().join(whatsup_store::DB_FILE).exists(),
        "listing accounts created a database"
    );
}

#[test]
fn a_missing_profile_exits_one_and_creates_nothing() {
    let temp = Temp::new("read-only-missing");
    let profile = temp.profile_arg();
    let result = run(&["--profile", &profile, "status"]);
    assert_eq!(result.status, 1);
    assert!(result.stdout.is_empty());
    assert_eq!(
        result.stderr,
        format!("whatsupctl: no whatsup profile at {profile}; run `whatsup sync` first\n")
    );
    assert!(
        !temp.profile().exists(),
        "the profile directory was created"
    );
    assert!(
        fs::read_dir(temp.path()).unwrap().next().is_none(),
        "the binary created something"
    );

    // The default directory is ${XDG_DATA_HOME}/whatsup, and it is not created either.
    let xdg = temp.path().join("xdg");
    let home = temp.path().join("home");
    let result = run_with(
        &["status"],
        "UTC",
        &[
            ("XDG_DATA_HOME", xdg.to_str().unwrap()),
            ("HOME", home.to_str().unwrap()),
        ],
    );
    assert_eq!(result.status, 1);
    let expected = xdg.join("whatsup");
    assert_eq!(
        result.stderr,
        format!(
            "whatsupctl: no whatsup profile at {}; run `whatsup sync` first\n",
            expected.display()
        )
    );
    assert!(
        !expected.exists(),
        "the default profile directory was created"
    );
    assert!(
        fs::read_dir(temp.path()).unwrap().next().is_none(),
        "the binary created something"
    );
}

#[test]
fn the_sources_never_mention_writing_or_the_network() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut text = String::new();
    let mut files = 0usize;
    for entry in fs::read_dir(&src).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().and_then(|extension| extension.to_str()) == Some("rs") {
            text.push_str(&fs::read_to_string(&path).unwrap());
            files += 1;
        }
    }
    assert_eq!(files, 4, "expected main.rs, args.rs, clock.rs and run.rs");
    for forbidden in [
        "Store::open",
        "apply_sync",
        "record_sync",
        "remove_account",
        "prune(",
        "put_account",
        "secrets",
        "ureq",
    ] {
        assert!(
            !text.contains(forbidden),
            "the non-test sources of whatsupctl mention {forbidden:?}"
        );
    }
    // Stronger still: the shell never names the writing handle at all, and no file
    // system call appears (the profile path is only handed to the Reader).
    assert!(
        !text.contains("Store"),
        "the shell names whatsup_store::Store"
    );
    assert!(
        !text.contains("std::fs"),
        "the shell touches the file system"
    );
}

#[test]
fn the_dependency_list_is_the_four_offline_crates() {
    let manifest =
        fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
            .unwrap();
    let mut dependencies = Vec::new();
    let mut in_dependencies = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_dependencies = line == "[dependencies]";
            continue;
        }
        if !in_dependencies || line.is_empty() || line.starts_with('#') {
            continue;
        }
        let name = line.split(['.', '=']).next().unwrap().trim();
        dependencies.push(name.to_owned());
    }
    assert_eq!(
        dependencies,
        vec!["whatsup-core", "whatsup-store", "jiff", "serde_json"]
    );
    assert!(
        !manifest.contains("[dev-dependencies]"),
        "the tests seed through the normal whatsup-store dependency"
    );
    assert!(!manifest.contains("ureq"), "whatsupctl must stay offline");
}
