#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use tear_pbt::prelude::*;
use whatsup_core::event::{Event, EventKey, Response, Status};
use whatsup_core::time::{FixedOffset, days_from_civil};
use whatsup_core::upcoming::{start_instant, starting};

const DAY: i64 = 86_400;

/// The instant the generated fixtures are built around: 2026-12-15T00:00:00Z.
fn anchor() -> i64 {
    days_from_civil(2026, 12, 15) * DAY
}

fn status_gen() -> Gen<Status> {
    gens::constant_from([Status::Confirmed, Status::Tentative, Status::Cancelled])
}

fn id_gen() -> Gen<String> {
    gens::constant_from(["e1", "e2", "e3", "e4", "e5"]).map(str::to_owned)
}

fn event(key: EventKey, start: i64, end: i64, all_day: bool, status: Status) -> Event {
    Event {
        key,
        uid: String::new(),
        title: String::from("e"),
        location: String::new(),
        description: String::new(),
        start,
        end,
        all_day,
        status,
        response: Response::Accepted,
        busy: true,
        url: String::new(),
    }
}

/// A timed event: starts land on a small grid of hours (so many of them share a start instant),
/// some are zero-length and some are cancelled.
fn timed_gen() -> Gen<Event> {
    gens::tuple((
        id_gen(),
        gens::i64_range(-4..=12),
        gens::i64_range(0..=4),
        status_gen(),
    ))
    .map(|(id, hour, hours, status)| {
        let start = anchor() + hour * 3_600;
        let key = EventKey {
            account: "a".to_owned(),
            calendar: "c".to_owned(),
            id,
        };
        event(key, start, start + hours * 3_600, false, status)
    })
}

/// An all-day event: its `start` is UTC midnight of a whole day in a small band around the
/// anchor.
fn all_day_gen() -> Gen<Event> {
    gens::tuple((id_gen(), gens::i64_range(-3..=5), status_gen())).map(|(id, day, status)| {
        let start = anchor() + day * DAY;
        let key = EventKey {
            account: "a".to_owned(),
            calendar: "c".to_owned(),
            id,
        };
        event(key, start, start + DAY, true, status)
    })
}

fn events_gen(max: usize) -> Gen<Vec<Event>> {
    gens::tuple((
        gens::vec(timed_gen(), 0..=max),
        gens::vec(all_day_gen(), 0..=max / 2),
    ))
    .map(|(mut timed, all_day)| {
        timed.extend(all_day);
        timed
    })
}

fn sort_key(events: &mut [Event], offsets: &FixedOffset) {
    events.sort_by(|a, b| {
        start_instant(a, offsets)
            .cmp(&start_instant(b, offsets))
            .then_with(|| a.key.cmp(&b.key))
    });
}

// ---- U1 --------------------------------------------------------------------------------

#[test]
fn paging_partitions_the_range_exactly() {
    let case_gen = gens::tuple((
        events_gen(12),
        gens::i64_range(-4..=12),
        gens::i64_range(1..=20),
        gens::i64_range(1..=10),
        gens::i32_range(-14 * 3_600..=14 * 3_600),
    ));
    property(
        case_gen,
        |_cx, (events, from_hour, hours, limit, offset)| {
            let offsets = FixedOffset(offset);
            let limit = limit as usize;
            let after = anchor() + from_hour * 3_600;
            let until = after + hours * 3_600;

            let mut seen: Vec<Event> = Vec::new();
            let mut cursor = after;
            let mut pages = 0usize;
            loop {
                pages += 1;
                assert!(pages < 1_000, "paging did not terminate");
                let page = starting(&events, cursor, until, limit, &offsets);
                for event in &page.events {
                    assert_ne!(
                        event.status,
                        Status::Cancelled,
                        "a cancelled event was returned"
                    );
                    let start = start_instant(event, &offsets);
                    assert!(
                        cursor < start && start <= until,
                        "{start} is outside ({cursor}, {until}]"
                    );
                }
                let truncated = page.truncated;
                let next_after = page.next_after;
                if page.events.len() > limit {
                    let boundary = start_instant(&page.events[limit - 1], &offsets);
                    assert_eq!(next_after, boundary);
                }
                seen.extend(page.events);
                if !truncated {
                    assert_eq!(next_after, until);
                    break;
                }
                assert!(
                    next_after > cursor,
                    "next_after must move forward: {next_after} <= {cursor}"
                );
                cursor = next_after;
            }

            let mut expected: Vec<Event> = events
                .iter()
                .filter(|event| event.status != Status::Cancelled)
                .filter(|event| {
                    let start = start_instant(event, &offsets);
                    after < start && start <= until
                })
                .cloned()
                .collect();
            sort_key(&mut expected, &offsets);
            assert_eq!(
                seen, expected,
                "every event in range exactly once, in order"
            );
        },
    )
    .failure_dir("none")
    .check();
}

// ---- U2 --------------------------------------------------------------------------------

#[test]
fn consecutive_ranges_cover_one_range() {
    let case_gen = gens::tuple((
        events_gen(10),
        gens::i64_range(-4..=8),
        gens::i64_range(1..=8),
        gens::i64_range(1..=8),
        gens::i32_range(-14 * 3_600..=14 * 3_600),
    ));
    property(
        case_gen,
        |_cx, (events, from_hour, first, second, offset)| {
            let offsets = FixedOffset(offset);
            let a = anchor() + from_hour * 3_600;
            let b = a + first * 3_600;
            let c = b + second * 3_600;

            let left = starting(&events, a, b, 1_000, &offsets);
            let right = starting(&events, b, c, 1_000, &offsets);
            let whole = starting(&events, a, c, 1_000, &offsets);
            assert!(!left.truncated && !right.truncated && !whole.truncated);

            let left_set: BTreeSet<Event> = left.events.iter().cloned().collect();
            let right_set: BTreeSet<Event> = right.events.iter().cloned().collect();
            assert!(
                left_set.is_disjoint(&right_set),
                "consecutive pages overlapped"
            );
            let union: BTreeSet<Event> = left_set.union(&right_set).cloned().collect();
            let whole_set: BTreeSet<Event> = whole.events.iter().cloned().collect();
            assert_eq!(
                union, whole_set,
                "two consecutive pages are the whole range"
            );
        },
    )
    .failure_dir("none")
    .check();
}

// ---- U3 --------------------------------------------------------------------------------

#[test]
fn a_page_only_exceeds_the_limit_for_a_shared_start() {
    let case_gen = gens::tuple((
        events_gen(14),
        gens::i64_range(-4..=12),
        gens::i64_range(1..=20),
        gens::i64_range(1..=10),
        gens::i32_range(-14 * 3_600..=14 * 3_600),
    ));
    property(
        case_gen,
        |_cx, (events, from_hour, hours, limit, offset)| {
            let offsets = FixedOffset(offset);
            let limit = limit as usize;
            let after = anchor() + from_hour * 3_600;
            let until = after + hours * 3_600;
            let page = starting(&events, after, until, limit, &offsets);
            if page.events.len() > limit {
                let boundary = start_instant(&page.events[limit - 1], &offsets);
                for event in &page.events[limit..] {
                    assert_eq!(
                        start_instant(event, &offsets),
                        boundary,
                        "a page grew past its limit for events that do not share its last start"
                    );
                }
            }
            assert!(page.events.len() <= limit || page.truncated);
        },
    )
    .failure_dir("none")
    .check();
}

// ---- U4 --------------------------------------------------------------------------------

#[test]
fn all_day_events_use_local_midnight() {
    let case_gen = gens::tuple((
        events_gen(8),
        gens::i64_range(-4..=8),
        gens::i64_range(1..=16),
        gens::i32_range(-14 * 3_600..=14 * 3_600),
    ));
    property(case_gen, |_cx, (events, from_hour, hours, offset)| {
        let offsets = FixedOffset(offset);
        let after = anchor() + from_hour * 3_600;
        let until = after + hours * 3_600;
        let page = starting(&events, after, until, 1_000, &offsets);
        assert!(!page.truncated, "1000 is more than the generated events");

        for event in events
            .iter()
            .filter(|event| event.all_day && event.status != Status::Cancelled)
        {
            let day = event.start.div_euclid(DAY);
            let instant = day * DAY - offset as i64;
            let selected = after < instant && instant <= until;
            // Generated keys may repeat, so identity is (key, date, all_day) here.
            let returned = page.events.iter().any(|page_event| {
                page_event.key == event.key && page_event.start == event.start && page_event.all_day
            });
            assert_eq!(
                returned, selected,
                "all-day event on day {day} with offset {offset}: selected={selected}"
            );
        }
    })
    .failure_dir("none")
    .check();
}
