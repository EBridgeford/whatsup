//! apply_sync semantics: replace, delete-before-upsert, one transaction.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TempProfile, account, calendar, event, key, state, titled};
use rusqlite::Connection;
use whatsup_core::sync::SyncPlan;
use whatsup_store::{Error, Store};

const ME: &str = "me@example.com";

#[test]
fn apply_sync_replaces_the_calendar_list_and_its_events() {
    let tmp = TempProfile::new("sync-replace");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();

    let work = calendar("work", "Work");
    let home = calendar("home", "Home");
    let first = event(ME, "work", "1", 1_000, 2_000);
    let gone = event(ME, "home", "2", 3_000, 4_000);
    store
        .apply_sync(
            ME,
            &[work.clone(), home.clone()],
            &SyncPlan {
                upsert: vec![first.clone(), gone.clone()],
                delete: Vec::new(),
            },
            &state(ME, 10, true, "first", 2),
        )
        .unwrap();
    assert_eq!(store.all_events().unwrap().len(), 2);

    // Second sync drops `home` entirely and deletes `2` explicitly, then adds `3`.
    let third = event(ME, "work", "3", 5_000, 6_000);
    store
        .apply_sync(
            ME,
            std::slice::from_ref(&work),
            &SyncPlan {
                upsert: vec![third.clone()],
                delete: vec![key(ME, "work", "2"), key(ME, "home", "2")],
            },
            &state(ME, 20, true, "second", 2),
        )
        .unwrap();

    assert_eq!(
        store.calendars().unwrap(),
        vec![(ME.to_owned(), work)],
        "the account calendar list is replaced, not merged"
    );
    assert_eq!(store.all_events().unwrap(), vec![first, third]);

    let states = store.sync_states().unwrap();
    assert_eq!(states, vec![state(ME, 20, true, "second", 2)]);
}

#[test]
fn deletes_are_applied_before_upserts() {
    let tmp = TempProfile::new("sync-delete-then-upsert");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();

    let old = titled(ME, "c", "same", 1_000, 2_000, "old title");
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![old],
                delete: Vec::new(),
            },
            &state(ME, 1, true, "ok", 1),
        )
        .unwrap();

    let new = titled(ME, "c", "same", 1_000, 2_000, "new title");
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![new.clone()],
                delete: vec![key(ME, "c", "same")],
            },
            &state(ME, 2, true, "ok", 1),
        )
        .unwrap();

    assert_eq!(store.all_events().unwrap(), vec![new]);
}

#[test]
fn apply_sync_is_atomic() {
    let tmp = TempProfile::new("sync-atomic");
    let work = calendar("work", "Work");
    let first = event(ME, "work", "1", 1_000, 2_000);
    {
        let mut store = Store::open(tmp.path()).unwrap();
        store.put_account(&account(ME)).unwrap();
        store
            .apply_sync(
                ME,
                std::slice::from_ref(&work),
                &SyncPlan {
                    upsert: vec![first.clone()],
                    delete: Vec::new(),
                },
                &state(ME, 10, true, "first", 1),
            )
            .unwrap();
    }

    // Make one insert fail in the middle of the transaction.
    {
        let conn = Connection::open(tmp.db()).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER reject_boom BEFORE INSERT ON events WHEN NEW.title = 'boom'
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
    }

    let mut store = Store::open(tmp.path()).unwrap();
    let fine = titled(ME, "work", "2", 3_000, 4_000, "fine");
    let boom = titled(ME, "work", "3", 5_000, 6_000, "boom");
    let plan = SyncPlan {
        upsert: vec![fine, boom],
        delete: vec![key(ME, "work", "1")],
    };
    let failure = store
        .apply_sync(
            ME,
            &[calendar("other", "Other")],
            &plan,
            &state(ME, 99, true, "should not land", 2),
        )
        .unwrap_err();
    assert!(
        matches!(failure, Error::Sql(_)),
        "expected the trigger to abort the transaction, got {failure:?}"
    );

    // Nothing from the failed transaction landed: no calendar swap, no delete, no insert,
    // no sync state.
    assert_eq!(
        store.calendars().unwrap(),
        vec![(ME.to_owned(), work)],
        "the calendar replacement was rolled back"
    );
    assert_eq!(
        store.all_events().unwrap(),
        vec![first],
        "the delete and the partial upserts were rolled back"
    );
    assert_eq!(
        store.sync_states().unwrap(),
        vec![state(ME, 10, true, "first", 1)]
    );

    // And the store still accepts a valid transaction afterwards.
    store
        .apply_sync(
            ME,
            &[calendar("work", "Work")],
            &SyncPlan {
                upsert: vec![titled(ME, "work", "4", 7_000, 8_000, "later")],
                delete: Vec::new(),
            },
            &state(ME, 100, true, "ok", 1),
        )
        .unwrap();
    assert_eq!(store.all_events().unwrap().len(), 2);
}

#[test]
fn record_sync_replaces_the_state() {
    let tmp = TempProfile::new("sync-record");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();

    store
        .record_sync(&state(ME, 1, false, "network is down", 0))
        .unwrap();
    assert_eq!(
        store.sync_states().unwrap(),
        vec![state(ME, 1, false, "network is down", 0)]
    );

    store.record_sync(&state(ME, 2, true, "ok", 3)).unwrap();
    assert_eq!(
        store.sync_states().unwrap(),
        vec![state(ME, 2, true, "ok", 3)]
    );
    assert!(store.all_events().unwrap().is_empty());
}

#[test]
fn apply_sync_keeps_other_accounts_untouched() {
    let tmp = TempProfile::new("sync-other-account");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();
    store.put_account(&account("work@example.com")).unwrap();

    let mine = event(ME, "c", "1", 1_000, 2_000);
    let theirs = event("work@example.com", "c", "1", 1_000, 2_000);
    store
        .apply_sync(
            ME,
            &[calendar("c", "Mine")],
            &SyncPlan {
                upsert: vec![mine.clone()],
                delete: Vec::new(),
            },
            &state(ME, 1, true, "ok", 1),
        )
        .unwrap();
    store
        .apply_sync(
            "work@example.com",
            &[calendar("c", "Theirs")],
            &SyncPlan {
                upsert: vec![theirs.clone()],
                delete: Vec::new(),
            },
            &state("work@example.com", 2, true, "ok", 1),
        )
        .unwrap();

    let all = store.all_events().unwrap();
    assert_eq!(all.len(), 2);
    assert!(all.contains(&mine));
    assert_eq!(store.event(&theirs.key).unwrap(), Some(theirs.clone()));
    assert_eq!(store.event(&mine.key).unwrap(), Some(mine.clone()));
    assert_eq!(
        store.calendars().unwrap(),
        vec![
            ("me@example.com".to_owned(), calendar("c", "Mine")),
            ("work@example.com".to_owned(), calendar("c", "Theirs")),
        ]
    );
}
