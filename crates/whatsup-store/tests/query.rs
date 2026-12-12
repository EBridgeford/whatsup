//! events_between: overlap edges, ordering and text matching.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TempProfile, account, calendar, event, state, titled};
use whatsup_core::event::Event;
use whatsup_core::sync::SyncPlan;
use whatsup_store::Store;

const ME: &str = "me@example.com";

fn seeded(test: &str, events: &[Event]) -> (TempProfile, Store) {
    let tmp = TempProfile::new(test);
    let mut store = Store::open(tmp.path()).unwrap();
    store.put_account(&account(ME)).unwrap();
    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: events.to_vec(),
                delete: Vec::new(),
            },
            &state(ME, 1, true, "ok", events.len() as i64),
        )
        .unwrap();
    (tmp, store)
}

fn ids(events: &[Event]) -> Vec<&str> {
    events.iter().map(|e| e.key.id.as_str()).collect()
}

/// The ids an event search returns, owned so the results outlive the store borrow.
fn searched(store: &Store, query: &str) -> Vec<String> {
    store
        .events_between(0, 1_000, Some(query))
        .unwrap()
        .iter()
        .map(|e| e.key.id.clone())
        .collect()
}

#[test]
fn events_between_uses_half_open_overlap_semantics() {
    let events = vec![
        event(ME, "c", "ends-at-from", 50, 100),
        event(ME, "c", "touch-start", 100, 150),
        event(ME, "c", "inside", 120, 130),
        event(ME, "c", "zero-at-from", 100, 100),
        event(ME, "c", "zero-at-last", 199, 199),
        event(ME, "c", "zero-at-to", 200, 200),
        event(ME, "c", "starts-at-to", 200, 250),
        event(ME, "c", "spanning", 0, 1_000),
        event(ME, "c", "after", 250, 300),
        // end < start behaves like a zero-length event at its start.
        event(ME, "c", "inverted", 150, 140),
    ];
    let (_tmp, store) = seeded("query-overlap", &events);

    let found = store.events_between(100, 200, None).unwrap();
    assert_eq!(
        ids(&found),
        vec![
            "spanning",
            "touch-start",
            "zero-at-from",
            "inside",
            "inverted",
            "zero-at-last",
        ]
    );

    // A zero-width window keeps only events that strictly span it.
    assert_eq!(
        ids(&store.events_between(500, 500, None).unwrap()),
        vec!["spanning"]
    );
    // An inverted window keeps the same strictly-spanning events.
    assert_eq!(
        ids(&store.events_between(600, 400, None).unwrap()),
        vec!["spanning"]
    );
    // A window outside everything finds nothing.
    assert!(
        store
            .events_between(10_000, 20_000, None)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn events_between_orders_by_start_then_key() {
    let events = vec![
        event(ME, "b", "1", 500, 600),
        event(ME, "a", "2", 500, 600),
        event(ME, "a", "1", 500, 600),
        event(ME, "a", "0", 100, 200),
    ];
    let (_tmp, store) = seeded("query-order", &events);

    let ordered = store
        .events_between(0, 1_000, None)
        .unwrap()
        .into_iter()
        .map(|e| (e.start, e.key.calendar, e.key.id))
        .collect::<Vec<_>>();
    assert_eq!(
        ordered,
        vec![
            (100, "a".to_owned(), "0".to_owned()),
            (500, "a".to_owned(), "1".to_owned()),
            (500, "a".to_owned(), "2".to_owned()),
            (500, "b".to_owned(), "1".to_owned()),
        ]
    );
}

#[test]
fn query_is_a_literal_case_insensitive_substring() {
    let mut percent = titled(ME, "c", "percent", 100, 200, "Growth 10%");
    percent.location = "Room 100".to_owned();
    let mut underscore = titled(ME, "c", "underscore", 100, 200, "snake_case");
    underscore.description = "under_score".to_owned();
    let mut cafe = titled(ME, "c", "cafe", 100, 200, "Café ☕");
    cafe.location = "Zoë's".to_owned();
    cafe.description = "Métro line 4".to_owned();
    let inject = titled(ME, "c", "inject", 100, 200, "'; DROP TABLE events;--");
    let plain = titled(ME, "c", "plain", 100, 200, "Standup");
    let events = vec![percent, underscore, cafe, inject, plain];
    let (_tmp, store) = seeded("query-match", &events);

    // No query and an empty query both return everything.
    assert_eq!(searched(&store, "").len(), 5);
    assert_eq!(store.events_between(0, 1_000, None).unwrap().len(), 5);

    // LIKE and SQL metacharacters are literal text, not patterns.
    assert_eq!(searched(&store, "%"), ["percent"]);
    assert_eq!(searched(&store, "_"), ["underscore"]);
    assert_eq!(searched(&store, "'; DROP TABLE events;--"), ["inject"]);
    assert_eq!(searched(&store, "DROP TABLE"), ["inject"]);
    assert!(searched(&store, "\\").is_empty());
    // The apostrophe is literal in "Zoë's" too, so both events match.
    assert_eq!(searched(&store, "'"), ["cafe", "inject"]);

    // Case-insensitive, including non-ASCII text, across all three fields.
    assert_eq!(searched(&store, "café"), ["cafe"]);
    assert_eq!(searched(&store, "CAFÉ"), ["cafe"]);
    assert_eq!(searched(&store, "zoë"), ["cafe"]);
    assert_eq!(searched(&store, "MÉTRO"), ["cafe"]);
    assert_eq!(searched(&store, "room"), ["percent"]);
    assert_eq!(searched(&store, "STANDUP"), ["plain"]);

    // The injection payload did not damage the database.
    assert_eq!(store.all_events().unwrap().len(), 5);
    assert_eq!(ids(&store.events_between(0, 1_000, None).unwrap()).len(), 5);
}

#[test]
fn event_lookup_returns_none_for_unknown_keys() {
    let (_tmp, store) = seeded("query-lookup", &[event(ME, "c", "known", 1, 2)]);

    assert_eq!(
        store.event(&common::key(ME, "c", "known")).unwrap(),
        Some(event(ME, "c", "known", 1, 2))
    );
    assert_eq!(store.event(&common::key(ME, "c", "nope")).unwrap(), None);
    assert_eq!(
        store.event(&common::key(ME, "other", "known")).unwrap(),
        None
    );
    assert_eq!(
        store
            .event(&common::key("you@example.com", "c", "known"))
            .unwrap(),
        None
    );
}
