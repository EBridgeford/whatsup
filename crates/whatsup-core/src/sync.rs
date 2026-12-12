//! Reconciliation of one account's stored slice against a fresh window fetch.
//!
//! The store is a mirror of the servers. A sync refresh covers one account over one
//! [`Window`]; `reconcile` turns "what I have" and "what the server just said" into a minimal
//! plan, and [`apply`] is the pure reference model that replays a plan over a stored slice.

use std::collections::{BTreeMap, BTreeSet};

use crate::event::{Event, EventKey, Fetched, Window};

/// What one sync has to change. Both lists are sorted by key and duplicate free, and no key
/// appears in both.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SyncPlan {
    /// Events to insert or replace: new events and events whose stored copy differs.
    pub upsert: Vec<Event>,
    /// Keys to remove.
    pub delete: Vec<EventKey>,
}

/// Plans the changes that turn `stored` into what `fetched` says the account looks like.
///
/// Only keys whose `key.account` is `account` are ever touched. Fetched events for another
/// account are ignored; duplicate fetched keys collapse to the last one. Fetched events are
/// upserted when they are new or differ from the stored copy, in complete and incomplete
/// calendars alike.
///
/// A stored event is deleted when its calendar is absent from `fetched.calendars` (the calendar
/// was not listed, so it is gone upstream) or when its calendar is listed and complete, it
/// overlaps `window` and its key was not fetched (it was deleted, moved or otherwise changed
/// upstream). Nothing is ever deleted from a calendar listed in `fetched.incomplete`: a partial
/// fetch is not evidence that anything vanished. Events outside `window` are never deleted by a
/// sync: the rolling window moving on is not an upstream deletion. A key which was fetched is
/// never both deleted and upserted.
///
/// Fetched events whose calendar is not listed in `fetched.calendars` are ignored: such a
/// calendar is treated as gone, and a gone calendar must not be repopulated.
pub fn reconcile(stored: &[Event], fetched: &Fetched, account: &str, window: Window) -> SyncPlan {
    let calendars: BTreeSet<&str> = fetched.calendars.iter().map(|c| c.id.as_str()).collect();
    let incomplete: BTreeSet<&str> = fetched
        .incomplete
        .iter()
        .map(String::as_str)
        .filter(|id| calendars.contains(id))
        .collect();

    // The fresh view of this account: one event per key, the last fetched occurrence winning.
    let mut fresh: BTreeMap<EventKey, Event> = BTreeMap::new();
    for event in &fetched.events {
        if event.key.account == account && calendars.contains(event.key.calendar.as_str()) {
            fresh.insert(event.key.clone(), event.clone());
        }
    }

    // The stored slice as `apply` sees it: one event per key, the later row winning.
    let mut current: BTreeMap<EventKey, Event> = BTreeMap::new();
    for event in stored {
        current.insert(event.key.clone(), event.clone());
    }

    let mut upsert = Vec::new();
    for (key, event) in &fresh {
        if current.get(key) != Some(event) {
            upsert.push(event.clone());
        }
    }

    let mut delete = Vec::new();
    for (key, event) in &current {
        if key.account != account || fresh.contains_key(key) {
            continue;
        }
        let calendar = key.calendar.as_str();
        if !calendars.contains(calendar)
            || (!incomplete.contains(calendar) && window.overlaps(event))
        {
            delete.push(key.clone());
        }
    }

    SyncPlan { upsert, delete }
}

/// Replays `plan` over `stored` and returns the result sorted by key.
///
/// Stored rows with the same key collapse to the last one, matching what `reconcile` saw;
/// deletes are applied before upserts.
pub fn apply(stored: &[Event], plan: &SyncPlan) -> Vec<Event> {
    let mut events: BTreeMap<EventKey, Event> = BTreeMap::new();
    for event in stored {
        events.insert(event.key.clone(), event.clone());
    }
    for key in &plan.delete {
        events.remove(key);
    }
    for event in &plan.upsert {
        events.insert(event.key.clone(), event.clone());
    }
    events.into_values().collect()
}
