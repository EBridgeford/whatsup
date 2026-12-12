//! Account removal, pruning, schema replacement and directory permissions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use common::{TempProfile, all_rows, calendar, event, state};
use rusqlite::Connection;
use whatsup_core::event::Event;
use whatsup_core::sync::SyncPlan;
use whatsup_store::{DB_FILE, Error, SCHEMA, Store};

const ME: &str = "me@example.com";
const WORK: &str = "work@example.com";

fn seed(store: &mut Store, name: &str, events: &[Event]) {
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
}

/// The permission bits of `path`.
fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn the_profile_directory_is_private() {
    let tmp = TempProfile::new("admin-perms");
    let inner = tmp.path().join("nested");
    let store = Store::open(&inner).unwrap();

    let mode = mode_of(&inner);
    assert_eq!(mode, 0o700, "profile directory mode is {mode:o}");
    assert_eq!(
        mode_of(&inner.join(DB_FILE)),
        0o600,
        "the database is private"
    );
    assert!(inner.join(DB_FILE).is_file());
    assert!(tmp.path().exists(), "parents are created too");
    drop(store);
}

/// A first writer used to leave the profile `0755` and the database `0644`; the writer that
/// opens a profile afterwards tightens both, and SQLite's companions follow the database.
#[test]
fn store_open_tightens_a_wider_profile_and_database_and_its_companions() {
    let tmp = TempProfile::new("admin-perms-tighten");
    drop(Store::open(tmp.path()).unwrap());
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(tmp.db(), fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(mode_of(tmp.path()), 0o755, "the fixture starts wide");
    assert_eq!(mode_of(&tmp.db()), 0o644, "the fixture starts wide");

    let mut store = Store::open(tmp.path()).unwrap();
    assert_eq!(
        mode_of(tmp.path()),
        0o700,
        "the profile directory stays shared"
    );
    assert_eq!(mode_of(&tmp.db()), 0o600, "the database stays shared");
    // A write leaves the WAL and its index behind, both as private as the database.
    store.record_sync(&state(ME, 1, true, "", 0)).unwrap();
    for suffix in ["-wal", "-shm"] {
        let path = sibling(&tmp.db(), suffix);
        assert!(path.exists(), "a live WAL store has no {suffix} file");
        let mode = mode_of(&path);
        assert_eq!(mode, 0o600, "{suffix} mode is {mode:o}");
    }
}

/// Reading never creates and never tightens: a reader on a wide profile leaves it wide.
#[test]
fn reading_never_creates_or_tightens_a_profile() {
    let tmp = TempProfile::new("admin-perms-reader");
    drop(Store::open(tmp.path()).unwrap());
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
    fs::set_permissions(tmp.db(), fs::Permissions::from_mode(0o644)).unwrap();

    let reader = whatsup_store::Reader::open(tmp.path()).unwrap();
    assert!(reader.all_events().unwrap().is_empty());
    assert_eq!(
        mode_of(tmp.path()),
        0o755,
        "the reader tightened the profile"
    );
    assert_eq!(
        mode_of(&tmp.db()),
        0o644,
        "the reader tightened the database"
    );
    drop(reader);

    assert_eq!(
        whatsup_store::load_accounts(tmp.path()).unwrap(),
        Vec::new()
    );
    assert_eq!(
        mode_of(tmp.path()),
        0o755,
        "load_accounts tightened the profile"
    );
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
            seed(&mut store, ME, &[event(ME, "c", "1", 100, 200)]);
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
            store.calendars().unwrap().is_empty(),
            "user_version {version}: the old calendars are gone"
        );
        assert!(
            store.all_events().unwrap().is_empty(),
            "user_version {version}: the old events are gone"
        );
        assert!(
            all_rows(&store).is_empty(),
            "user_version {version}: the old changes are gone"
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
        assert_eq!(all_rows(&store).len(), 1);
    }
}

#[test]
fn a_schema_2_database_is_replaced_and_the_reader_refuses_it() {
    let tmp = TempProfile::new("admin-schema-2");
    {
        let mut store = Store::open(tmp.path()).unwrap();
        seed(&mut store, ME, &[event(ME, "c", "1", 100, 200)]);
    }
    {
        let conn = Connection::open(tmp.db()).unwrap();
        // Rewind the stamp to the shape this build no longer writes: a database from version 2,
        // whose accounts table had no access column.
        conn.execute_batch("PRAGMA user_version = 2").unwrap();
    }

    match whatsup_store::Reader::open(tmp.path()) {
        Err(Error::Schema(path)) => assert_eq!(path, tmp.path().display().to_string()),
        other => panic!("a version 2 database must be refused, got {other:?}"),
    }
    assert_eq!(version_of(&tmp.db()), 2, "the reader left the stamp alone");

    let store = Store::open(tmp.path()).unwrap();
    assert!(store.all_events().unwrap().is_empty());
    assert_eq!(version_of(&tmp.db()), whatsup_store::SCHEMA);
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
         CREATE TABLE ghost (name TEXT PRIMARY KEY NOT NULL);
         INSERT INTO ghost VALUES('ghost@example.com');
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
    assert!(
        store.calendars().unwrap().is_empty(),
        "the WAL was replayed"
    );
    assert_eq!(version_of(&tmp.db()), SCHEMA);
    store
        .record_sync(&state(ME, 1, true, "", 0))
        .expect("a fresh database accepts writes");
    assert_eq!(store.sync_states().unwrap().len(), 1);
}

#[test]
fn reader_refuses_a_database_at_another_version_and_changes_nothing() {
    for version in wrong_versions() {
        let tmp = TempProfile::new(&format!("admin-reader-stale-{version}"));
        {
            let mut store = Store::open(tmp.path()).unwrap();
            seed(&mut store, ME, &[event(ME, "c", "1", 100, 200)]);
        }
        {
            let conn = Connection::open(tmp.db()).unwrap();
            conn.execute_batch(&format!("PRAGMA user_version = {version}"))
                .unwrap();
        }
        let before = fs::read(tmp.db()).unwrap();

        let err = whatsup_store::Reader::open(tmp.path()).unwrap_err();
        match &err {
            Error::Schema(path) => {
                assert_eq!(
                    path,
                    &tmp.path().display().to_string(),
                    "the error names the profile"
                );
                // A different build's database, and what the refusal promises happens next.
                let expected = format!(
                    "the database at {} was written by a different whatsup build; the next `whatsup sync` replaces it and fetches everything again (accounts are kept; change-feed cursors start over)",
                    tmp.path().display()
                );
                assert_eq!(
                    err.to_string(),
                    expected,
                    "user_version {version}: the refusal says what happens next"
                );
            }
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
fn prune_removes_only_events_that_ended_before_the_cutoff() {
    let tmp = TempProfile::new("admin-prune");
    let mut store = Store::open(tmp.path()).unwrap();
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

    // A cutoff for changes below every recorded instant keeps the feed as it is.
    assert_eq!(store.prune(400, 0).unwrap(), 2, "two expired events");
    let remaining = store
        .all_events()
        .unwrap()
        .into_iter()
        .map(|e| e.key.id)
        .collect::<Vec<_>>();
    assert_eq!(remaining, vec!["at-cutoff".to_owned(), "new".to_owned()]);

    // Untouched: calendars, sync state, and nothing left to prune.
    assert_eq!(store.calendars().unwrap().len(), 1);
    assert_eq!(store.sync_states().unwrap().len(), 1);
    assert_eq!(
        store.prune(400, 0).unwrap(),
        0,
        "nothing else is older than the cutoff"
    );
    assert_eq!(store.prune(700, 0).unwrap(), 2, "both remaining events go");
    assert!(store.all_events().unwrap().is_empty());
}

#[test]
fn remove_account_forgets_the_cache_of_that_account_only() {
    let tmp = TempProfile::new("admin-remove");
    let mut store = Store::open(tmp.path()).unwrap();
    seed(&mut store, ME, &[event(ME, "c", "1", 100, 200)]);
    seed(&mut store, WORK, &[event(WORK, "c", "1", 100, 200)]);
    assert_eq!(store.all_events().unwrap().len(), 2);

    assert!(
        store.remove_account(ME, 300).unwrap(),
        "the account had cached rows"
    );
    assert!(
        !store.remove_account(ME, 400).unwrap(),
        "a second removal finds no cached rows and appends nothing"
    );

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

    // The removed account's rows are gone from every cache table; the feed keeps its history.
    let conn = Connection::open(tmp.db()).unwrap();
    for (table, column) in [
        ("calendars", "account"),
        ("events", "account"),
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
    let removed: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM changes WHERE account = ?1 AND type = 'account.removed'",
            [ME],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(removed, 1, "exactly one account.removed row");
}
