//! Paging by *start time*, so consecutive calls cover consecutive, non-overlapping ranges.
//!
//! An offset window (overlap semantics) is the right tool for "what is in my week". Paging
//! forward from a start instant is the right tool for "show me what is coming up next", because
//! it can never repeat or skip an event: each page hands back the instant to continue after.
//! Everything here is pure and clock-free.

use crate::event::{Event, Status};
use crate::time::{self, Offsets};

/// The instant `e` starts at for paging: its start for timed events, local midnight for
/// all-day ones.
pub fn start_instant(e: &Event, offsets: &dyn Offsets) -> i64 {
    if e.all_day {
        time::local_midnight(e.start, offsets)
    } else {
        e.start
    }
}

/// One page of events starting after `after`, plus where to continue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartPage {
    /// The selected events, sorted by (start instant, key).
    pub events: Vec<Event>,
    /// Pass this back as `after` to continue: the last included start instant when the page
    /// was cut, else `until`.
    pub next_after: i64,
    /// Whether more events start at or before `until`.
    pub truncated: bool,
}

/// The events whose start instant lies in `(after, until]`, in paging order.
///
/// Cancelled events are left out. At most `limit` events are returned (a `limit` of 0 is
/// treated as 1), but a page never splits events that share its last start instant: all of them
/// are included, so the next page, which starts after that instant, cannot repeat or skip any.
/// When the page is cut, `next_after` is that shared instant and `truncated` is true;
/// otherwise `next_after` is `until` and `truncated` is false.
pub fn starting(
    events: &[Event],
    after: i64,
    until: i64,
    limit: usize,
    offsets: &dyn Offsets,
) -> StartPage {
    let limit = limit.max(1);
    let mut selected: Vec<(i64, Event)> = events
        .iter()
        .filter(|event| event.status != Status::Cancelled)
        .map(|event| (start_instant(event, offsets), event.clone()))
        .filter(|(start, _event)| after < *start && *start <= until)
        .collect();
    selected
        .sort_by(|(a_start, a), (b_start, b)| a_start.cmp(b_start).then_with(|| a.key.cmp(&b.key)));

    if selected.len() <= limit {
        return StartPage {
            events: selected.into_iter().map(|(_, event)| event).collect(),
            next_after: until,
            truncated: false,
        };
    }

    let boundary = selected[limit - 1].0;
    let mut page = Vec::new();
    for (start, event) in selected {
        if start > boundary {
            break;
        }
        page.push(event);
    }
    StartPage {
        events: page,
        next_after: boundary,
        truncated: true,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::event::{Event, EventKey, Response};
    use crate::time::{FixedOffset, days_from_civil};

    const DAY: i64 = 86_400;

    fn at(year: i32, month: u8, day: u8) -> i64 {
        days_from_civil(year, month, day) * DAY
    }

    fn timed(id: &str, start: i64) -> Event {
        Event {
            key: EventKey {
                account: "a".to_owned(),
                calendar: "c".to_owned(),
                id: id.to_owned(),
            },
            uid: id.to_owned(),
            title: id.to_owned(),
            location: String::new(),
            description: String::new(),
            start,
            end: start + 3_600,
            all_day: false,
            status: Status::Confirmed,
            response: Response::Accepted,
            busy: true,
            url: String::new(),
        }
    }

    fn all_day(id: &str, date: i64) -> Event {
        let mut event = timed(id, date);
        event.end = date + DAY;
        event.all_day = true;
        event
    }

    #[test]
    fn pages_are_start_ordered_and_never_split_a_start() {
        let events = vec![
            timed("b", 300),
            timed("a", 100),
            timed("c", 300),
            timed("d", 400),
        ];
        let offsets = FixedOffset(0);
        let first = starting(&events, 0, 1_000, 2, &offsets);
        assert_eq!(
            first
                .events
                .iter()
                .map(|e| e.key.id.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "b", "c"],
            "the page is extended past its limit to keep 300 together"
        );
        assert_eq!(first.next_after, 300);
        assert!(first.truncated);
        let second = starting(&events, first.next_after, 1_000, 2, &offsets);
        assert_eq!(second.events, vec![timed("d", 400)]);
        assert_eq!(second.next_after, 1_000);
        assert!(!second.truncated);
    }

    #[test]
    fn the_range_is_half_open_on_the_left_and_closed_on_the_right() {
        let events = vec![timed("a", 100), timed("b", 200)];
        let page = starting(&events, 100, 200, 10, &FixedOffset(0));
        assert_eq!(page.events, vec![timed("b", 200)]);
        assert!(
            starting(&events, 200, 200, 10, &FixedOffset(0))
                .events
                .is_empty()
        );
        assert_eq!(
            starting(&events, 0, 200, 10, &FixedOffset(0)).events.len(),
            2
        );
    }

    #[test]
    fn cancelled_events_and_empty_pages() {
        let mut cancelled = timed("x", 150);
        cancelled.status = Status::Cancelled;
        let page = starting(&[cancelled], 0, 1_000, 10, &FixedOffset(0));
        assert!(page.events.is_empty());
        assert!(!page.truncated);
        assert_eq!(page.next_after, 1_000);
        assert!(
            starting(&[], 0, 1_000, 0, &FixedOffset(0))
                .events
                .is_empty()
        );
    }

    #[test]
    fn all_day_events_start_at_local_midnight() {
        let date = at(2026, 12, 24);
        let offsets = FixedOffset(-6 * 3_600);
        let page = starting(&[all_day("x", date)], 0, at(2027, 1, 1), 10, &offsets);
        assert_eq!(page.events.len(), 1);
        assert_eq!(page.events[0].start, date);
        assert_eq!(start_instant(&page.events[0], &offsets), date + 6 * 3_600);
        // A window ending before local midnight misses it.
        let page = starting(&[all_day("x", date)], 0, date + 6 * 3_600 - 1, 10, &offsets);
        assert!(page.events.is_empty());
    }

    #[test]
    fn a_zero_limit_still_makes_progress() {
        let events = vec![timed("a", 100), timed("b", 200)];
        let page = starting(&events, 0, 1_000, 0, &FixedOffset(0));
        assert_eq!(page.events, vec![timed("a", 100)]);
        assert_eq!(page.next_after, 100);
        assert!(page.truncated);
    }
}
