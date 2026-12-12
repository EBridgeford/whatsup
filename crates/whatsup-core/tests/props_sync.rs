#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use tear_pbt::prelude::*;
use whatsup_core::event::{Calendar, Event, EventKey, Fetched, Response, Status, Window};
use whatsup_core::feed::{ChangeType, changes_for_plan, fold};
use whatsup_core::sync::{SyncPlan, apply, reconcile};
use whatsup_core::time::days_from_civil;

const DAY: i64 = 86_400;

/// The instant the generated fixtures are built around: 2026-12-15T00:00:00Z.
fn anchor() -> i64 {
    days_from_civil(2026, 12, 15) * DAY
}

fn account_gen() -> Gen<String> {
    gens::constant_from(["a", "b"]).map(str::to_owned)
}

fn calendar_gen() -> Gen<String> {
    gens::constant_from(["c1", "c2", "c3"]).map(str::to_owned)
}

fn id_gen() -> Gen<String> {
    gens::constant_from(["e1", "e2", "e3", "e4"]).map(str::to_owned)
}

fn status_gen() -> Gen<Status> {
    gens::constant_from([Status::Confirmed, Status::Tentative, Status::Cancelled])
}

fn response_gen() -> Gen<Response> {
    gens::constant_from([
        Response::None,
        Response::NeedsAction,
        Response::Accepted,
        Response::Tentative,
        Response::Declined,
    ])
}

/// An event built from small key sets (so updates and collisions happen) and times a few days
/// either side of [`anchor`], including all-day events as whole-day epochs and zero durations.
fn event_gen() -> Gen<Event> {
    let identity = gens::tuple((account_gen(), calendar_gen(), id_gen()));
    let timing = gens::tuple((
        gens::i64_range(-4..=8),
        gens::i64_range(0..=1_439),
        gens::bool(),
        gens::i64_range(0..=2),
        gens::i64_range(0..=18),
    ));
    let meta = gens::tuple((
        status_gen(),
        response_gen(),
        gens::bool(),
        gens::string().max_len(12),
        gens::string().max_len(12),
    ));
    gens::tuple((identity, timing, meta)).map(
        |(
            (account, calendar, id),
            (day, minute, all_day, days, hours),
            (status, response, busy, title, location),
        )| {
            let (start, end) = if all_day {
                let start = anchor() + day * DAY;
                (start, start + days * DAY)
            } else {
                let start = anchor() + day * DAY + minute * 60;
                (start, start + hours * 3_600)
            };
            Event {
                key: EventKey {
                    account,
                    calendar,
                    id: id.clone(),
                },
                uid: format!("{id}@example.com"),
                title,
                location,
                description: String::new(),
                start,
                end,
                all_day,
                status,
                response,
                busy,
                url: String::new(),
            }
        },
    )
}

/// One event per key, the last occurrence winning, sorted by key.
fn dedup(events: &[Event]) -> Vec<Event> {
    let mut map: BTreeMap<EventKey, Event> = BTreeMap::new();
    for event in events {
        map.insert(event.key.clone(), event.clone());
    }
    map.into_values().collect()
}

/// A fetch for `account` over `calendars`, obeying the protocol contract: the right account,
/// listed calendars, every event overlapping `window`, and `incomplete_flags[i]` saying whether
/// the i-th listed calendar (in id order) is reported as incomplete. Each fetched event is
/// either a raw synthetic event placed on one of those calendars and moved into the window, or
/// — when `modes[i]` says so and the stored event at that position is compatible — an exact
/// copy of a stored event, so an unchanged refresh really produces identical pairs. Duplicate
/// keys stay duplicate so "last wins" is exercised.
fn fetched_for(
    account: &str,
    calendars: &BTreeSet<String>,
    stored: &[Event],
    raws: &[Event],
    modes: &[u8],
    window: Window,
    incomplete_flags: &[bool],
) -> Fetched {
    let ids: Vec<String> = calendars.iter().cloned().collect();
    let length = window.end - window.start;
    let mut events = Vec::new();
    if !ids.is_empty() && length > 0 {
        for (index, raw) in raws.iter().enumerate() {
            let reusable = match (modes.get(index), stored.is_empty()) {
                (Some(mode), false) if *mode > 0 => {
                    let candidate = &stored[index % stored.len()];
                    Some(candidate).filter(|candidate| {
                        candidate.key.account == account
                            && ids.contains(&candidate.key.calendar)
                            && window.overlaps(candidate)
                    })
                }
                _ => None,
            };
            let event = match reusable {
                Some(candidate) => candidate.clone(),
                None => {
                    let mut event = raw.clone();
                    event.key.account = account.to_owned();
                    event.key.calendar = ids[index % ids.len()].clone();
                    event.start = window.start + (index as i64 * 997) % length;
                    event.end = event.start + (raw.end - raw.start);
                    event
                }
            };
            events.push(event);
        }
    }
    Fetched {
        incomplete: ids
            .iter()
            .enumerate()
            .filter(|(index, _)| incomplete_flags.get(*index).copied().unwrap_or(false))
            .map(|(_, id)| id.clone())
            .collect(),
        calendars: ids
            .iter()
            .map(|id| Calendar {
                id: id.clone(),
                name: id.clone(),
            })
            .collect(),
        events,
        warnings: Vec::new(),
    }
}

/// Stored events, the synced account, the calendars the fetch returned, the window's day
/// offset and length in hours, the events the fetch returned, per fetched event whether it
/// should copy a stored event instead of a fresh synthetic one, and per listed calendar (in id
/// order) whether the fetch reports it as incomplete.
type Scenario = (
    Vec<Event>,
    String,
    BTreeSet<String>,
    i64,
    i64,
    Vec<Event>,
    Vec<u8>,
    Vec<bool>,
);

/// The generator inputs every sync property starts from.
fn scenario() -> Gen<Scenario> {
    gens::tuple((
        gens::vec(event_gen(), 0..=10),
        account_gen(),
        gens::btree_set(calendar_gen(), 0..=3),
        gens::i64_range(-3..=4),
        gens::i64_range(1..=240),
        gens::vec(event_gen(), 0..=8),
        gens::vec(gens::u8_range(0..=1), 0..=8),
        gens::vec(gens::bool(), 0..=3),
    ))
}

fn window_for(day: i64, hours: i64) -> Window {
    Window {
        start: anchor() + day * DAY,
        end: anchor() + day * DAY + hours * 3_600,
    }
}

fn calendar_ids(calendars: &BTreeSet<String>) -> BTreeSet<&str> {
    calendars.iter().map(String::as_str).collect()
}

#[test]
fn reconcile_then_apply_converges_on_the_window_slice() {
    property(
        scenario(),
        |_cx, (stored, account, calendars, day, hours, raws, modes, flags)| {
            let window = window_for(day, hours);
            let fetched = fetched_for(&account, &calendars, &stored, &raws, &modes, window, &flags);
            let after = apply(&stored, &reconcile(&stored, &fetched, &account, window));

            // An incomplete calendar keeps stored events the fetch did not return, so the window
            // slice is only expected to equal the fetch in complete calendars.
            let incomplete: BTreeSet<&str> =
                fetched.incomplete.iter().map(String::as_str).collect();
            let complete: BTreeSet<&str> = calendar_ids(&calendars)
                .into_iter()
                .filter(|id| !incomplete.contains(id))
                .collect();
            let mut expected: BTreeMap<EventKey, Event> = BTreeMap::new();
            for event in &fetched.events {
                if complete.contains(event.key.calendar.as_str()) {
                    expected.insert(event.key.clone(), event.clone());
                }
            }
            let mut actual: BTreeMap<EventKey, Event> = BTreeMap::new();
            for event in &after {
                if event.key.account == account
                    && complete.contains(event.key.calendar.as_str())
                    && window.overlaps(event)
                {
                    actual.insert(event.key.clone(), event.clone());
                }
            }
            assert_eq!(actual, expected);
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn reconcile_only_touches_the_synced_account_and_window() {
    property(
        scenario(),
        |_cx, (raw_stored, account, calendars, day, hours, raws, modes, flags)| {
            let stored = dedup(&raw_stored);
            let window = window_for(day, hours);
            let fetched = fetched_for(&account, &calendars, &stored, &raws, &modes, window, &flags);
            let after = apply(&stored, &reconcile(&stored, &fetched, &account, window));
            let ids = calendar_ids(&calendars);

            // Another account's events are untouched, bit for bit.
            let before_other: Vec<&Event> =
                stored.iter().filter(|e| e.key.account != account).collect();
            let after_other: Vec<&Event> =
                after.iter().filter(|e| e.key.account != account).collect();
            assert_eq!(before_other, after_other);

            // This account's events in fetched calendars, outside the window, are untouched unless
            // the same key was re-fetched.
            let fresh: BTreeMap<EventKey, Event> = fetched
                .events
                .iter()
                .map(|e| (e.key.clone(), e.clone()))
                .collect();
            let after_map: BTreeMap<EventKey, &Event> =
                after.iter().map(|e| (e.key.clone(), e)).collect();
            for event in stored.iter().filter(|e| {
                e.key.account == account
                    && ids.contains(e.key.calendar.as_str())
                    && !window.overlaps(e)
            }) {
                match fresh.get(&event.key) {
                    Some(replacement) => {
                        assert_eq!(after_map.get(&event.key).copied(), Some(replacement));
                    }
                    None => assert_eq!(after_map.get(&event.key).copied(), Some(event)),
                }
            }
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn no_event_survives_in_a_calendar_the_fetch_dropped() {
    property(
        scenario(),
        |_cx, (stored, account, calendars, day, hours, raws, modes, flags)| {
            let window = window_for(day, hours);
            let fetched = fetched_for(&account, &calendars, &stored, &raws, &modes, window, &flags);
            let after = apply(&stored, &reconcile(&stored, &fetched, &account, window));
            let ids = calendar_ids(&calendars);
            for event in &after {
                if event.key.account == account {
                    assert!(
                        ids.contains(event.key.calendar.as_str()),
                        "calendar {} was dropped but {:?} survived",
                        event.key.calendar,
                        event.key
                    );
                }
            }
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn a_second_reconcile_of_its_own_result_is_empty() {
    property(
        scenario(),
        |_cx, (stored, account, calendars, day, hours, raws, modes, flags)| {
            let window = window_for(day, hours);
            let fetched = fetched_for(&account, &calendars, &stored, &raws, &modes, window, &flags);
            let after = apply(&stored, &reconcile(&stored, &fetched, &account, window));
            assert_eq!(
                reconcile(&after, &fetched, &account, window),
                SyncPlan::default()
            );
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn an_incomplete_calendar_is_never_a_reason_to_delete() {
    property(
        scenario(),
        |_cx, (stored, account, calendars, day, hours, raws, modes, flags)| {
            let window = window_for(day, hours);
            let fetched = fetched_for(&account, &calendars, &stored, &raws, &modes, window, &flags);
            let plan = reconcile(&stored, &fetched, &account, window);
            let incomplete: BTreeSet<&str> =
                fetched.incomplete.iter().map(String::as_str).collect();

            for key in &plan.delete {
                assert!(
                    !incomplete.contains(key.calendar.as_str()),
                    "deleted {:?} from an incomplete calendar",
                    key
                );
            }

            // The events an incomplete calendar did return are still stored: incompleteness
            // only suppresses deletes, never upserts.
            let ids = calendar_ids(&calendars);
            let mut fresh: BTreeMap<EventKey, Event> = BTreeMap::new();
            for event in &fetched.events {
                if event.key.account == account && ids.contains(event.key.calendar.as_str()) {
                    fresh.insert(event.key.clone(), event.clone());
                }
            }
            let after: BTreeMap<EventKey, Event> = apply(&stored, &plan)
                .into_iter()
                .map(|e| (e.key.clone(), e))
                .collect();
            for (key, event) in &fresh {
                if incomplete.contains(key.calendar.as_str()) {
                    assert_eq!(
                        after.get(key),
                        Some(event),
                        "an event of the incomplete calendar {} was not stored",
                        key.calendar
                    );
                }
            }
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn the_window_moving_on_is_not_an_upstream_deletion() {
    // Re-sync over a later window whose fetch is exactly the stored events overlapping it,
    // which is what an unchanged upstream looks like. Nothing may be deleted: an event that
    // merely fell behind the window is still cached, not gone.
    let slide_gen = gens::tuple((
        gens::vec(event_gen(), 0..=12),
        account_gen(),
        gens::i64_range(0..=3),
        gens::i64_range(1..=96),
    ));
    property(slide_gen, |_cx, (stored, account, slide, hours)| {
        let later = Window {
            start: anchor() + slide * DAY,
            end: anchor() + slide * DAY + hours * 3_600,
        };
        let calendars: BTreeSet<String> = stored
            .iter()
            .filter(|event| event.key.account == account)
            .map(|event| event.key.calendar.clone())
            .collect();
        let fetched = Fetched {
            calendars: calendars
                .iter()
                .map(|id| Calendar {
                    id: id.clone(),
                    name: id.clone(),
                })
                .collect(),
            incomplete: Vec::new(),
            events: stored
                .iter()
                .filter(|event| event.key.account == account && later.overlaps(event))
                .cloned()
                .collect(),
            warnings: Vec::new(),
        };

        let plan = reconcile(&stored, &fetched, &account, later);
        assert!(
            plan.delete.is_empty(),
            "the window sliding forward deleted {:?}",
            plan.delete
        );
        let changes = changes_for_plan(&stored, &plan);
        assert!(
            changes
                .iter()
                .all(|change| change.kind != ChangeType::EventRemoved),
            "the window sliding forward reported removals"
        );
        let before: BTreeSet<EventKey> = dedup(&stored).into_iter().map(|e| e.key).collect();
        let after: BTreeSet<EventKey> =
            fold(&stored, &changes).into_iter().map(|e| e.key).collect();
        assert_eq!(after, before);
    })
    .failure_dir("none")
    .check();
}

#[test]
fn plans_are_minimal_sorted_and_disjoint() {
    property(
        scenario(),
        |_cx, (stored, account, calendars, day, hours, raws, modes, flags)| {
            let window = window_for(day, hours);
            let fetched = fetched_for(&account, &calendars, &stored, &raws, &modes, window, &flags);
            let plan = reconcile(&stored, &fetched, &account, window);

            let stored_map: BTreeMap<EventKey, Event> = dedup(&stored)
                .into_iter()
                .map(|e| (e.key.clone(), e))
                .collect();

            for event in &plan.upsert {
                assert!(
                    stored_map.get(&event.key) != Some(event),
                    "upsert of an unchanged event: {:?}",
                    event.key
                );
                assert_eq!(event.key.account, account);
            }
            for key in &plan.delete {
                assert!(
                    stored_map.contains_key(key),
                    "delete of an unknown key: {key:?}"
                );
                assert_eq!(key.account, account);
                assert!(
                    plan.upsert.iter().all(|e| e.key != *key),
                    "key in both lists: {key:?}"
                );
            }
            assert!(plan.upsert.windows(2).all(|w| w[0].key < w[1].key));
            assert!(plan.delete.windows(2).all(|w| w[0] < w[1]));
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn an_empty_plan_collapses_the_store_to_its_sorted_dedup() {
    property(gens::vec(event_gen(), 0..=12), |_cx, stored| {
        assert_eq!(apply(&stored, &SyncPlan::default()), dedup(&stored));
    })
    .failure_dir("none")
    .check();
}

// ---- concrete examples ---------------------------------------------------------------

fn event(account: &str, calendar: &str, id: &str, start: i64, end: i64) -> Event {
    Event {
        key: EventKey {
            account: account.to_owned(),
            calendar: calendar.to_owned(),
            id: id.to_owned(),
        },
        uid: id.to_owned(),
        title: id.to_owned(),
        location: String::new(),
        description: String::new(),
        start,
        end,
        all_day: false,
        status: Status::Confirmed,
        response: Response::Accepted,
        busy: true,
        url: String::new(),
    }
}

fn calendar(id: &str) -> Calendar {
    Calendar {
        id: id.to_owned(),
        name: id.to_owned(),
    }
}

#[test]
fn reconcile_handles_a_vanished_calendar_a_window_delete_and_a_new_event() {
    let window = Window {
        start: 1_000,
        end: 2_000,
    };
    let outside = event("a", "c1", "out", 5_000, 6_000);
    let dropped_calendar = event("a", "c2", "gone", 5_000, 6_000);
    let dropped_window = event("a", "c1", "old", 1_500, 1_600);
    let other_account = event("b", "c1", "other", 1_500, 1_600);
    let fresh = event("a", "c1", "new", 1_200, 1_300);
    let stored = vec![
        outside.clone(),
        dropped_calendar.clone(),
        dropped_window.clone(),
        other_account.clone(),
    ];
    let fetched = Fetched {
        incomplete: Vec::new(),
        calendars: vec![calendar("c1")],
        events: vec![fresh.clone()],
        warnings: Vec::new(),
    };

    let plan = reconcile(&stored, &fetched, "a", window);
    assert_eq!(plan.upsert, vec![fresh.clone()]);
    assert_eq!(
        plan.delete,
        vec![dropped_window.key.clone(), dropped_calendar.key.clone()],
        "deletes are sorted by key: c1 before c2"
    );
    assert_eq!(
        apply(&stored, &plan),
        vec![fresh, outside, other_account],
        "apply returns the surviving events sorted by key"
    );
}

#[test]
fn reconcile_is_a_no_op_when_the_fetch_matches_the_store() {
    let window = Window {
        start: 0,
        end: 10_000,
    };
    let a = event("a", "c1", "e1", 100, 200);
    let b = event("a", "c1", "e2", 20_000, 20_100);
    let fetched = Fetched {
        incomplete: Vec::new(),
        calendars: vec![calendar("c1")],
        events: vec![a.clone(), b.clone()],
        warnings: Vec::new(),
    };
    let plan = reconcile(&[a, b], &fetched, "a", window);
    assert_eq!(plan, SyncPlan::default());
}

#[test]
fn duplicate_fetched_keys_keep_the_last_one() {
    let window = Window {
        start: 0,
        end: 10_000,
    };
    let first = event("a", "c1", "e1", 100, 200);
    let mut last = first.clone();
    last.title = "moved".to_owned();
    last.start = 300;
    last.end = 400;
    let fetched = Fetched {
        incomplete: Vec::new(),
        calendars: vec![calendar("c1")],
        events: vec![first, last.clone()],
        warnings: Vec::new(),
    };
    let plan = reconcile(&[], &fetched, "a", window);
    assert_eq!(plan.upsert, vec![last]);
    assert!(plan.delete.is_empty());
}

#[test]
fn a_fetched_event_in_an_unlisted_calendar_does_not_restore_it() {
    let window = Window {
        start: 0,
        end: 10_000,
    };
    // Calendar c2 vanished from the calendar list, yet an event of c2 was still returned.
    // A gone calendar must stay gone: the stray event is ignored and the stored one is deleted.
    let stored = event("a", "c2", "e1", 100, 200);
    let fetched = Fetched {
        incomplete: Vec::new(),
        calendars: vec![calendar("c1")],
        events: vec![stored.clone()],
        warnings: Vec::new(),
    };
    let plan = reconcile(std::slice::from_ref(&stored), &fetched, "a", window);
    assert!(plan.upsert.is_empty(), "{:?}", plan.upsert);
    assert_eq!(plan.delete, vec![stored.key.clone()]);
    assert!(apply(&[stored], &plan).is_empty());
}
