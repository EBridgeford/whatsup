//! Row shapes and conversions between SQLite and the core types.

use rusqlite::Row;
use whatsup_core::event::{Event, EventKey, Response, Status};
use whatsup_core::feed::{Change, ChangeType, FeedRow};

use crate::{Access, Account, AccountKind, Error};

/// The select list every event query uses, in the column order [`raw_event`] expects.
pub(crate) const EVENT_COLUMNS: &str = "account, calendar, id, uid, title, location, \
     description, start, \"end\", all_day, status, response, busy, url";

/// The statement that inserts or replaces one [`Event`].
pub(crate) const UPSERT_EVENT: &str = "INSERT OR REPLACE INTO events(\
     account, calendar, id, uid, title, location, description, start, \"end\", \
     all_day, status, response, busy, url) \
     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)";

/// The select list every feed query uses, in the column order [`raw_change`] expects.
pub(crate) const CHANGE_COLUMNS: &str = "seq, at, type, account, event_json, message";

/// An event row before the enum columns are parsed.
pub(crate) struct RawEvent {
    account: String,
    calendar: String,
    id: String,
    uid: String,
    title: String,
    location: String,
    description: String,
    start: i64,
    end: i64,
    all_day: i64,
    status: String,
    response: String,
    busy: i64,
    url: String,
}

/// Read an event row in [`EVENT_COLUMNS`] order.
pub(crate) fn raw_event(row: &Row<'_>) -> rusqlite::Result<RawEvent> {
    Ok(RawEvent {
        account: row.get(0)?,
        calendar: row.get(1)?,
        id: row.get(2)?,
        uid: row.get(3)?,
        title: row.get(4)?,
        location: row.get(5)?,
        description: row.get(6)?,
        start: row.get(7)?,
        end: row.get(8)?,
        all_day: row.get(9)?,
        status: row.get(10)?,
        response: row.get(11)?,
        busy: row.get(12)?,
        url: row.get(13)?,
    })
}

impl RawEvent {
    /// Turn the row into an [`Event`], rejecting text this build cannot interpret.
    pub(crate) fn into_event(self) -> Result<Event, Error> {
        let status = Status::parse(&self.status)
            .ok_or_else(|| Error::Invalid(format!("unknown event status {:?}", self.status)))?;
        let response = Response::parse(&self.response)
            .ok_or_else(|| Error::Invalid(format!("unknown event response {:?}", self.response)))?;
        Ok(Event {
            key: EventKey {
                account: self.account,
                calendar: self.calendar,
                id: self.id,
            },
            uid: self.uid,
            title: self.title,
            location: self.location,
            description: self.description,
            start: self.start,
            end: self.end,
            all_day: self.all_day != 0,
            status,
            response,
            busy: self.busy != 0,
            url: self.url,
        })
    }
}

/// A feed row before the type column and the JSON payload are parsed.
pub(crate) struct RawChange {
    seq: i64,
    at: i64,
    kind: String,
    account: String,
    event_json: Option<String>,
    message: String,
}

/// Read a feed row in [`CHANGE_COLUMNS`] order.
pub(crate) fn raw_change(row: &Row<'_>) -> rusqlite::Result<RawChange> {
    Ok(RawChange {
        seq: row.get(0)?,
        at: row.get(1)?,
        kind: row.get(2)?,
        account: row.get(3)?,
        event_json: row.get(4)?,
        message: row.get(5)?,
    })
}

impl RawChange {
    /// Turn the row into a [`FeedRow`], rejecting text this build cannot interpret.
    ///
    /// Event changes carry the event and account changes do not; a row that disagrees with its
    /// own type is reported instead of being served.
    pub(crate) fn into_feed_row(self) -> Result<FeedRow, Error> {
        let kind = ChangeType::parse(&self.kind)
            .ok_or_else(|| Error::Invalid(format!("unknown change type {:?}", self.kind)))?;
        let event = match self.event_json {
            Some(json) => Some(serde_json::from_str::<Event>(&json).map_err(|err| {
                Error::Invalid(format!("a recorded event could not be read: {err}"))
            })?),
            None => None,
        };
        let carries_event = matches!(
            kind,
            ChangeType::EventAdded | ChangeType::EventChanged | ChangeType::EventRemoved
        );
        if carries_event != event.is_some() {
            return Err(Error::Invalid(format!(
                "a {kind:?} change is recorded with the wrong event payload"
            )));
        }
        Ok(FeedRow {
            seq: self.seq,
            at: self.at,
            change: Change {
                kind,
                account: self.account,
                event,
                message: self.message,
            },
        })
    }
}

/// An account row before the enum columns are parsed.
pub(crate) struct RawAccount {
    name: String,
    kind: String,
    url: String,
    username: String,
    access: String,
}

/// Read an account row in `(name, kind, url, username, access)` order.
pub(crate) fn raw_account(row: &Row<'_>) -> rusqlite::Result<RawAccount> {
    Ok(RawAccount {
        name: row.get(0)?,
        kind: row.get(1)?,
        url: row.get(2)?,
        username: row.get(3)?,
        access: row.get(4)?,
    })
}

impl RawAccount {
    /// Turn the row into an [`Account`], rejecting unknown protocol kinds and access values.
    pub(crate) fn into_account(self) -> Result<Account, Error> {
        let kind = AccountKind::parse(&self.kind)
            .ok_or_else(|| Error::Invalid(format!("unknown account kind {:?}", self.kind)))?;
        let access = Access::parse(&self.access)
            .ok_or_else(|| Error::Invalid(format!("unknown account access {:?}", self.access)))?;
        Ok(Account {
            name: self.name,
            kind,
            url: self.url,
            username: self.username,
            access,
        })
    }
}
