//! Reminder dedup rows: idempotence and durability.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TempProfile, account, note};
use whatsup_store::{Reader, Store};

const ME: &str = "me@example.com";

#[test]
fn mark_notified_is_idempotent() {
    let tmp = TempProfile::new("notified-idempotent");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();

    let keys = vec![note(ME, "c", "1", 100), note(ME, "c", "1", 200)];
    assert_eq!(store.mark_notified(&keys, 1_000).unwrap(), 2);
    assert_eq!(store.mark_notified(&keys, 2_000).unwrap(), 0);
    assert_eq!(store.notified().unwrap().len(), 2);

    // The same event at a different start is a different reminder.
    assert_eq!(
        store
            .mark_notified(&[note(ME, "c", "1", 300)], 3_000)
            .unwrap(),
        1
    );
    assert_eq!(store.notified().unwrap().len(), 3);

    // A single call with repeated keys inserts each once.
    let repeated = vec![note(ME, "c", "2", 400), note(ME, "c", "2", 400)];
    assert_eq!(store.mark_notified(&repeated, 4_000).unwrap(), 1);
    assert_eq!(store.notified().unwrap().len(), 4);
}

#[test]
fn notified_survives_closing_and_reopening_the_store() {
    let tmp = TempProfile::new("notified-durable");
    let key = note(ME, "c", "1", 1_766_000_000);
    {
        let mut store = Store::open(tmp.path()).unwrap();
        store.put_account(&account(ME)).unwrap();
        assert_eq!(
            store
                .mark_notified(std::slice::from_ref(&key), 1_766_000_000)
                .unwrap(),
            1
        );
    }

    let mut store = Store::open(tmp.path()).unwrap();
    let from_store = store.notified().unwrap();
    assert!(from_store.contains(&key));
    assert_eq!(
        store
            .mark_notified(std::slice::from_ref(&key), 1_766_000_100)
            .unwrap(),
        0
    );

    let reader = Reader::open(tmp.path()).unwrap();
    assert_eq!(reader.notified().unwrap(), from_store);
}

#[test]
fn notified_is_recorded_in_a_transaction() {
    let tmp = TempProfile::new("notified-transaction");
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();

    let keys = (0..50)
        .map(|i| note(ME, "c", "same", i))
        .collect::<Vec<_>>();
    assert_eq!(store.mark_notified(&keys, 5).unwrap(), 50);
    assert_eq!(store.notified().unwrap().len(), 50);
    assert_eq!(store.mark_notified(&[], 6).unwrap(), 0);
}
