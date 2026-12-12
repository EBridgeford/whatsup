//! Row shapes and conversions between SQLite and the core types.

use rusqlite::Row;
use whatsup_core::event::{Event, EventKey, Response, Status};

use crate::{Account, AccountKind, Error};

/// The select list every event query uses, in the column order [`raw_event`] expects.
pub(crate) const EVENT_COLUMNS: &str = "account, calendar, id, uid, title, location, \
     description, start, \"end\", all_day, status, response, busy, url";

/// The statement that inserts or replaces one [`Event`].
pub(crate) const UPSERT_EVENT: &str = "INSERT OR REPLACE INTO events(\
     account, calendar, id, uid, title, location, description, start, \"end\", \
     all_day, status, response, busy, url) \
     VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)";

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

/// An account row before the kind column is parsed.
pub(crate) struct RawAccount {
    name: String,
    kind: String,
    url: String,
    username: String,
}

/// Read an account row in `(name, kind, url, username)` order.
pub(crate) fn raw_account(row: &Row<'_>) -> rusqlite::Result<RawAccount> {
    Ok(RawAccount {
        name: row.get(0)?,
        kind: row.get(1)?,
        url: row.get(2)?,
        username: row.get(3)?,
    })
}

impl RawAccount {
    /// Turn the row into an [`Account`], rejecting unknown protocol kinds.
    pub(crate) fn into_account(self) -> Result<Account, Error> {
        let kind = AccountKind::parse(&self.kind)
            .ok_or_else(|| Error::Invalid(format!("unknown account kind {:?}", self.kind)))?;
        Ok(Account {
            name: self.name,
            kind,
            url: self.url,
            username: self.username,
        })
    }
}
