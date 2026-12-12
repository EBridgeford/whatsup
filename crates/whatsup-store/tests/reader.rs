//! Reader: missing profiles, concurrency with an open writer, read-only guarantees.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;

use common::{TempProfile, account, calendar, event, state};
use whatsup_core::sync::SyncPlan;
use whatsup_store::{AccountKind, Error, Reader, Store};

const ME: &str = "me@example.com";

#[test]
fn reader_on_a_missing_profile_returns_missing_and_creates_nothing() {
    let tmp = TempProfile::new("reader-missing-dir");
    assert!(
        !tmp.path().exists(),
        "the fixture must not create the profile"
    );

    let err = Reader::open(tmp.path()).unwrap_err();
    assert!(matches!(err, Error::Missing(_)), "got {err:?}");
    assert!(!tmp.path().exists(), "Reader::open created the directory");
    assert!(tmp.entries().is_empty());

    // Create the DB so the test can also prove a missing database creates nothing.
    let tmp = TempProfile::new("reader-missing-db");
    fs::create_dir_all(tmp.path()).unwrap();
    let err = Reader::open(tmp.path()).unwrap_err();
    assert!(matches!(err, Error::Missing(_)), "got {err:?}");
    let mut names = fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    assert!(names.is_empty(), "Reader::open created {names:?}");
}

#[test]
fn reader_sees_committed_writes_from_an_open_store() {
    let tmp = TempProfile::new("reader-concurrent");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();
    let first = event(ME, "c", "1", 1_000, 2_000);
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![first.clone()],
                delete: Vec::new(),
            },
            &state(ME, 1, true, "ok", 1),
        )
        .unwrap();

    let reader = Reader::open(tmp.path()).unwrap();
    assert_eq!(reader.all_events().unwrap(), vec![first.clone()]);

    // The writer keeps working while the reader exists.
    let second = event(ME, "c", "2", 3_000, 4_000);
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![second.clone()],
                delete: Vec::new(),
            },
            &state(ME, 2, true, "ok", 2),
        )
        .unwrap();

    assert_eq!(reader.all_events().unwrap(), vec![first, second.clone()]);
    assert_eq!(reader.events_between(0, 10_000, None).unwrap().len(), 2);
    // Store derefs to its own reader, so the same API works through it.
    assert_eq!(
        store.events_between(0, 10_000, None).unwrap(),
        reader.events_between(0, 10_000, None).unwrap()
    );
    assert_eq!(store.reader().sync_states().unwrap().len(), 1);

    // Data outlives the writer connection.
    drop(store);
    assert_eq!(reader.event(&second.key).unwrap(), Some(second));
}

#[test]
fn reader_of_a_reopened_profile_reads_the_same_data() {
    let tmp = TempProfile::new("reader-reopen");
    {
        let mut store = Store::open(tmp.path()).unwrap();
        store.put_account(&account(ME)).unwrap();
        store
            .apply_sync(
                ME,
                &[calendar("c", "C")],
                &SyncPlan {
                    upsert: vec![event(ME, "c", "1", 10, 20)],
                    delete: Vec::new(),
                },
                &state(ME, 5, false, "partial", 1),
            )
            .unwrap();
    }

    let reader = Reader::open(tmp.path()).unwrap();
    assert_eq!(reader.accounts().unwrap().len(), 1);
    assert_eq!(reader.accounts().unwrap()[0].kind, AccountKind::Google);
    assert_eq!(
        reader.all_events().unwrap(),
        vec![event(ME, "c", "1", 10, 20)]
    );
    assert_eq!(
        reader.sync_states().unwrap(),
        vec![state(ME, 5, false, "partial", 1)]
    );
    assert_eq!(
        reader.calendars().unwrap(),
        vec![(ME.to_owned(), calendar("c", "C"))]
    );
}
