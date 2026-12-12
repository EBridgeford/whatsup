//! The durable change feed: the ordered record of what each sync changed.
//!
//! A consumer keeps the cursor it was handed and asks for what happened after it, so the
//! server holds no per-client state. Everything here is pure: turning a sync plan into the
//! changes it represents, replaying changes to get the state they describe, and validating a
//! cursor against the feed's bounds.

use std::collections::BTreeMap;

use crate::event::{Event, EventKey};
use crate::sync::SyncPlan;

/// What one feed row records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ChangeType {
    EventAdded,
    EventChanged,
    EventRemoved,
    AccountTrouble,
    AccountRecovered,
    AccountRemoved,
}

impl ChangeType {
    /// The wire name of this kind.
    pub fn as_str(self) -> &'static str {
        match self {
            ChangeType::EventAdded => "event.added",
            ChangeType::EventChanged => "event.changed",
            ChangeType::EventRemoved => "event.removed",
            ChangeType::AccountTrouble => "account.trouble",
            ChangeType::AccountRecovered => "account.recovered",
            ChangeType::AccountRemoved => "account.removed",
        }
    }

    /// The kind with wire name `s`, if there is one.
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "event.added" => Some(ChangeType::EventAdded),
            "event.changed" => Some(ChangeType::EventChanged),
            "event.removed" => Some(ChangeType::EventRemoved),
            "account.trouble" => Some(ChangeType::AccountTrouble),
            "account.recovered" => Some(ChangeType::AccountRecovered),
            "account.removed" => Some(ChangeType::AccountRemoved),
            _ => None,
        }
    }

    /// Every kind, in a stable order (used to validate the `types` filter).
    pub const ALL: [ChangeType; 6] = [
        ChangeType::EventAdded,
        ChangeType::EventChanged,
        ChangeType::EventRemoved,
        ChangeType::AccountTrouble,
        ChangeType::AccountRecovered,
        ChangeType::AccountRemoved,
    ];
}

/// One thing that happened, as consumers see it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeType,
    pub account: String,
    /// `event.added`/`event.changed`: the event as it is now; `event.removed`: its last known
    /// form; `account.*`: none.
    pub event: Option<Event>,
    /// The error sentence of a failing sync; empty otherwise.
    pub message: String,
}

/// One row of the feed: a change with the sequence number and instant it was recorded at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FeedRow {
    /// Strictly increasing from 1 within one database.
    pub seq: i64,
    pub at: i64,
    pub change: Change,
}

/// The changes that turn `stored` into the state `plan` describes.
///
/// One change per plan entry: a delete becomes `event.removed` carrying the stored event (a
/// delete of a key that is not stored yields nothing), an upsert of a stored key becomes
/// `event.changed` carrying the new event, an upsert of a new key becomes `event.added`.
/// Removals come first, then upserts, each group in key order. An empty plan yields no changes.
pub fn changes_for_plan(stored: &[Event], plan: &SyncPlan) -> Vec<Change> {
    let mut current: BTreeMap<&EventKey, &Event> = BTreeMap::new();
    for event in stored {
        current.insert(&event.key, event);
    }

    let mut changes = Vec::new();
    for key in &plan.delete {
        if let Some(event) = current.get(key) {
            changes.push(Change {
                kind: ChangeType::EventRemoved,
                account: key.account.clone(),
                event: Some((*event).clone()),
                message: String::new(),
            });
        }
    }
    for event in &plan.upsert {
        let kind = if current.contains_key(&event.key) {
            ChangeType::EventChanged
        } else {
            ChangeType::EventAdded
        };
        changes.push(Change {
            kind,
            account: event.key.account.clone(),
            event: Some(event.clone()),
            message: String::new(),
        });
    }
    changes
}

/// The change a sync outcome adds, if any.
///
/// A failing sync after a working or unknown one is `account.trouble`; a working sync after a
/// failing one is `account.recovered`; a repeated failure or a repeated success adds nothing.
pub fn account_change(
    previous_ok: Option<bool>,
    now_ok: bool,
    account: &str,
    message: &str,
) -> Option<Change> {
    let kind = match (previous_ok, now_ok) {
        (Some(false), true) => ChangeType::AccountRecovered,
        (Some(false), false) => return None,
        (_, false) => ChangeType::AccountTrouble,
        (_, true) => return None,
    };
    Some(Change {
        kind,
        account: account.to_owned(),
        event: None,
        message: message.to_owned(),
    })
}

/// Replays `changes` over `events` and returns the result sorted by key.
///
/// Added and changed events insert or replace by key, removed events delete by key, and
/// `account.removed` drops every event of that account. Account trouble and recovery change
/// nothing.
pub fn fold(events: &[Event], changes: &[Change]) -> Vec<Event> {
    let mut folded: BTreeMap<EventKey, Event> = BTreeMap::new();
    for event in events {
        folded.insert(event.key.clone(), event.clone());
    }
    for change in changes {
        match change.kind {
            ChangeType::EventAdded | ChangeType::EventChanged => {
                if let Some(event) = &change.event {
                    folded.insert(event.key.clone(), event.clone());
                }
            }
            ChangeType::EventRemoved => {
                if let Some(event) = &change.event {
                    folded.remove(&event.key);
                }
            }
            ChangeType::AccountRemoved => {
                folded.retain(|key, _event| key.account != change.account);
            }
            ChangeType::AccountTrouble | ChangeType::AccountRecovered => {}
        }
    }
    folded.into_values().collect()
}

/// A position in one database's feed: the client's cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cursor {
    /// The database's feed id: 16 lowercase hex characters.
    pub feed: String,
    /// The last sequence number the client has seen; 0 means "nothing yet".
    pub seq: i64,
}

impl Cursor {
    /// `"<feed>-<seq>"`.
    pub fn encode(&self) -> String {
        format!("{}-{}", self.feed, self.seq)
    }

    /// Reads `"<feed>-<seq>"`. Anything `encode` cannot produce is `None`.
    pub fn parse(s: &str) -> Option<Cursor> {
        let (feed, seq) = s.split_once('-')?;
        if feed.len() != 16
            || !feed
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return None;
        }
        if seq.is_empty() || !seq.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        if seq.len() > 1 && seq.starts_with('0') {
            return None;
        }
        Some(Cursor {
            feed: feed.to_owned(),
            seq: seq.parse::<i64>().ok()?,
        })
    }
}

/// Why a cursor cannot be read after.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CursorError {
    /// The string is not a cursor this feed could have issued.
    #[error("That cursor is not one whatsup issued.")]
    Unreadable,
    /// The cursor belongs to another database (the local cache was recreated).
    #[error(
        "That cursor is from a different whatsup database: the local cache was recreated since it was issued. Read the current state with list_events, then call list_changes without after to start a new cursor."
    )]
    OtherFeed,
    /// The cursor is newer than the feed.
    #[error(
        "That cursor is ahead of this feed, so it was not issued by it. Read the current state with list_events, then call list_changes without after."
    )]
    Ahead,
    /// The rows after the cursor were dropped by retention.
    #[error(
        "Changes after that cursor have been dropped by retention. Read the current state with list_events, then call list_changes without after."
    )]
    Expired,
}

/// The sequence number to read after.
///
/// No cursor means "from the oldest retained row", i.e. `last_dropped_seq`. A cursor must
/// parse, belong to `feed`, not be ahead of `newest_seq`, and not sit before rows that
/// retention already dropped.
pub fn check_cursor(
    after: Option<&str>,
    feed: &str,
    oldest_seq: Option<i64>,
    newest_seq: i64,
    last_dropped_seq: i64,
) -> Result<i64, CursorError> {
    let Some(after) = after else {
        return Ok(last_dropped_seq);
    };
    let cursor = Cursor::parse(after).ok_or(CursorError::Unreadable)?;
    if cursor.feed != feed {
        return Err(CursorError::OtherFeed);
    }
    if cursor.seq > newest_seq {
        return Err(CursorError::Ahead);
    }
    let dropped = cursor.seq < last_dropped_seq
        || oldest_seq.is_some_and(|oldest| cursor.seq.saturating_add(1) < oldest);
    if dropped {
        return Err(CursorError::Expired);
    }
    Ok(cursor.seq)
}

/// Feed rows older than this many seconds are dropped at sync time: 90 days.
pub const RETAIN_SECONDS: i64 = 90 * 86_400;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::event::{Response, Status};
    use crate::sync::{SyncPlan, apply};

    fn event(account: &str, calendar: &str, id: &str, start: i64) -> Event {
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
            end: start + 3_600,
            all_day: false,
            status: Status::Confirmed,
            response: Response::Accepted,
            busy: true,
            url: String::new(),
        }
    }

    #[test]
    fn change_types_round_trip() {
        assert_eq!(ChangeType::ALL.len(), 6);
        for kind in ChangeType::ALL {
            assert_eq!(ChangeType::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(ChangeType::parse("event.moved"), None);
        assert_eq!(ChangeType::parse(""), None);
    }

    #[test]
    fn a_plan_becomes_removals_then_upserts() {
        let old = event("a", "c", "old", 100);
        let kept = event("a", "c", "kept", 200);
        let mut changed = kept.clone();
        changed.title = "renamed".to_owned();
        let new = event("a", "c", "new", 300);
        let plan = SyncPlan {
            upsert: vec![changed.clone(), new.clone()],
            delete: vec![old.key.clone()],
        };
        let changes = changes_for_plan(&[old.clone(), kept.clone()], &plan);
        assert_eq!(
            changes,
            vec![
                Change {
                    kind: ChangeType::EventRemoved,
                    account: "a".to_owned(),
                    event: Some(old.clone()),
                    message: String::new(),
                },
                Change {
                    kind: ChangeType::EventChanged,
                    account: "a".to_owned(),
                    event: Some(changed.clone()),
                    message: String::new(),
                },
                Change {
                    kind: ChangeType::EventAdded,
                    account: "a".to_owned(),
                    event: Some(new.clone()),
                    message: String::new(),
                },
            ]
        );
        // Replaying the changes over the old state gives exactly what apply gives.
        assert_eq!(
            fold(&[old.clone(), kept.clone()], &changes),
            apply(&[old, kept], &plan)
        );
    }

    #[test]
    fn a_delete_of_an_unknown_key_yields_nothing() {
        let plan = SyncPlan {
            upsert: Vec::new(),
            delete: vec![event("a", "c", "ghost", 0).key],
        };
        assert!(changes_for_plan(&[], &plan).is_empty());
    }

    #[test]
    fn account_changes_only_on_transitions() {
        assert_eq!(
            account_change(None, false, "a", "boom").map(|c| c.kind),
            Some(ChangeType::AccountTrouble)
        );
        assert_eq!(
            account_change(Some(true), false, "a", "boom").map(|c| c.kind),
            Some(ChangeType::AccountTrouble)
        );
        assert!(account_change(Some(false), false, "a", "boom").is_none());
        assert_eq!(
            account_change(Some(false), true, "a", "").map(|c| c.kind),
            Some(ChangeType::AccountRecovered)
        );
        assert!(account_change(Some(true), true, "a", "").is_none());
        assert!(account_change(None, true, "a", "").is_none());
        let trouble = account_change(None, false, "a", "boom").unwrap();
        assert_eq!(trouble.account, "a");
        assert_eq!(trouble.message, "boom");
        assert_eq!(trouble.event, None);
    }

    #[test]
    fn fold_drops_a_removed_account() {
        let a = event("a", "c", "e1", 100);
        let b = event("b", "c", "e1", 100);
        let removal = Change {
            kind: ChangeType::AccountRemoved,
            account: "a".to_owned(),
            event: None,
            message: String::new(),
        };
        assert_eq!(fold(&[a, b.clone()], &[removal]), vec![b]);
    }

    #[test]
    fn cursors_round_trip_and_reject_foreign_shapes() {
        let cursor = Cursor {
            feed: "0123456789abcdef".to_owned(),
            seq: 42,
        };
        assert_eq!(cursor.encode(), "0123456789abcdef-42");
        assert_eq!(Cursor::parse("0123456789abcdef-42"), Some(cursor));
        assert_eq!(
            Cursor::parse("0123456789abcdef-0"),
            Some(Cursor {
                feed: "0123456789abcdef".to_owned(),
                seq: 0
            })
        );
        for bad in [
            "",
            "0123456789abcdef",
            "0123456789abcdef-",
            "0123456789abcdef--1",
            "0123456789abcdef-+1",
            "0123456789abcdef-007",
            "0123456789abcdef-1-2",
            "0123456789abcde-1",
            "0123456789abcdefg-1",
            "0123456789ABCDEF-1",
            " 0123456789abcdef-1",
            "0123456789abcdef-1 ",
            "0123456789abcdef-99999999999999999999999",
        ] {
            assert_eq!(Cursor::parse(bad), None, "{bad:?} should not parse");
        }
    }

    #[test]
    fn check_cursor_covers_every_refusal() {
        let feed = "0123456789abcdef";
        assert_eq!(check_cursor(None, feed, Some(3), 10, 2), Ok(2));
        assert_eq!(
            check_cursor(Some("fedcba9876543210-5"), feed, Some(3), 10, 2),
            Err(CursorError::OtherFeed)
        );
        assert_eq!(
            check_cursor(Some("0123456789abcdef-11"), feed, Some(3), 10, 2),
            Err(CursorError::Ahead)
        );
        assert_eq!(
            check_cursor(Some("0123456789abcdef-1"), feed, Some(3), 10, 2),
            Err(CursorError::Expired)
        );
        assert_eq!(
            check_cursor(Some("0123456789abcdef-5"), feed, Some(3), 10, 2),
            Ok(5)
        );
        assert_eq!(
            check_cursor(Some("garbage"), feed, Some(3), 10, 2),
            Err(CursorError::Unreadable)
        );
    }

    #[test]
    fn cursor_errors_say_what_to_do() {
        assert_eq!(
            CursorError::Unreadable.to_string(),
            "That cursor is not one whatsup issued."
        );
        assert_eq!(
            CursorError::OtherFeed.to_string(),
            "That cursor is from a different whatsup database: the local cache was recreated \
             since it was issued. Read the current state with list_events, then call list_changes \
             without after to start a new cursor."
        );
        assert_eq!(
            CursorError::Ahead.to_string(),
            "That cursor is ahead of this feed, so it was not issued by it. Read the current \
             state with list_events, then call list_changes without after."
        );
        assert_eq!(
            CursorError::Expired.to_string(),
            "Changes after that cursor have been dropped by retention. Read the current state \
             with list_events, then call list_changes without after."
        );
        assert_eq!(RETAIN_SECONDS, 7_776_000);
    }
}
