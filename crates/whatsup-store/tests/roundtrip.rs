//! Every event field survives a trip through SQLite.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TempProfile, account, calendar, event, state};
use whatsup_core::event::{Event, EventKey, Response, Status};
use whatsup_core::sync::SyncPlan;
use whatsup_store::Store;

fn store_with(
    tmp: &TempProfile,
    events: &[Event],
    calendars: &[whatsup_core::event::Calendar],
) -> Store {
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account("me@example.com")).unwrap();
    store
        .apply_sync(
            "me@example.com",
            calendars,
            &SyncPlan {
                upsert: events.to_vec(),
                delete: Vec::new(),
            },
            &state("me@example.com", 1_000, true, "ok", events.len() as i64),
        )
        .unwrap();
    store
}

#[test]
fn every_event_field_round_trips() {
    let tmp = TempProfile::new("roundtrip-fields");
    let full = Event {
        key: EventKey {
            account: "me@example.com".to_owned(),
            calendar: "family".to_owned(),
            id: "evt-1".to_owned(),
        },
        uid: "uid-1@example.com".to_owned(),
        title: "Café ☕ — naïve ünïcode".to_owned(),
        location: "Room 美丽, Building B".to_owned(),
        description: "first line\nsecond\tline\u{0}nul \\ backslash 'quote' \"double\"".to_owned(),
        start: 1_766_000_000,
        end: 1_766_003_600,
        all_day: true,
        status: Status::Tentative,
        response: Response::Declined,
        busy: false,
        url: "https://example.com/event?id=1&x=%20".to_owned(),
    };
    let family = calendar("family", "Family ✨");
    let store = store_with(
        &tmp,
        std::slice::from_ref(&full),
        std::slice::from_ref(&family),
    );

    assert_eq!(store.event(&full.key).unwrap(), Some(full.clone()));
    assert_eq!(store.all_events().unwrap(), vec![full]);
    assert_eq!(
        store.calendars().unwrap(),
        vec![("me@example.com".to_owned(), family)]
    );
    assert_eq!(store.accounts().unwrap(), vec![account("me@example.com")]);
}

#[test]
fn empty_strings_round_trip() {
    let tmp = TempProfile::new("roundtrip-empty");
    let mut sparse = event("", "", "", 7, 8);
    sparse.uid = String::new();
    sparse.title = String::new();
    sparse.location = String::new();
    sparse.description = String::new();
    sparse.url = String::new();
    sparse.all_day = false;
    sparse.status = Status::Cancelled;
    sparse.response = Response::None;
    sparse.busy = false;
    let store = store_with(&tmp, std::slice::from_ref(&sparse), &[]);

    let read = store.event(&sparse.key).unwrap();
    assert_eq!(read, Some(sparse.clone()));
    assert!(!read.unwrap().busy);
    assert_eq!(store.all_events().unwrap(), vec![sparse]);
}

#[test]
fn extreme_instants_round_trip() {
    let tmp = TempProfile::new("roundtrip-instants");
    let ancient = event("me@example.com", "c", "ancient", i64::MIN, -62_135_596_800);
    let far = event("me@example.com", "c", "far", 4_102_444_800, i64::MAX);
    let store = store_with(&tmp, &[ancient.clone(), far.clone()], &[calendar("c", "C")]);

    assert_eq!(store.event(&ancient.key).unwrap(), Some(ancient));
    assert_eq!(store.event(&far.key).unwrap(), Some(far));
}

#[test]
fn all_events_are_sorted_by_key() {
    let tmp = TempProfile::new("roundtrip-order");
    let events = vec![
        event("b@example.com", "c", "2", 500, 600),
        event("a@example.com", "z", "1", 100, 200),
        event("a@example.com", "a", "9", 300, 400),
        event("a@example.com", "a", "1", 300, 400),
    ];
    let store = store_with(&tmp, &events, &[]);

    let keys = store
        .all_events()
        .unwrap()
        .into_iter()
        .map(|e| (e.key.account, e.key.calendar, e.key.id))
        .collect::<Vec<_>>();
    assert_eq!(
        keys,
        vec![
            ("a@example.com".to_owned(), "a".to_owned(), "1".to_owned()),
            ("a@example.com".to_owned(), "a".to_owned(), "9".to_owned()),
            ("a@example.com".to_owned(), "z".to_owned(), "1".to_owned()),
            ("b@example.com".to_owned(), "c".to_owned(), "2".to_owned()),
        ]
    );
}
