//! Profile permissions, end to end: every write path leaves the profile and the files it
//! holds readable by its owner only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::Temp;

/// An address nothing listens on: the sync after the add fails to connect, which is fine,
/// and the connection failure still leaves the cache it opened behind locked down.
const NOWHERE: &str = "http://127.0.0.1:9/dav/";

/// The permission bits of `path`.
fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Assert one path's mode, naming the path when it is wrong.
fn assert_mode(path: &Path, expected: u32) {
    let mode = mode_of(path);
    assert_eq!(mode, expected, "{} mode is {mode:o}", path.display());
}

/// Every database-file companion (`-wal`, `-shm`) that is present in `profile`.
fn companions(profile: &Path) -> Vec<PathBuf> {
    let mut paths = fs::read_dir(profile)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            name.ends_with("-wal") || name.ends_with("-shm")
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

/// A written profile: 0700 directory and secrets, 0600 for the accounts file, the secret,
/// the database and any companion of it.
fn assert_private(profile: &Path) {
    assert_mode(profile, 0o700);
    assert_mode(&profile.join("secrets"), 0o700);
    assert_mode(&profile.join(whatsup_store::ACCOUNTS_FILE), 0o600);
    assert_mode(&profile.join("secrets").join("personal.json"), 0o600);
    assert_mode(&profile.join(whatsup_store::DB_FILE), 0o600);
    for path in companions(profile) {
        assert_mode(&path, 0o600);
    }
}

/// Widen the two things a write path owns, as a first writer with the default mode would:
/// the profile directory and the database (its companions included).
fn widen(profile: &Path) {
    fs::set_permissions(profile, fs::Permissions::from_mode(0o755)).unwrap();
    for path in std::iter::once(profile.join(whatsup_store::DB_FILE)).chain(companions(profile)) {
        if path.exists() {
            fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
}

#[test]
fn add_then_sync_on_a_fresh_profile_leaves_only_private_files() {
    let temp = Temp::new("permissions", "fresh");
    let profile = temp.profile();
    assert!(!profile.exists(), "the fixture starts without a profile");

    common::add_caldav(
        &temp,
        "personal",
        NOWHERE,
        "kittens@example.com",
        "hunter2-canary",
    )
    .success();

    // The sync may fail to connect; whether it does, this is what it must leave behind.
    let sync = common::run(&profile, None, &["sync"]);
    assert!(
        sync.stdout.starts_with("account=personal "),
        "the sync did not report the account\nstdout:\n{}\nstderr:\n{}",
        sync.stdout,
        sync.stderr
    );

    assert_private(&profile);
}

/// The reported bug: a first writer left the profile 0755 and the database 0644, and every
/// later write did nothing because the directory already existed. It is tightened instead.
#[test]
fn a_widened_profile_is_tightened_by_the_next_write() {
    let temp = Temp::new("permissions", "widened");
    let profile = temp.profile();
    common::add_caldav(
        &temp,
        "personal",
        NOWHERE,
        "kittens@example.com",
        "hunter2-canary",
    )
    .success();
    widen(&profile);
    assert_eq!(mode_of(&profile), 0o755, "the fixture starts wide");

    common::run(&profile, None, &["sync"]);
    assert_mode(&profile, 0o700);
    assert_mode(&profile.join(whatsup_store::DB_FILE), 0o600);
    for path in companions(&profile) {
        assert_mode(&path, 0o600);
    }
    // The files the add wrote itself are already private and stay so.
    assert_mode(&profile.join(whatsup_store::ACCOUNTS_FILE), 0o600);
    assert_mode(&profile.join("secrets").join("personal.json"), 0o600);
}

/// The profile also belongs to `agents`, the other writer that creates it.
#[test]
fn writing_a_grant_tightens_the_profile_too() {
    let temp = Temp::new("permissions", "grants");
    let profile = temp.profile();
    fs::create_dir_all(&profile).unwrap();
    fs::set_permissions(&profile, fs::Permissions::from_mode(0o755)).unwrap();

    common::run(&profile, None, &["agents", "revoke", "opencode"]).success();
    assert_mode(&profile, 0o700);
    assert_mode(&profile.join(common::GRANTS_FILE), 0o600);
}
