#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};

use tear_pbt::prelude::*;
use whatsup_core::event::{Calendar, Event, EventKey, Fetched, Response, Status, Window};
use whatsup_core::feed::{
    Change, ChangeType, Cursor, CursorError, FeedRow, account_change, changes_for_plan,
    check_cursor, fold,
};
use whatsup_core::render::{change_json, event_json};
use whatsup_core::sync::{SyncPlan, apply, reconcile};
use whatsup_core::time::{FixedOffset, days_from_civil, format_date, format_rfc3339_utc};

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

/// An event from small key sets (so updates and collisions happen) and times a few days either
/// side of the anchor, all-day ones as whole-day epochs and some with zero duration.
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

/// One sync's inputs: the account, the window, the calendars the server listed, which of those
/// came back incomplete, and the events the fetch returned (on listed or unlisted calendars,
/// sometimes duplicated, sometimes outside the window).
#[derive(Clone, Debug)]
struct Sync {
    account: String,
    window: Window,
    calendars: Vec<String>,
    incomplete: Vec<String>,
    events: Vec<Event>,
}

impl Sync {
    fn fetched(&self) -> Fetched {
        Fetched {
            calendars: self
                .calendars
                .iter()
                .map(|id| Calendar {
                    id: id.clone(),
                    name: id.clone(),
                })
                .collect(),
            incomplete: self.incomplete.clone(),
            events: self.events.clone(),
            warnings: Vec::new(),
        }
    }
}

fn sync_gen() -> Gen<Sync> {
    let shape = gens::tuple((
        account_gen(),
        gens::i64_range(-3..=4),
        gens::i64_range(1..=96),
        gens::vec(calendar_gen(), 0..=3),
        gens::vec(gens::bool(), 0..=3),
        gens::vec(event_gen(), 0..=8),
        gens::vec(gens::bool(), 0..=8),
    ));
    shape.map(
        |(account, day, hours, raw_calendars, flags, raw_events, unlisted)| {
            let mut calendars: Vec<String> = Vec::new();
            for id in raw_calendars {
                if !calendars.contains(&id) {
                    calendars.push(id);
                }
            }
            let incomplete: Vec<String> = calendars
                .iter()
                .enumerate()
                .filter(|(index, _)| flags.get(*index).copied().unwrap_or(false))
                .map(|(_, id)| id.clone())
                .collect();
            let window = Window {
                start: anchor() + day * DAY,
                end: anchor() + day * DAY + hours * 3_600,
            };
            let events = raw_events
                .into_iter()
                .enumerate()
                .map(|(index, mut event)| {
                    event.key.account = account.clone();
                    event.key.calendar = match unlisted.get(index).copied() {
                        Some(true) | None => "c9".to_owned(),
                        Some(false) if calendars.is_empty() => "c9".to_owned(),
                        Some(false) => calendars[index % calendars.len()].clone(),
                    };
                    event
                })
                .collect();
            Sync {
                account,
                window,
                calendars,
                incomplete,
                events,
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

fn by_key(events: &[Event]) -> BTreeMap<EventKey, Event> {
    events.iter().map(|e| (e.key.clone(), e.clone())).collect()
}

/// The fetch's view of the account: one event per key, listed calendars only.
fn fresh_of(sync: &Sync) -> BTreeMap<EventKey, Event> {
    let listed: BTreeSet<&str> = sync.calendars.iter().map(String::as_str).collect();
    let mut fresh = BTreeMap::new();
    for event in &sync.events {
        if event.key.account == sync.account && listed.contains(event.key.calendar.as_str()) {
            fresh.insert(event.key.clone(), event.clone());
        }
    }
    fresh
}

fn hex_feed_gen() -> Gen<String> {
    gens::u64_range(0..=u64::MAX).map(|value| format!("{value:016x}"))
}

// ---- F1 --------------------------------------------------------------------------------

#[test]
fn the_feed_replays_into_the_store() {
    property(gens::vec(sync_gen(), 1..=6), |_cx, syncs| {
        let mut stored: Vec<Event> = Vec::new();
        let mut all: Vec<Change> = Vec::new();
        let mut states: Vec<Vec<Event>> = Vec::new();
        let mut ends: Vec<usize> = Vec::new();

        for sync in &syncs {
            let fetched = sync.fetched();
            let plan = reconcile(&stored, &fetched, &sync.account, sync.window);
            let changes = changes_for_plan(&stored, &plan);
            assert_eq!(fold(&stored, &changes), apply(&stored, &plan));
            stored = apply(&stored, &plan);
            all.extend(changes);
            states.push(stored.clone());
            ends.push(all.len());
        }

        assert_eq!(
            fold(&[], &all),
            stored,
            "the whole feed replays into the store"
        );
        for (index, end) in ends.iter().enumerate() {
            assert_eq!(
                fold(&[], &all[..*end]),
                states[index],
                "the feed up to sync {} replays into the store of that moment",
                index
            );
        }
    })
    .failure_dir("none")
    .check();
}

// ---- F2 --------------------------------------------------------------------------------

#[test]
fn a_sync_that_changes_nothing_appends_nothing() {
    let case_gen = gens::tuple((gens::vec(event_gen(), 0..=8), sync_gen()));
    property(case_gen, |_cx, (stored, sync)| {
        let fetched = sync.fetched();
        let after = apply(
            &stored,
            &reconcile(&stored, &fetched, &sync.account, sync.window),
        );
        let second = reconcile(&after, &fetched, &sync.account, sync.window);
        assert_eq!(second, SyncPlan::default(), "a repeated sync is a no-op");
        assert!(
            changes_for_plan(&after, &second).is_empty(),
            "a repeated sync appended a change"
        );
    })
    .failure_dir("none")
    .check();
}

// ---- F3 --------------------------------------------------------------------------------

#[test]
fn every_change_matches_what_the_plan_actually_did() {
    let case_gen = gens::tuple((gens::vec(event_gen(), 0..=8), sync_gen()));
    property(case_gen, |_cx, (stored, sync)| {
        let fetched = sync.fetched();
        let plan = reconcile(&stored, &fetched, &sync.account, sync.window);
        let changes = changes_for_plan(&stored, &plan);
        let before = by_key(&stored);
        let fresh = fresh_of(&sync);

        let mut seen: BTreeSet<EventKey> = BTreeSet::new();
        for change in &changes {
            let Some(event) = change.event.as_ref() else {
                panic!("{:?} carries no event", change.kind)
            };
            assert!(
                seen.insert(event.key.clone()),
                "key {:?} appears twice in one batch",
                event.key
            );
            assert_eq!(change.account, event.key.account);
            match change.kind {
                ChangeType::EventAdded => {
                    assert!(
                        !before.contains_key(&event.key),
                        "EventAdded for a key that was already stored: {:?}",
                        event.key
                    );
                    assert_eq!(
                        fresh.get(&event.key),
                        Some(event),
                        "EventAdded does not carry the fetched event"
                    );
                }
                ChangeType::EventChanged => {
                    let old = before.get(&event.key).unwrap_or_else(|| {
                        panic!("EventChanged for an unknown key: {:?}", event.key)
                    });
                    assert_ne!(old, event, "EventChanged carried the unchanged event");
                    assert_eq!(
                        fresh.get(&event.key),
                        Some(event),
                        "EventChanged does not carry the new event"
                    );
                }
                ChangeType::EventRemoved => {
                    assert_eq!(
                        before.get(&event.key),
                        Some(event),
                        "EventRemoved does not carry the old event"
                    );
                    assert!(!fresh.contains_key(&event.key));
                }
                other => panic!("a sync plan produced {other:?}"),
            }
        }
        assert_eq!(changes.len(), plan.delete.len() + plan.upsert.len());
    })
    .failure_dir("none")
    .check();
}

// ---- F4 --------------------------------------------------------------------------------

#[test]
fn a_later_window_with_an_unchanged_fetch_reports_no_removals() {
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
        assert!(plan.delete.is_empty(), "deleted {:?}", plan.delete);
        let changes = changes_for_plan(&stored, &plan);
        assert!(
            changes
                .iter()
                .all(|change| change.kind != ChangeType::EventRemoved),
            "the window moving on was reported as an upstream deletion"
        );
        let before: BTreeSet<EventKey> = dedup(&stored).into_iter().map(|e| e.key).collect();
        let after: BTreeSet<EventKey> =
            fold(&stored, &changes).into_iter().map(|e| e.key).collect();
        assert_eq!(after, before);
    })
    .failure_dir("none")
    .check();
}

// ---- F5 --------------------------------------------------------------------------------

#[test]
fn cursors_round_trip() {
    property(
        gens::tuple((hex_feed_gen(), gens::i64_range(0..=i64::MAX))),
        |_cx, (feed, seq)| {
            let cursor = Cursor { feed, seq };
            assert_eq!(Cursor::parse(&cursor.encode()), Some(cursor));
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn arbitrary_strings_are_never_mistaken_for_cursors() {
    property(gens::string().max_len(40), |_cx, text| {
        if let Some(cursor) = Cursor::parse(&text) {
            assert_eq!(
                cursor.encode(),
                text,
                "{text:?} parsed but is not what encode produces"
            );
        }
    })
    .failure_dir("none")
    .check();
}

#[test]
fn cursors_reject_what_encode_cannot_produce() {
    let good = "0123456789abcdef-7";
    assert_eq!(
        Cursor::parse(good),
        Some(Cursor {
            feed: "0123456789abcdef".to_owned(),
            seq: 7
        })
    );
    for bad in [
        "",
        "0123456789abcdef",
        "0123456789abcdef-",
        "0123456789abcdef-7x",
        "0123456789abcdef--7",
        "0123456789abcdef-+7",
        "0123456789abcdef-007",
        "0123456789abcdef-7-7",
        "0123456789abcde-7",
        "0123456789abcdef0-7",
        "0123456789abcdeF-7",
        " 0123456789abcdef-7",
        "0123456789abcdef-7 ",
        "0123456789abcdef-\n7",
        "0123456789abcdef-9999999999999999999999",
    ] {
        assert_eq!(Cursor::parse(bad), None, "{bad:?} should not parse");
    }
}

// ---- F6 --------------------------------------------------------------------------------

#[test]
fn check_cursor_names_every_refusal() {
    let feed = "0123456789abcdef";
    assert_eq!(check_cursor(None, feed, Some(4), 10, 3), Ok(3));
    assert_eq!(check_cursor(None, feed, None, 3, 3), Ok(3));
    assert_eq!(
        check_cursor(Some("fedcba9876543210-5"), feed, Some(4), 10, 3),
        Err(CursorError::OtherFeed)
    );
    assert_eq!(
        check_cursor(Some("0123456789abcdef-11"), feed, Some(4), 10, 3),
        Err(CursorError::Ahead)
    );
    assert_eq!(
        check_cursor(Some("0123456789abcdef-2"), feed, Some(4), 10, 3),
        Err(CursorError::Expired)
    );
    assert_eq!(
        check_cursor(Some("0123456789abcdef-10"), feed, Some(4), 10, 3),
        Ok(10)
    );
    assert_eq!(
        check_cursor(Some("not a cursor"), feed, Some(4), 10, 3),
        Err(CursorError::Unreadable)
    );
}

#[test]
fn arbitrary_cursor_strings_are_answered_never_panic() {
    let case_gen = gens::tuple((
        hex_feed_gen(),
        gens::string().max_len(30),
        gens::i64_range(0..=20),
        gens::i64_range(0..=20),
    ));
    property(case_gen, |_cx, (feed, text, newest, dropped)| {
        let result = check_cursor(Some(&text), &feed, Some(dropped + 1), newest, dropped);
        // Whatever the string is, the answer is a refusal or a sequence number.
        match result {
            Ok(seq) => assert!((0..=newest).contains(&seq), "{seq} is outside 0..={newest}"),
            Err(CursorError::Unreadable) => {}
            Err(other) => assert!(
                matches!(
                    other,
                    CursorError::OtherFeed | CursorError::Ahead | CursorError::Expired
                ),
                "{other:?}"
            ),
        }
    })
    .failure_dir("none")
    .check();
}

#[test]
fn paging_visits_every_retained_row_once() {
    let case_gen = gens::tuple((
        gens::i64_range(0..=12),
        gens::i64_range(0..=12),
        gens::vec(gens::i64_range(1..=5), 1..=4),
    ));
    property(case_gen, |_cx, (count, dropped, limits)| {
        let dropped = dropped.min(count);
        let rows: Vec<i64> = (dropped + 1..=count).collect();
        let feed = "0123456789abcdef".to_owned();
        let newest = count;
        let oldest = rows.first().copied();
        let limits: Vec<usize> = limits.iter().map(|limit| *limit as usize).collect();

        let mut after: Option<String> = None;
        let mut visited: Vec<i64> = Vec::new();
        let mut pages = 0usize;
        loop {
            pages += 1;
            assert!(pages < 1_000, "paging did not terminate");
            let Ok(seq) = check_cursor(after.as_deref(), &feed, oldest, newest, dropped) else {
                panic!("a page was refused after {visited:?}");
            };
            let limit = limits[visited.len() % limits.len()];
            let mut page: Vec<i64> = rows
                .iter()
                .copied()
                .filter(|row| *row > seq)
                .take(limit)
                .collect();
            if page.is_empty() {
                break;
            }
            let last = *page.last().unwrap();
            visited.append(&mut page);
            after = Some(
                Cursor {
                    feed: feed.clone(),
                    seq: last,
                }
                .encode(),
            );
        }
        assert_eq!(
            visited, rows,
            "every retained row is visited once, in order"
        );
    })
    .failure_dir("none")
    .check();
}

// ---- F7 --------------------------------------------------------------------------------

#[test]
fn account_trouble_and_recovery_strictly_alternate() {
    let case_gen = gens::tuple((
        gens::vec(gens::bool(), 0..=8),
        account_gen(),
        gens::string().max_len(20),
    ));
    property(case_gen, |_cx, (outcomes, account, message)| {
        let mut previous: Option<bool> = None;
        let mut kinds: Vec<ChangeType> = Vec::new();
        for ok in &outcomes {
            if let Some(change) = account_change(previous, *ok, &account, &message) {
                assert_eq!(change.account, account);
                assert_eq!(change.message, message);
                assert_eq!(change.event, None);
                kinds.push(change.kind);
            }
            previous = Some(*ok);
        }

        // The model: exactly the transitions. A failure after ok/unknown is trouble; a success
        // after a failure is recovery.
        let mut expected: Vec<ChangeType> = Vec::new();
        let mut last: Option<bool> = None;
        for ok in &outcomes {
            match (last, *ok) {
                (Some(false), true) => expected.push(ChangeType::AccountRecovered),
                (_, false) if last != Some(false) => expected.push(ChangeType::AccountTrouble),
                _ => {}
            }
            last = Some(*ok);
        }
        assert_eq!(kinds, expected);

        // Strict alternation, starting with trouble.
        for (index, kind) in kinds.iter().enumerate() {
            let want = if index % 2 == 0 {
                ChangeType::AccountTrouble
            } else {
                ChangeType::AccountRecovered
            };
            assert_eq!(*kind, want, "change {index}");
        }

        // A run of identical outcomes produces at most one change.
        let runs = if outcomes.is_empty() {
            0
        } else {
            1 + outcomes
                .windows(2)
                .filter(|pair| pair[0] != pair[1])
                .count()
        };
        assert!(
            kinds.len() <= runs,
            "{} changes for {runs} runs",
            kinds.len()
        );
    })
    .failure_dir("none")
    .check();
}

// ---- F8 --------------------------------------------------------------------------------

fn change_gen() -> Gen<Change> {
    let event_change = gens::tuple((
        gens::constant_from([
            ChangeType::EventAdded,
            ChangeType::EventChanged,
            ChangeType::EventRemoved,
        ]),
        event_gen(),
    ))
    .map(|(kind, event)| Change {
        kind,
        account: event.key.account.clone(),
        event: Some(event),
        message: String::new(),
    });
    let account_only = gens::tuple((
        gens::constant_from([
            ChangeType::AccountTrouble,
            ChangeType::AccountRecovered,
            ChangeType::AccountRemoved,
        ]),
        account_gen(),
    ))
    .map(|(kind, account)| Change {
        kind,
        account,
        event: None,
        message: String::new(),
    });
    gens::one_of([event_change, account_only])
}

#[test]
fn change_types_round_trip_and_change_json_carries_the_row() {
    for kind in ChangeType::ALL {
        assert_eq!(ChangeType::parse(kind.as_str()), Some(kind));
    }
    for bad in ["", "event", "Event.Added", "account.failed"] {
        assert_eq!(ChangeType::parse(bad), None, "{bad:?}");
    }

    let case_gen = gens::tuple((
        gens::i64_range(1..=1_000_000),
        gens::i64_range(-2_000_000_000..=2_000_000_000),
        change_gen(),
        gens::i32_range(-14 * 3_600..=14 * 3_600),
        hex_feed_gen(),
    ));
    property(case_gen, |_cx, (seq, at, change, offset, feed)| {
        let row = FeedRow {
            seq,
            at,
            change: change.clone(),
        };
        let offsets = FixedOffset(offset);
        let json = change_json(&row, &feed, &offsets);

        assert_eq!(json["seq"], seq);
        assert_eq!(
            json["cursor"],
            Cursor {
                feed: feed.clone(),
                seq
            }
            .encode()
        );
        assert_eq!(json["at"], format_rfc3339_utc(at));
        assert_eq!(json["type"], change.kind.as_str());
        assert_eq!(json["account"], change.account);

        match &change.event {
            Some(event) => {
                assert_eq!(json["calendar"], event.key.calendar);
                assert_eq!(json["id"], event.key.id);
                let start = if event.all_day {
                    format_date(event.start)
                } else {
                    format_rfc3339_utc(event.start)
                };
                assert_eq!(json["start"], start);
                assert_eq!(json["event"], event_json(event, &offsets, true));
                assert!(json["event"].get("description").is_some());
            }
            None => {
                for field in ["calendar", "id", "start", "event"] {
                    assert!(
                        json.get(field).is_none(),
                        "{field} is present without an event: {json}"
                    );
                }
            }
        }
    })
    .failure_dir("none")
    .check();
}
