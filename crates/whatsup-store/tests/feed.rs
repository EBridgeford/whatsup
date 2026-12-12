//! The durable change feed: what gets appended, paging and cursors, retention, atomicity.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{
    TempProfile, account, all_changes, all_rows, calendar, event, key, page, state, titled,
};
use rusqlite::Connection;
use whatsup_core::event::{Fetched, Window};
use whatsup_core::feed::{self, ChangeType, CursorError};
use whatsup_core::sync::{SyncPlan, reconcile};
use whatsup_store::{Error, Reader, SCHEMA, Store};

const ME: &str = "me@example.com";
const WORK: &str = "work@example.com";

/// A store with one account and one calendar holding `events`, synced at `at`.
fn seeded(tmp: &TempProfile, name: &str, events: &[whatsup_core::event::Event], at: i64) -> Store {
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(name)).unwrap();
    store
        .apply_sync(
            name,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: events.to_vec(),
                delete: Vec::new(),
            },
            &state(name, at, true, "ok", events.len() as i64),
        )
        .unwrap();
    store
}

#[test]
fn a_sync_that_changes_nothing_appends_nothing() {
    let tmp = TempProfile::new("feed-noop");
    let first = event(ME, "c", "1", 1_000, 2_000);
    let store = seeded(&tmp, ME, std::slice::from_ref(&first), 10);

    let rows_before = all_rows(&store);
    let page_before = page(&store, None, 20, &[], None);
    assert_eq!(rows_before.len(), 1);
    assert_eq!(rows_before[0].change.kind, ChangeType::EventAdded);
    assert_eq!(rows_before[0].change.event, Some(first.clone()));
    assert_eq!(rows_before[0].change.message, "");
    assert_eq!(rows_before[0].at, 10);

    // The same fetch against the same stored state reconciles to an empty plan.
    let fetched = Fetched {
        calendars: vec![calendar("c", "C")],
        incomplete: Vec::new(),
        events: vec![first.clone()],
        warnings: Vec::new(),
    };
    let plan = reconcile(
        &store.all_events().unwrap(),
        &fetched,
        ME,
        Window {
            start: 0,
            end: 10_000,
        },
    );
    assert_eq!(plan, SyncPlan::default());

    let mut store = Store::open(tmp.path()).unwrap();
    store
        .apply_sync(ME, &fetched.calendars, &plan, &state(ME, 20, true, "ok", 1))
        .unwrap();
    assert_eq!(all_rows(&store), rows_before, "an empty plan appended rows");
    assert_eq!(page(&store, None, 20, &[], None), page_before);
    assert_eq!(store.all_events().unwrap(), vec![first]);
}

#[test]
fn apply_sync_is_atomic_including_its_feed_rows() {
    let tmp = TempProfile::new("feed-atomic");
    let first = event(ME, "c", "1", 1_000, 2_000);
    {
        seeded(&tmp, ME, std::slice::from_ref(&first), 10);
    }
    let rows_before = {
        let store = Store::open(tmp.path()).unwrap();
        all_rows(&store)
    };
    assert_eq!(rows_before.len(), 1);

    // A failure while writing the events leaves no feed row behind.
    {
        let conn = Connection::open(tmp.db()).unwrap();
        conn.execute_batch(
            "CREATE TRIGGER reject_events BEFORE INSERT ON events WHEN NEW.title = 'boom'
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
    }
    let mut store = Store::open(tmp.path()).unwrap();
    let failure = store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![titled(ME, "c", "2", 3_000, 4_000, "boom")],
                delete: vec![key(ME, "c", "1")],
            },
            &state(ME, 20, true, "ok", 1),
        )
        .unwrap_err();
    assert!(
        matches!(failure, Error::Sql(_)),
        "expected the trigger to abort, got {failure:?}"
    );
    assert_eq!(all_rows(&store), rows_before, "a feed row was committed");
    assert_eq!(store.all_events().unwrap(), vec![first.clone()]);
    drop(store);

    // A failure while appending the feed rolls the event, calendar and state writes back.
    {
        let conn = Connection::open(tmp.db()).unwrap();
        conn.execute_batch(
            "DROP TRIGGER reject_events;
             CREATE TRIGGER reject_feed BEFORE INSERT ON changes WHEN NEW.type = 'event.added'
             BEGIN SELECT RAISE(ABORT, 'boom'); END;",
        )
        .unwrap();
    }
    let mut store = Store::open(tmp.path()).unwrap();
    let failure = store
        .apply_sync(
            ME,
            &[calendar("other", "Other")],
            &SyncPlan {
                upsert: vec![titled(ME, "c", "2", 3_000, 4_000, "fine")],
                delete: vec![key(ME, "c", "1")],
            },
            &state(ME, 30, true, "ok", 1),
        )
        .unwrap_err();
    assert!(
        matches!(failure, Error::Sql(_)),
        "expected the trigger to abort, got {failure:?}"
    );
    assert_eq!(
        all_rows(&store),
        rows_before,
        "the aborting feed row was not rolled back"
    );
    assert_eq!(
        store.all_events().unwrap(),
        vec![first],
        "the event writes live in the same transaction as the feed rows"
    );
    assert_eq!(
        store.calendars().unwrap(),
        vec![(ME.to_owned(), calendar("c", "C"))]
    );
    assert_eq!(
        store.sync_states().unwrap(),
        vec![state(ME, 10, true, "ok", 1)]
    );
}

#[test]
fn pruning_past_events_appends_no_feed_row() {
    let tmp = TempProfile::new("feed-prune-events");
    let old = event(ME, "c", "old", 100, 200);
    let kept = event(ME, "c", "new", 500, 600);
    let mut store = seeded(&tmp, ME, &[old.clone(), kept.clone()], 10);

    let rows_before = all_rows(&store);
    let page_before = page(&store, None, 20, &[], None);
    assert_eq!(store.prune(400, 0).unwrap(), 1);
    assert_eq!(store.all_events().unwrap(), vec![kept]);
    assert_eq!(all_rows(&store), rows_before, "prune appended a feed row");
    assert_eq!(page(&store, None, 20, &[], None), page_before);
}

#[test]
fn retention_expires_old_cursors_and_never_reuses_a_sequence_number() {
    let tmp = TempProfile::new("feed-retention");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();
    for (id, at) in [("1", 100), ("2", 200), ("3", 300)] {
        store
            .apply_sync(
                ME,
                &[calendar("c", "C")],
                &SyncPlan {
                    upsert: vec![event(ME, "c", id, 1_000, 2_000)],
                    delete: Vec::new(),
                },
                &state(ME, at, true, "ok", 1),
            )
            .unwrap();
    }
    let feed = store.feed().unwrap();

    let first_page = page(&store, None, 1, &[], None);
    assert_eq!(first_page.rows.len(), 1);
    assert!(first_page.has_more);
    assert_eq!(first_page.cursor, format!("{feed}-1"));
    let after_first = first_page.cursor;
    assert_eq!(
        page(&store, Some(&after_first), 10, &[], None)
            .rows
            .iter()
            .map(|row| row.seq)
            .collect::<Vec<_>>(),
        vec![2, 3]
    );

    // Drop the two oldest changes: a cursor into the dropped range is refused.
    assert_eq!(store.prune(0, 250).unwrap(), 2);
    assert!(matches!(
        store.changes(Some(&after_first), 10, &[], None),
        Ok(Err(CursorError::Expired))
    ));
    // Without a cursor the read starts at the oldest retained row.
    let oldest = page(&store, None, 10, &[], None);
    assert_eq!(
        oldest.rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![3]
    );
    assert_eq!(oldest.cursor, format!("{feed}-3"));
    // Right after the dropped range is still a valid position.
    assert_eq!(
        page(&store, Some(&format!("{feed}-2")), 10, &[], None).rows[0].seq,
        3
    );
    assert!(
        page(&store, Some(&oldest.cursor), 10, &[], None)
            .rows
            .is_empty()
    );

    // Drop everything: sequence numbers still move forward.
    assert_eq!(store.prune(0, 400).unwrap(), 1);
    let empty = page(&store, None, 10, &[], None);
    assert!(empty.rows.is_empty());
    assert!(!empty.has_more);
    assert_eq!(empty.cursor, format!("{feed}-3"));
    assert!(matches!(
        store.changes(Some(&format!("{feed}-1")), 10, &[], None),
        Ok(Err(CursorError::Expired))
    ));

    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![event(ME, "c", "4", 9_000, 9_500)],
                delete: Vec::new(),
            },
            &state(ME, 400, true, "ok", 4),
        )
        .unwrap();
    let rows = all_rows(&store);
    assert_eq!(
        rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![4],
        "the sequence number was reused after every row was dropped"
    );
    assert_eq!(rows[0].change.kind, ChangeType::EventAdded);
    assert_eq!(
        page(&store, Some(&empty.cursor), 10, &[], None).rows[0].seq,
        4
    );
}

#[test]
fn a_recreated_database_refuses_the_cursors_of_the_old_one() {
    let tmp = TempProfile::new("feed-recreated");
    let (old_feed, old_cursor) = {
        let store = seeded(
            &tmp,
            ME,
            std::slice::from_ref(&event(ME, "c", "1", 1_000, 2_000)),
            10,
        );
        let page = page(&store, None, 10, &[], None);
        (page.feed, page.cursor)
    };

    // Stamp another version: reopening replaces the database, which draws a new feed id.
    {
        let conn = Connection::open(tmp.db()).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {}", SCHEMA + 1))
            .unwrap();
    }
    let mut store = Store::open(tmp.path()).unwrap();
    let feed = store.feed().unwrap();
    assert_ne!(feed, old_feed, "the recreated database kept the feed id");
    assert!(all_rows(&store).is_empty());
    assert_eq!(
        page(&store, None, 10, &[], None).cursor,
        format!("{feed}-0")
    );
    assert!(matches!(
        store.changes(Some(&old_cursor), 10, &[], None),
        Ok(Err(CursorError::OtherFeed))
    ));
    // A well-formed cursor this feed never issued, ahead of everything it has.
    assert!(matches!(
        store.changes(Some(&format!("{feed}-1")), 10, &[], None),
        Ok(Err(CursorError::Ahead))
    ));
    assert!(matches!(
        store.changes(Some("not a cursor"), 10, &[], None),
        Ok(Err(CursorError::Unreadable))
    ));

    // The old cursor stays refused once the new database has rows of its own.
    store.put_account(&account(ME)).unwrap();
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![event(ME, "c", "1", 1_000, 2_000)],
                delete: Vec::new(),
            },
            &state(ME, 5, true, "ok", 1),
        )
        .unwrap();
    assert_eq!(all_rows(&store).len(), 1);
    assert!(matches!(
        store.changes(Some(&old_cursor), 10, &[], None),
        Ok(Err(CursorError::OtherFeed))
    ));
}

#[test]
fn account_trouble_and_recovery_appear_only_on_transitions() {
    let tmp = TempProfile::new("feed-transitions");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();

    store
        .record_sync(&state(ME, 10, false, "the server is down", 0))
        .unwrap();
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].change.kind, ChangeType::AccountTrouble);
    assert_eq!(rows[0].change.account, ME);
    assert_eq!(rows[0].change.event, None);
    assert_eq!(rows[0].change.message, "the server is down");
    assert_eq!(rows[0].at, 10);

    store
        .record_sync(&state(ME, 20, false, "still down", 0))
        .unwrap();
    assert_eq!(all_rows(&store), rows, "a repeated failure appended a row");

    store.record_sync(&state(ME, 30, true, "", 0)).unwrap();
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[1].change.kind, ChangeType::AccountRecovered);
    assert_eq!(rows[1].change.account, ME);
    assert_eq!(rows[1].change.message, "");
    assert_eq!(rows[1].at, 30);

    store.record_sync(&state(ME, 40, true, "", 0)).unwrap();
    assert_eq!(all_rows(&store), rows, "a repeated success appended a row");

    // A working sync from a working state appends only its event changes.
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![event(ME, "c", "1", 100, 200)],
                delete: Vec::new(),
            },
            &state(ME, 50, true, "", 1),
        )
        .unwrap();
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2].change.kind, ChangeType::EventAdded);

    // A failing outcome with an empty plan appends exactly the account row.
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan::default(),
            &state(ME, 60, false, "the server is down", 0),
        )
        .unwrap();
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 4);
    assert_eq!(rows[3].change.kind, ChangeType::AccountTrouble);
    assert_eq!(rows[3].change.message, "the server is down");
}

#[test]
fn remove_account_appends_exactly_one_row_and_fold_agrees() {
    let tmp = TempProfile::new("feed-remove-account");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();
    store.put_account(&account(WORK)).unwrap();
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![event(ME, "c", "1", 1_000, 2_000)],
                delete: Vec::new(),
            },
            &state(ME, 10, true, "ok", 1),
        )
        .unwrap();
    let theirs = event(WORK, "c", "1", 1_000, 2_000);
    store
        .apply_sync(
            WORK,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![theirs.clone()],
                delete: Vec::new(),
            },
            &state(WORK, 20, true, "ok", 1),
        )
        .unwrap();
    let before = all_rows(&store);

    assert!(store.remove_account(ME, 500).unwrap());
    let rows = all_rows(&store);
    assert_eq!(rows.len(), before.len() + 1);
    let removed = rows.last().unwrap();
    assert_eq!(removed.seq, before.len() as i64 + 1);
    assert_eq!(removed.at, 500);
    assert_eq!(removed.change.kind, ChangeType::AccountRemoved);
    assert_eq!(removed.change.account, ME);
    assert_eq!(removed.change.event, None);
    assert_eq!(removed.change.message, "");
    assert_eq!(store.all_events().unwrap(), vec![theirs]);
    assert_eq!(
        feed::fold(&[], &all_changes(&store)),
        store.all_events().unwrap(),
        "the feed no longer describes the stored events"
    );

    // Removing a name that is not there changes nothing.
    assert!(!store.remove_account(ME, 600).unwrap());
    assert_eq!(all_rows(&store).len(), before.len() + 1);
}

#[test]
fn filters_paging_and_the_empty_page_cursor() {
    let tmp = TempProfile::new("feed-filters");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();
    store.put_account(&account(WORK)).unwrap();
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![
                    event(ME, "c", "1", 1_000, 2_000),
                    event(ME, "c", "2", 3_000, 4_000),
                    event(ME, "c", "3", 5_000, 6_000),
                ],
                delete: Vec::new(),
            },
            &state(ME, 10, true, "ok", 3),
        )
        .unwrap();
    store
        .apply_sync(
            WORK,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![event(WORK, "c", "1", 1_000, 2_000)],
                delete: Vec::new(),
            },
            &state(WORK, 20, true, "ok", 1),
        )
        .unwrap();
    store
        .record_sync(&state(WORK, 30, false, "the server is down", 0))
        .unwrap();
    store.record_sync(&state(WORK, 40, true, "", 0)).unwrap();
    // A working sync from a working state with an empty plan appends nothing.
    store
        .apply_sync(
            WORK,
            &[calendar("c", "C")],
            &SyncPlan::default(),
            &state(WORK, 50, true, "", 1),
        )
        .unwrap();

    let feed = store.feed().unwrap();
    let rows = all_rows(&store);
    assert_eq!(
        rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4, 5, 6]
    );
    let kinds = rows.iter().map(|row| row.change.kind).collect::<Vec<_>>();
    assert_eq!(
        kinds,
        vec![
            ChangeType::EventAdded,
            ChangeType::EventAdded,
            ChangeType::EventAdded,
            ChangeType::EventAdded,
            ChangeType::AccountTrouble,
            ChangeType::AccountRecovered,
        ]
    );

    // Types filter, one and several.
    let trouble = page(&store, None, 20, &[ChangeType::AccountTrouble], None);
    assert_eq!(trouble.rows.len(), 1);
    assert_eq!(trouble.rows[0].seq, 5);
    let account_rows = page(
        &store,
        None,
        20,
        &[ChangeType::AccountTrouble, ChangeType::AccountRecovered],
        None,
    );
    assert_eq!(
        account_rows
            .rows
            .iter()
            .map(|row| row.seq)
            .collect::<Vec<_>>(),
        vec![5, 6]
    );

    // Account filter, alone and with a type filter.
    let mine = page(&store, None, 20, &[], Some(WORK));
    assert_eq!(
        mine.rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![4, 5, 6]
    );
    let their_adds = page(&store, None, 20, &[ChangeType::EventAdded], Some(WORK));
    assert_eq!(
        their_adds
            .rows
            .iter()
            .map(|row| row.seq)
            .collect::<Vec<_>>(),
        vec![4]
    );
    assert!(
        page(&store, None, 20, &[], Some("nobody@example.com"))
            .rows
            .is_empty()
    );

    // Paging: two pages, then a last page with the newest cursor.
    let first = page(&store, None, 4, &[], None);
    assert_eq!(
        first.rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![1, 2, 3, 4]
    );
    assert!(first.has_more);
    assert_eq!(first.cursor, format!("{feed}-4"));
    let second = page(&store, Some(&first.cursor), 4, &[], None);
    assert_eq!(
        second.rows.iter().map(|row| row.seq).collect::<Vec<_>>(),
        vec![5, 6]
    );
    assert!(!second.has_more);
    assert_eq!(second.cursor, format!("{feed}-6"));
    assert_eq!(second.cursor, page(&store, None, 100, &[], None).cursor);

    // A page with no rows repeats the newest position, so a filtered reader does not rescan.
    let empty = page(&store, Some(&second.cursor), 10, &[], None);
    assert!(empty.rows.is_empty());
    assert!(!empty.has_more);
    assert_eq!(empty.cursor, second.cursor);
    let filtered_empty = page(
        &store,
        Some(&first.cursor),
        10,
        &[ChangeType::AccountRemoved],
        Some(ME),
    );
    assert!(filtered_empty.rows.is_empty());
    assert!(!filtered_empty.has_more);
    assert_eq!(filtered_empty.cursor, format!("{feed}-6"));
    assert_eq!(empty.feed, feed);
}

#[test]
fn the_feed_survives_reopening_and_is_visible_to_a_reader() {
    let tmp = TempProfile::new("feed-durable");
    let first = event(ME, "c", "1", 1_000, 2_000);
    let mut store = seeded(&tmp, ME, std::slice::from_ref(&first), 10);
    let feed = store.feed().unwrap();
    let rows = all_rows(&store);
    assert_eq!(rows.len(), 1);

    // A reader opened while the store is writing sees committed feed rows.
    let reader = Reader::open(tmp.path()).unwrap();
    assert_eq!(reader.feed().unwrap(), feed);
    assert_eq!(
        reader.changes(None, 20, &[], None).unwrap().unwrap().rows,
        rows
    );

    let second = event(ME, "c", "2", 3_000, 4_000);
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![second.clone()],
                delete: Vec::new(),
            },
            &state(ME, 20, true, "ok", 2),
        )
        .unwrap();
    let live = reader.changes(None, 20, &[], None).unwrap().unwrap();
    assert_eq!(live.rows.len(), 2);
    assert_eq!(live.rows[1].change.event, Some(second.clone()));

    // And the feed outlives the connections.
    drop(reader);
    drop(store);
    let store = Store::open(tmp.path()).unwrap();
    assert_eq!(store.feed().unwrap(), feed);
    let reopened = all_rows(&store);
    assert_eq!(reopened.len(), 2);
    assert_eq!(reopened, live.rows);
    assert_eq!(
        feed::fold(&[], &all_changes(&store)),
        store.all_events().unwrap()
    );
}
