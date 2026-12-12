//! The calendar domain: events, calendars and time windows.

use serde::{Deserialize, Serialize};

/// The identity of an event inside one account and calendar.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct EventKey {
    pub account: String,
    pub calendar: String,
    pub id: String,
}

/// Whether an event is confirmed, tentative or cancelled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Confirmed,
    Tentative,
    Cancelled,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Status::Confirmed => "confirmed",
            Status::Tentative => "tentative",
            Status::Cancelled => "cancelled",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "confirmed" => Some(Status::Confirmed),
            "tentative" => Some(Status::Tentative),
            "cancelled" => Some(Status::Cancelled),
            _ => None,
        }
    }
}

/// The account owner's own RSVP to an event.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    None,
    NeedsAction,
    Accepted,
    Tentative,
    Declined,
}

impl Response {
    pub fn as_str(self) -> &'static str {
        match self {
            Response::None => "none",
            Response::NeedsAction => "needs_action",
            Response::Accepted => "accepted",
            Response::Tentative => "tentative",
            Response::Declined => "declined",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "none" => Some(Response::None),
            "needs_action" => Some(Response::NeedsAction),
            "accepted" => Some(Response::Accepted),
            "tentative" => Some(Response::Tentative),
            "declined" => Some(Response::Declined),
            _ => None,
        }
    }
}

/// One calendar event. `start`/`end` are epoch seconds UTC, `end` exclusive.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Event {
    pub key: EventKey,
    /// iCalUID / UID, "" if unknown.
    pub uid: String,
    /// "" if none (render as "(no title)").
    pub title: String,
    pub location: String,
    pub description: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
    pub status: Status,
    pub response: Response,
    /// false when the event is "transparent"/free.
    pub busy: bool,
    /// htmlLink or "".
    pub url: String,
}

/// A calendar collection inside an account.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Calendar {
    pub id: String,
    pub name: String,
}

/// The half-open epoch-second window `[start, end)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start: i64,
    pub end: i64,
}

impl Window {
    /// Whether `e` intersects the window. A zero-length event counts when its start falls
    /// in the window.
    pub fn overlaps(&self, e: &Event) -> bool {
        if e.end > e.start {
            e.end > self.start && e.start < self.end
        } else {
            e.start >= self.start && e.start < self.end
        }
    }
}

/// Everything one protocol run produced.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Fetched {
    /// Every calendar the server listed, whether or not its events could be fetched.
    pub calendars: Vec<Calendar>,
    /// Ids of listed calendars whose event fetch was partial or failed (a 403/404 on the
    /// calendar's events, or a CalDAV propstat such as Cyrus's 422 "too many instances").
    /// Nothing is ever deleted from an incomplete calendar.
    pub incomplete: Vec<String>,
    pub events: Vec<Event>,
    pub warnings: Vec<String>,
}

/// What a caller asks to have created upstream: the fields of an [Event] a person chooses.
///
/// The time model is the one [Event] uses: epoch seconds UTC, and for an all-day event
/// `start`/`end` are the UTC midnights of the start date and of the exclusive end date.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NewEvent {
    pub calendar: String,
    pub title: String,
    pub location: String,
    pub description: String,
    pub start: i64,
    pub end: i64,
    pub all_day: bool,
}
#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn event(start: i64, end: i64) -> Event {
        Event {
            key: EventKey {
                account: "a".to_owned(),
                calendar: "c".to_owned(),
                id: "i".to_owned(),
            },
            uid: "i".to_owned(),
            title: "t".to_owned(),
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

    #[test]
    fn status_and_response_round_trip() {
        for s in [Status::Confirmed, Status::Tentative, Status::Cancelled] {
            assert_eq!(Status::parse(s.as_str()), Some(s));
        }
        assert_eq!(Status::parse("maybe"), None);
        for r in [
            Response::None,
            Response::NeedsAction,
            Response::Accepted,
            Response::Tentative,
            Response::Declined,
        ] {
            assert_eq!(Response::parse(r.as_str()), Some(r));
        }
        assert_eq!(Response::parse("no"), None);
    }

    #[test]
    fn windows_overlap_half_open() {
        let w = Window {
            start: 100,
            end: 200,
        };
        assert!(w.overlaps(&event(150, 160)));
        assert!(w.overlaps(&event(50, 101)));
        assert!(!w.overlaps(&event(50, 100)));
        assert!(!w.overlaps(&event(200, 210)));
        // Zero-length events count at their start only.
        assert!(w.overlaps(&event(100, 100)));
        assert!(w.overlaps(&event(199, 199)));
        assert!(!w.overlaps(&event(200, 200)));
    }
}
