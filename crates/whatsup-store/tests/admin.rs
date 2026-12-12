//! Account removal, pruning, schema replacement and directory permissions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::{TempProfile, account, calendar, event, note, state};
use rusqlite::Connection;
use whatsup_core::event::Event;
use whatsup_core::sync::SyncPlan;
use whatsup_store::{DB_FILE, Error, SCHEMA, Store};

const ME: &str = "me@example.com";
const WORK: &str = "work@example.com";

fn seed(store: &mut Store, name: &str, events: &[Event], start: i64) {
    store.put_account(&account(name)).unwrap();
    store
        .apply_sync(
            name,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: events.to_vec(),
                delete: Vec::new(),
            },
            &state(name, 1, true, "ok", events.len() as i64),
        )
        .unwrap();
    store
        .mark_notified(
            &events
                .iter()
                .map(|e| note(name, "c", &e.key.id, e.start))
                .collect::<Vec<_>>(),
            start,
        )
        .unwrap();
}

#[test]
fn the_profile_directory_is_private() {
    let tmp = TempProfile::new("admin-perms");
    let inner = tmp.path().join("nested");
    let store = Store::open(&inner).unwrap();

    let mode = fs::metadata(&inner).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o700, "profile directory mode is {mode:o}");
    assert!(inner.join(DB_FILE).is_file());
    assert!(tmp.path().exists(), "parents are created too");
    drop(store);
}

/// The database file's `-wal`/`-shm` sibling.
fn sibling(db: &Path, suffix: &str) -> PathBuf {
    let mut path = db.as_os_str().to_owned();
    path.push(suffix);
    PathBuf::from(path)
}

/// The sorted entry names inside the profile directory.
fn profile_entries(tmp: &TempProfile) -> Vec<String> {
    let mut names = fs::read_dir(tmp.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}

/// The version stamped in the database file.
fn version_of(db: &Path) -> i32 {
    let conn = Connection::open(db).unwrap();
    conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))
        .unwrap()
}

/// Every version a stored database can carry that this build must not accept, including the
/// `0` an unwritten or empty file carries.
fn wrong_versions() -> Vec<i32> {
    let mut versions = vec![SCHEMA + 1, SCHEMA - 1, 0];
    versions.sort_unstable();
    versions.dedup();
    versions
}

#[test]
fn store_open_replaces_a_database_at_another_version() {
    for version in wrong_versions() {
        let tmp = TempProfile::new(&format!("admin-stale-{version}"));
        {
            let mut store = Store::open(tmp.path()).unwrap();
            seed(&mut store, ME, &[event(ME, "c", "1", 100, 200)], 300);
            assert_eq!(store.all_events().unwrap().len(), 1);
        }
        {
            let conn = Connection::open(tmp.db()).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version}"))
                .unwrap();
        }
        assert_eq!(version_of(&tmp.db()), version);

        let mut store = Store::open(tmp.path()).unwrap();
        assert!(
            store.accounts().unwrap().is_empty(),
            "user_version {version}: the old accounts are gone"
        );
        assert!(
            store.calendars().unwrap().is_empty(),
            "user_version {version}: the old calendars are gone"
        );
        assert!(
            store.all_events().unwrap().is_empty(),
            "user_version {version}: the old events are gone"
        );
        assert!(
            store.notified().unwrap().is_empty(),
            "user_version {version}: the old reminders are gone"
        );
        assert!(
            store.sync_states().unwrap().is_empty(),
            "user_version {version}: the old sync states are gone"
        );
        assert_eq!(version_of(&tmp.db()), SCHEMA);

        // The replacement is a working database, not just an empty file.
        let fresh = event(ME, "c", "2", 500, 600);
        store
            .apply_sync(
                ME,
                &[calendar("c", "C")],
                &SyncPlan {
                    upsert: vec![fresh.clone()],
                    delete: Vec::new(),
                },
                &state(ME, 2, true, "ok", 1),
            )
            .unwrap();
        assert_eq!(store.all_events().unwrap(), vec![fresh]);
    }
}

#[test]
fn store_open_drops_the_stale_write_ahead_log() {
    let tmp = TempProfile::new("admin-stale-wal");
    fs::create_dir_all(tmp.path()).unwrap();
    // A writer that crashed without checkpointing left its committed rows in `-wal`.
    let conn = Connection::open(tmp.db()).unwrap();
    conn.execute_batch(&format!(
        "PRAGMA journal_mode = WAL;
         PRAGMA wal_autocheckpoint = 0;
         CREATE TABLE accounts (
             name TEXT PRIMARY KEY NOT NULL, kind TEXT NOT NULL,
             url TEXT NOT NULL, username TEXT NOT NULL);
         INSERT INTO accounts VALUES('ghost@example.com', 'google', '', '');
         PRAGMA user_version = {};",
        SCHEMA + 1
    ))
    .unwrap();
    let wal = sibling(&tmp.db(), "-wal");
    assert!(
        fs::metadata(&wal).is_ok_and(|m| m.len() > 0),
        "the fixture must leave a hot WAL behind"
    );
    assert!(sibling(&tmp.db(), "-shm").is_file());
    // Never closed: closing would checkpoint the WAL and clean up after itself.
    std::mem::forget(conn);

    let mut store = Store::open(tmp.path()).unwrap();
    assert!(store.accounts().unwrap().is_empty(), "the WAL was replayed");
    assert_eq!(version_of(&tmp.db()), SCHEMA);
    store.put_account(&account(ME)).unwrap();
    assert_eq!(store.accounts().unwrap(), vec![account(ME)]);
}

#[test]
fn reader_refuses_a_database_at_another_version_and_changes_nothing() {
    for version in wrong_versions() {
        let tmp = TempProfile::new(&format!("admin-reader-stale-{version}"));
        {
            let mut store = Store::open(tmp.path()).unwrap();
            seed(&mut store, ME, &[event(ME, "c", "1", 100, 200)], 300);
        }
        {
            let conn = Connection::open(tmp.db()).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version}"))
                .unwrap();
        }
        let before = fs::read(tmp.db()).unwrap();

        let err = whatsup_store::Reader::open(tmp.path()).unwrap_err();
        match err {
            Error::Schema(path) => assert_eq!(
                path,
                tmp.path().display().to_string(),
                "the error names the profile"
            ),
            other => panic!("user_version {version}: expected Error::Schema, got {other:?}"),
        }

        assert_eq!(
            fs::read(tmp.db()).unwrap(),
            before,
            "user_version {version}: the reader rewrote the database"
        );
        assert_eq!(
            version_of(&tmp.db()),
            version,
            "user_version {version}: the reader rewrote the version"
        );
        // SQLite itself creates its `-shm`/`-wal` sidecars for any WAL-mode connection, a
        // read-only one included; the reader writes no data through them.
        let unexpected = profile_entries(&tmp)
            .into_iter()
            .filter(|name| {
                name != DB_FILE
                    && name != &format!("{DB_FILE}-wal")
                    && name != &format!("{DB_FILE}-shm")
            })
            .collect::<Vec<_>>();
        assert!(
            unexpected.is_empty(),
            "user_version {version}: the reader created {unexpected:?}"
        );
    }
}

#[test]
fn prune_removes_only_rows_that_ended_before_the_cutoff() {
    let tmp = TempProfile::new("admin-prune");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();
    let events = vec![
        event(ME, "c", "old", 100, 200),
        event(ME, "c", "zero-old", 350, 350),
        event(ME, "c", "at-cutoff", 300, 400),
        event(ME, "c", "new", 500, 600),
    ];
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: events,
                delete: Vec::new(),
            },
            &state(ME, 1, true, "ok", 4),
        )
        .unwrap();
    store
        .mark_notified(&[note(ME, "c", "old", 150), note(ME, "c", "new", 500)], 900)
        .unwrap();

    let pruned = store.prune(400).unwrap();
    assert_eq!(pruned, 3, "two expired events and one expired reminder");
    let remaining = store
        .all_events()
        .unwrap()
        .into_iter()
        .map(|e| e.key.id)
        .collect::<Vec<_>>();
    assert_eq!(remaining, vec!["at-cutoff".to_owned(), "new".to_owned()]);
    let notified = store.notified().unwrap();
    assert_eq!(notified.len(), 1);
    assert!(notified.contains(&note(ME, "c", "new", 500)));

    // Untouched: calendars, accounts, sync state, and nothing left to prune.
    assert_eq!(store.calendars().unwrap().len(), 1);
    assert_eq!(store.accounts().unwrap().len(), 1);
    assert_eq!(store.sync_states().unwrap().len(), 1);
    assert_eq!(
        store.prune(400).unwrap(),
        0,
        "nothing else is older than the cutoff"
    );
    assert_eq!(
        store.prune(700).unwrap(),
        3,
        "both events and the reminder go"
    );
    assert!(store.all_events().unwrap().is_empty());
    assert!(store.notified().unwrap().is_empty());
}

#[test]
fn remove_account_removes_everything_for_that_account_only() {
    let tmp = TempProfile::new("admin-remove");
    let mut store = Store::open(tmp.path()).unwrap();
    seed(&mut store, ME, &[event(ME, "c", "1", 100, 200)], 300);
    seed(&mut store, WORK, &[event(WORK, "c", "1", 100, 200)], 300);
    assert_eq!(store.all_events().unwrap().len(), 2);

    assert!(store.remove_account(ME).unwrap(), "the account existed");
    assert!(
        !store.remove_account(ME).unwrap(),
        "a second removal reports nothing to do"
    );

    assert_eq!(store.accounts().unwrap(), vec![account(WORK)]);
    assert_eq!(
        store.all_events().unwrap(),
        vec![event(WORK, "c", "1", 100, 200)]
    );
    assert_eq!(
        store.calendars().unwrap(),
        vec![(WORK.to_owned(), calendar("c", "C"))]
    );
    assert_eq!(
        store.sync_states().unwrap(),
        vec![state(WORK, 1, true, "ok", 1)]
    );
    assert_eq!(
        store.notified().unwrap().into_iter().collect::<Vec<_>>(),
        vec![note(WORK, "c", "1", 100)]
    );

    // The removed account's rows are gone from every table.
    let conn = Connection::open(tmp.db()).unwrap();
    for (table, column) in [
        ("accounts", "name"),
        ("calendars", "account"),
        ("events", "account"),
        ("notified", "account"),
        ("sync_state", "account"),
    ] {
        let left: i64 = conn
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE {column} = ?1"),
                [ME],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(left, 0, "{table} still has rows for the removed account");
    }
}
