//! Which events deserve a reminder, and what the reminder says.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::event::{Event, EventKey, NotifiedKey, Response, Status};
use crate::time::{Offsets, civil_from_epoch, format_local, local_midnight};

/// How eagerly to remind. Lead and grace are seconds; `all_day_hour` is the local hour from
/// which an all-day event starts being announced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RemindPolicy {
    pub lead: i64,
    pub grace: i64,
    pub all_day_hour: u8,
}

impl Default for RemindPolicy {
    fn default() -> Self {
        Self {
            lead: 75 * 60,
            grace: 10 * 60,
            all_day_hour: 8,
        }
    }
}

/// The events worth a reminder at `now`, sorted by `(start, key)` and duplicate free.
///
/// A timed event is due when `now - grace <= start <= now + lead`. An all-day event is due
/// when its local day contains `now` and the local hour of `now` is at least
/// `all_day_hour`. Cancelled and declined events are never due, and neither is an event whose
/// [`NotifiedKey`] is already in `notified`.
pub fn due(
    events: &[Event],
    notified: &BTreeSet<NotifiedKey>,
    now: i64,
    policy: &RemindPolicy,
    offsets: &dyn Offsets,
) -> Vec<Event> {
    let mut selected: Vec<&Event> = events
        .iter()
        .filter(|event| is_due(event, notified, now, policy, offsets))
        .collect();
    selected.sort_by(|a, b| (a.start, &a.key).cmp(&(b.start, &b.key)));

    let mut seen: BTreeSet<&EventKey> = BTreeSet::new();
    let mut out = Vec::new();
    for event in selected {
        if seen.insert(&event.key) {
            out.push(event.clone());
        }
    }
    out
}

fn is_due(
    event: &Event,
    notified: &BTreeSet<NotifiedKey>,
    now: i64,
    policy: &RemindPolicy,
    offsets: &dyn Offsets,
) -> bool {
    if event.status == Status::Cancelled || event.response == Response::Declined {
        return false;
    }
    let identity = NotifiedKey {
        key: event.key.clone(),
        start: event.start,
    };
    if notified.contains(&identity) {
        return false;
    }
    if event.all_day {
        let from = local_midnight(event.start, offsets);
        let to = local_midnight(event.end, offsets);
        if now < from || now >= to {
            return false;
        }
        local_hour(now, offsets) >= policy.all_day_hour
    } else {
        event.start >= now.saturating_sub(policy.grace)
            && event.start <= now.saturating_add(policy.lead)
    }
}

/// The local hour of `now` in the given offset.
fn local_hour(now: i64, offsets: &dyn Offsets) -> u8 {
    let local = now.saturating_add(i64::from(offsets.offset_at(now)));
    civil_from_epoch(local).hour
}

/// Dedup identities for `events`, sorted and duplicate free.
pub fn keys(events: &[Event]) -> Vec<NotifiedKey> {
    let mut out: BTreeSet<NotifiedKey> = BTreeSet::new();
    for event in events {
        out.insert(NotifiedKey {
            key: event.key.clone(),
            start: event.start,
        });
    }
    out.into_iter().collect()
}

/// A reminder to show the user. Plain text, deterministic, no model involved.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notification {
    pub title: String,
    pub body: String,
}

/// How many events a multi-event reminder lists before summarising the rest.
const MAX_LINES: usize = 8;

/// What an empty title renders as.
const NO_TITLE: &str = "(no title)";

/// The reminder for a due list, or `None` when nothing is due.
///
/// One event: `"<title> at HH:MM"` (or `"<title> today"` for an all-day event) with the
/// location as body. Several: `"<N> events coming up"` and one `"HH:MM  <title>"` line each
/// (all-day: `"today  <title>"`), at most [`MAX_LINES`] lines plus `"… and <k> more"`.
pub fn compose(due: &[Event], _now: i64, offsets: &dyn Offsets) -> Option<Notification> {
    if let [event] = due {
        let when = if event.all_day {
            "today".to_owned()
        } else {
            clock(event.start, offsets)
        };
        let title = if event.all_day {
            format!("{} {when}", inline(&event.title))
        } else {
            format!("{} at {when}", inline(&event.title))
        };
        return Some(Notification {
            title,
            body: block(&event.location),
        });
    }
    if due.is_empty() {
        return None;
    }

    let mut lines: Vec<String> = Vec::new();
    for event in due.iter().take(MAX_LINES) {
        let when = if event.all_day {
            "today".to_owned()
        } else {
            clock(event.start, offsets)
        };
        lines.push(format!("{when}  {}", inline(&event.title)));
    }
    if let Some(extra) = due.len().checked_sub(MAX_LINES)
        && extra > 0
    {
        lines.push(format!("… and {extra} more"));
    }
    Some(Notification {
        title: format!("{} events coming up", due.len()),
        body: lines.join("\n"),
    })
}

/// The `"HH:MM"` part of the local rendering of an instant.
fn clock(epoch: i64, offsets: &dyn Offsets) -> String {
    let text = format_local(epoch, offsets);
    text.rsplit_once(' ')
        .map_or(text.as_str(), |(_, clock)| clock)
        .to_owned()
}

/// A single-line field: control characters (newlines included) are dropped, and an empty
/// result becomes [`NO_TITLE`].
fn inline(text: &str) -> String {
    let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
    if cleaned.is_empty() {
        NO_TITLE.to_owned()
    } else {
        cleaned
    }
}

/// A multi-line body field: newlines survive, every other control character is dropped.
fn block(text: &str) -> String {
    text.chars()
        .filter(|c| *c == '\n' || !c.is_control())
        .collect()
}
