//! Account removal, pruning, schema version refusal and directory permissions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{TempProfile, account, caldav_account, calendar, event, note, state};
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

#[test]
fn a_newer_user_version_is_refused() {
    let tmp = TempProfile::new("admin-newer");
    {
        let mut store = Store::open(tmp.path()).unwrap();
        store
            .put_account(&caldav_account(ME, "https://dav.example.com"))
            .unwrap();
    }
    {
        let conn = Connection::open(tmp.db()).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {}", SCHEMA + 1))
            .unwrap();
    }

    assert!(matches!(Store::open(tmp.path()), Err(Error::Newer)));
    assert!(matches!(
        whatsup_store::Reader::open(tmp.path()),
        Err(Error::Newer)
    ));

    let conn = Connection::open(tmp.db()).unwrap();
    let version = conn
        .query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))
        .unwrap();
    assert_eq!(
        version,
        SCHEMA + 1,
        "the refused open must not rewrite the version"
    );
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
