#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use tear_pbt::prelude::*;
use whatsup_core::event::{Event, EventKey, NotifiedKey, Response, Status};
use whatsup_core::remind::{RemindPolicy, compose, due, keys};
use whatsup_core::time::{FixedOffset, days_from_civil};

const HOUR: i64 = 3_600;
const DAY: i64 = 24 * HOUR;

/// The instant the generated fixtures are built around: 2026-12-15T00:00:00Z.
fn anchor() -> i64 {
    days_from_civil(2026, 12, 15) * DAY
}

fn account_gen() -> Gen<String> {
    gens::constant_from(["a", "b"]).map(str::to_owned)
}

fn calendar_gen() -> Gen<String> {
    gens::constant_from(["c1", "c2"]).map(str::to_owned)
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

/// A reminder policy with realistic bounds (lead up to two hours, grace up to half an hour).
fn policy_gen() -> Gen<RemindPolicy> {
    gens::tuple((
        gens::i64_range(0..=7_200),
        gens::i64_range(0..=1_800),
        gens::u8_range(0..=23),
    ))
    .map(|(lead, grace, all_day_hour)| RemindPolicy {
        lead,
        grace,
        all_day_hour,
    })
}

/// An event from small key sets and times a few days either side of [`anchor`], with all-day
/// events as whole-day epochs, zero durations, every status and every response.
fn event_gen() -> Gen<Event> {
    let identity = gens::tuple((account_gen(), calendar_gen(), id_gen()));
    let timing = gens::tuple((
        gens::i64_range(-2..=5),
        gens::i64_range(0..=1_439),
        gens::bool(),
        gens::i64_range(0..=2),
        gens::i64_range(0..=12),
    ));
    let meta = gens::tuple((
        status_gen(),
        response_gen(),
        gens::bool(),
        gens::string().max_len(16),
        gens::string().max_len(16),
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
                (start, start + hours * HOUR)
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

fn notified_of(events: &[Event]) -> BTreeSet<NotifiedKey> {
    keys(events).into_iter().collect()
}

fn identity(event: &Event) -> NotifiedKey {
    NotifiedKey {
        key: event.key.clone(),
        start: event.start,
    }
}

#[test]
fn reminding_the_same_instant_twice_returns_nothing_the_second_time() {
    property(
        gens::tuple((
            gens::vec(event_gen(), 0..=12),
            policy_gen(),
            gens::i64_range(anchor() - 2 * DAY..=anchor() + 4 * DAY),
            gens::i32_range(-50_400..=50_400),
        )),
        |_cx, (events, policy, now, offset)| {
            let offsets = FixedOffset(offset);
            let first = due(&events, &BTreeSet::new(), now, &policy, &offsets);
            let notified = notified_of(&first);
            let second = due(&events, &notified, now, &policy, &offsets);
            assert!(
                second.is_empty(),
                "reminded twice at {now}: {second:?} (offset {offset})"
            );
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn every_key_is_reminded_at_most_once_across_ticks() {
    property(
        gens::tuple((
            gens::vec(event_gen(), 0..=12),
            policy_gen(),
            gens::vec(gens::i64_range(1..=3_600), 0..=96),
        )),
        |_cx, (events, policy, steps)| {
            let offsets = FixedOffset(-6 * 3_600);
            let mut notified: BTreeSet<NotifiedKey> = BTreeSet::new();
            let mut seen: BTreeMap<NotifiedKey, usize> = BTreeMap::new();
            let mut now = anchor();
            for step in steps {
                now += step;
                let batch = due(&events, &notified, now, &policy, &offsets);
                for event in &batch {
                    let id = identity(event);
                    assert!(
                        !notified.contains(&id),
                        "{id:?} was reminded twice by {now}"
                    );
                    *seen.entry(id).or_insert(0) += 1;
                }
                notified.extend(keys(&batch));
            }
            assert!(seen.values().all(|count| *count == 1), "{seen:?}");
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn hourly_ticks_remind_every_event_inside_the_span_exactly_once() {
    property(gens::vec(event_gen(), 0..=16), |_cx, raw| {
        let events = dedup(&raw);
        let policy = RemindPolicy::default();
        let offsets = FixedOffset(0);
        let base = anchor();
        let last = base + 72 * HOUR;

        let mut notified: BTreeSet<NotifiedKey> = BTreeSet::new();
        let mut hits: BTreeMap<NotifiedKey, Vec<i64>> = BTreeMap::new();
        for tick in 0..=72 {
            let now = base + tick * HOUR;
            let batch = due(&events, &notified, now, &policy, &offsets);
            for event in &batch {
                hits.entry(identity(event)).or_default().push(now);
            }
            notified.extend(keys(&batch));
        }

        for event in &events {
            if event.all_day
                || event.status == Status::Cancelled
                || event.response == Response::Declined
            {
                continue;
            }
            if !(event.start > base + policy.lead && event.start < last) {
                continue;
            }
            let id = identity(event);
            let when = hits
                .get(&id)
                .unwrap_or_else(|| panic!("{id:?} was never reminded"));
            assert_eq!(when.len(), 1, "{id:?} was reminded at {when:?}");
            let now = when[0];
            assert!(
                event.start - now <= policy.lead,
                "{id:?} reminded {} s before its start, lead is {}",
                event.start - now,
                policy.lead
            );
            assert!(
                now - event.start <= policy.grace,
                "{id:?} reminded {} s after its start, grace is {}",
                now - event.start,
                policy.grace
            );
        }
    })
    .failure_dir("none")
    .check();
}

#[test]
fn cancelled_declined_and_notified_events_are_never_returned() {
    property(
        gens::tuple((
            gens::vec(event_gen(), 0..=12),
            policy_gen(),
            gens::i64_range(anchor() - 2 * DAY..=anchor() + 4 * DAY),
            gens::i32_range(-50_400..=50_400),
            gens::usize_range(0..=12),
        )),
        |_cx, (events, policy, now, offset, count)| {
            let offsets = FixedOffset(offset);
            let notified = notified_of(&events[..count.min(events.len())]);
            let batch = due(&events, &notified, now, &policy, &offsets);
            for event in &batch {
                assert_ne!(event.status, Status::Cancelled, "{:?}", event.key);
                assert_ne!(event.response, Response::Declined, "{:?}", event.key);
                assert!(!notified.contains(&identity(event)), "{:?}", event.key);
            }
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn returned_timed_events_sit_inside_the_reminder_window() {
    property(
        gens::tuple((
            gens::vec(event_gen(), 0..=12),
            policy_gen(),
            gens::i64_range(anchor() - 2 * DAY..=anchor() + 4 * DAY),
            gens::i32_range(-50_400..=50_400),
        )),
        |_cx, (events, policy, now, offset)| {
            let offsets = FixedOffset(offset);
            let batch = due(&events, &notified_of(&[]), now, &policy, &offsets);
            for event in &batch {
                if event.all_day {
                    continue;
                }
                let start = i128::from(event.start);
                let now = i128::from(now);
                assert!(start >= now - i128::from(policy.grace), "{start} < {now}");
                assert!(start <= now + i128::from(policy.lead), "{start} > {now}");
            }
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn output_is_a_sorted_duplicate_free_subset_of_the_input() {
    property(
        gens::tuple((
            gens::vec(event_gen(), 0..=12),
            policy_gen(),
            gens::i64_range(anchor() - 2 * DAY..=anchor() + 4 * DAY),
            gens::i32_range(-50_400..=50_400),
        )),
        |_cx, (events, policy, now, offset)| {
            let offsets = FixedOffset(offset);
            let batch = due(&events, &notified_of(&[]), now, &policy, &offsets);
            assert!(
                batch
                    .windows(2)
                    .all(|w| (w[0].start, &w[0].key) < (w[1].start, &w[1].key))
            );
            let distinct: BTreeSet<&EventKey> = batch.iter().map(|e| &e.key).collect();
            assert_eq!(distinct.len(), batch.len(), "duplicate keys in {batch:?}");
            let input: BTreeSet<&Event> = events.iter().collect();
            for event in &batch {
                assert!(input.contains(event));
            }
            assert!(batch.len() <= events.len());
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn all_day_events_follow_the_local_day_and_hour() {
    property(
        gens::tuple((
            gens::i64_range(-2..=4),
            gens::i64_range(0..=3),
            gens::i64_range(anchor() - 3 * DAY..=anchor() + 5 * DAY),
            gens::i32_range(-50_400..=50_400),
            gens::u8_range(0..=23),
        )),
        |_cx, (day, length, now, offset, hour)| {
            let start = anchor() + day * DAY;
            let event = all_day_event("e1", start, start + length * DAY);
            let offsets = FixedOffset(offset);
            let policy = RemindPolicy {
                lead: 75 * 60,
                grace: 10 * 60,
                all_day_hour: hour,
            };
            let batch = due(
                std::slice::from_ref(&event),
                &notified_of(&[]),
                now,
                &policy,
                &offsets,
            );

            let local = now + i64::from(offset);
            let local_date = local.div_euclid(DAY) * DAY;
            let local_hour = local.rem_euclid(DAY) / HOUR;
            let expected = local_date >= event.start
                && local_date < event.end
                && local_hour >= i64::from(hour);
            assert_eq!(
                !batch.is_empty(),
                expected,
                "now={now} offset={offset} hour={hour} event={event:?}"
            );
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn compose_is_none_exactly_when_nothing_is_due_and_stays_plain_text() {
    property(
        gens::tuple((
            gens::vec(event_gen(), 0..=12),
            policy_gen(),
            gens::i64_range(anchor() - 2 * DAY..=anchor() + 4 * DAY),
            gens::i32_range(-50_400..=50_400),
        )),
        |_cx, (events, policy, now, offset)| {
            let offsets = FixedOffset(offset);
            let batch = due(&events, &notified_of(&[]), now, &policy, &offsets);
            let note = compose(&batch, now, &offsets);
            assert_eq!(note.is_some(), !batch.is_empty());
            let Some(note) = note else {
                return;
            };
            assert!(
                note.title.chars().all(|c| !c.is_ascii_control()),
                "control character in title {:?}",
                note.title
            );
            assert!(
                note.body
                    .chars()
                    .all(|c| c == '\n' || !c.is_ascii_control()),
                "control character in body {:?}",
                note.body
            );
            if batch.len() <= 8 {
                for event in &batch {
                    if event.title.is_empty() || event.title.chars().any(char::is_control) {
                        continue;
                    }
                    assert!(
                        note.title.contains(&event.title) || note.body.contains(&event.title),
                        "title {:?} missing from {note:?}",
                        event.title
                    );
                }
            }
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn moving_an_event_makes_it_due_again() {
    property(
        gens::tuple((
            account_gen(),
            calendar_gen(),
            id_gen(),
            gens::i64_range(1..=3_600),
            gens::i64_range(0..=3_600),
            gens::i32_range(-50_400..=50_400),
        )),
        |_cx, (account, calendar, id, delta, duration, offset)| {
            let offsets = FixedOffset(offset);
            let now = anchor();
            let policy = RemindPolicy::default();
            let mut event = timed_event(
                &account,
                &calendar,
                &id,
                now - HOUR,
                now - HOUR + duration,
                "Standup",
            );
            let before = identity(&event);
            let notified = notified_of(std::slice::from_ref(&event));

            event.start = now + delta;
            event.end = event.start + duration;
            let after = identity(&event);
            assert_ne!(before, after, "moving an event must change its identity");

            let batch = due(
                std::slice::from_ref(&event),
                &notified,
                now,
                &policy,
                &offsets,
            );
            assert!(
                batch.iter().any(|e| e.key == event.key),
                "moved event was not reminded again: {event:?}"
            );
        },
    )
    .failure_dir("none")
    .check();
}

// ---- concrete examples ---------------------------------------------------------------

fn timed_event(
    account: &str,
    calendar: &str,
    id: &str,
    start: i64,
    end: i64,
    title: &str,
) -> Event {
    Event {
        key: EventKey {
            account: account.to_owned(),
            calendar: calendar.to_owned(),
            id: id.to_owned(),
        },
        uid: id.to_owned(),
        title: title.to_owned(),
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

fn all_day_event(id: &str, start: i64, end: i64) -> Event {
    let mut event = timed_event("a", "c1", id, start, end, id);
    event.all_day = true;
    event
}

#[test]
fn default_policy_is_75_minutes_10_minutes_and_8_am() {
    let policy = RemindPolicy::default();
    assert_eq!(policy.lead, 4_500);
    assert_eq!(policy.grace, 600);
    assert_eq!(policy.all_day_hour, 8);
}

#[test]
fn timed_events_are_due_inside_the_reminder_window() {
    let now = anchor();
    let offsets = FixedOffset(0);
    let policy = RemindPolicy::default();
    let empty = BTreeSet::new();
    let at = |start: i64| timed_event("a", "c1", "e1", start, start + 1_800, "Sync");

    for (start, expected) in [
        (now + 4_500, true),
        (now + 4_501, false),
        (now - 600, true),
        (now - 601, false),
    ] {
        let batch = due(&[at(start)], &empty, now, &policy, &offsets);
        assert_eq!(!batch.is_empty(), expected, "start offset {}", start - now);
    }
}

#[test]
fn cancelled_declined_and_already_notified_events_are_skipped() {
    let now = anchor();
    let offsets = FixedOffset(0);
    let policy = RemindPolicy::default();
    let empty = BTreeSet::new();
    let base = timed_event("a", "c1", "e1", now, now + 1_800, "Sync");

    let mut cancelled = base.clone();
    cancelled.status = Status::Cancelled;
    assert!(due(&[cancelled], &empty, now, &policy, &offsets).is_empty());

    let mut declined = base.clone();
    declined.response = Response::Declined;
    assert!(due(&[declined], &empty, now, &policy, &offsets).is_empty());

    let notified = notified_of(std::slice::from_ref(&base));
    assert!(due(&[base], &notified, now, &policy, &offsets).is_empty());
}

#[test]
fn all_day_events_follow_the_local_day() {
    // 2026-12-15 all day, seen from UTC-6: local midnight is 06:00Z.
    let offsets = FixedOffset(-6 * 3_600);
    let start = anchor();
    let event = all_day_event("e1", start, start + DAY);
    let policy = RemindPolicy::default();
    let empty = BTreeSet::new();

    for (offset, expected) in [
        (5 * HOUR, false),  // 23:00 local on the previous day
        (6 * HOUR, false),  // 00:00 local, before all_day_hour
        (13 * HOUR, false), // 07:00 local
        (14 * HOUR, true),  // 08:00 local
        (29 * HOUR, true),  // 23:00 local on the event's day
        (30 * HOUR, false), // 00:00 local on the next day
    ] {
        let batch = due(
            std::slice::from_ref(&event),
            &empty,
            start + offset,
            &policy,
            &offsets,
        );
        assert_eq!(!batch.is_empty(), expected, "offset {:?}", offset);
    }
}

#[test]
fn keys_are_sorted_and_deduplicated() {
    let a = timed_event("b", "c1", "e1", 100, 200, "Late");
    let b = timed_event("a", "c1", "e1", 100, 200, "Early");
    let all = keys(&[a.clone(), b.clone(), a.clone()]);
    assert_eq!(
        all,
        vec![
            NotifiedKey {
                key: b.key.clone(),
                start: 100
            },
            NotifiedKey {
                key: a.key.clone(),
                start: 100
            }
        ]
    );
}

#[test]
fn compose_renders_one_timed_event() {
    let start = anchor() + 9 * HOUR;
    let mut event = timed_event("a", "c1", "e1", start, start + 1_800, "Standup");
    event.location = "Room 1".to_owned();
    let note = compose(&[event], anchor(), &FixedOffset(0)).unwrap();
    assert_eq!(note.title, "Standup at 09:00");
    assert_eq!(note.body, "Room 1");
}

#[test]
fn compose_renders_one_all_day_event() {
    let mut event = all_day_event("e1", anchor(), anchor() + DAY);
    event.title = "Holiday".to_owned();
    let note = compose(&[event], anchor(), &FixedOffset(0)).unwrap();
    assert_eq!(note.title, "Holiday today");
    assert_eq!(note.body, "");
}

#[test]
fn compose_falls_back_to_no_title() {
    let start = anchor() + 9 * HOUR;
    let event = timed_event("a", "c1", "e1", start, start + 1_800, "");
    let note = compose(&[event], anchor(), &FixedOffset(0)).unwrap();
    assert_eq!(note.title, "(no title) at 09:00");
}

#[test]
fn compose_lists_several_events_and_truncates_after_eight() {
    let offsets = FixedOffset(0);
    let mut events = Vec::new();
    for i in 0..10 {
        let start = anchor() + (9 + i) * HOUR;
        let event = timed_event(
            "a",
            "c1",
            &format!("e{i}"),
            start,
            start + 600,
            &format!("Meeting {i}"),
        );
        events.push(event);
    }

    let note = compose(&events, anchor(), &offsets).unwrap();
    assert_eq!(note.title, "10 events coming up");
    let lines: Vec<&str> = note.body.lines().collect();
    assert_eq!(lines.len(), 9, "{lines:?}");
    assert_eq!(lines[0], "09:00  Meeting 0");
    assert_eq!(lines[7], "16:00  Meeting 7");
    assert_eq!(lines[8], "… and 2 more");

    let note = compose(&events[..3], anchor(), &offsets).unwrap();
    assert_eq!(note.title, "3 events coming up");
    assert_eq!(
        note.body,
        "09:00  Meeting 0\n10:00  Meeting 1\n11:00  Meeting 2"
    );
}

#[test]
fn compose_strips_control_characters() {
    let start = anchor() + 9 * HOUR;
    let mut event = timed_event("a", "c1", "e1", start, start + 1_800, "Bad\ttitle\u{1}");
    event.location = "Room\u{7}1\nFloor 2".to_owned();
    let note = compose(&[event], anchor(), &FixedOffset(0)).unwrap();
    assert_eq!(note.title, "Badtitle at 09:00");
    assert_eq!(note.body, "Room1\nFloor 2");
}

#[test]
fn compose_of_nothing_is_none() {
    assert_eq!(compose(&[], anchor(), &FixedOffset(0)), None);
}
