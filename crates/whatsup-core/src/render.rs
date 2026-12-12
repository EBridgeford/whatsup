//! Rendering events and feed changes for JSON consumers and for one-line text output.

use serde_json::{Value, json};

use crate::event::Event;
use crate::feed::{Cursor, FeedRow};
use crate::time::{self, Offsets};

/// The local start and end of `e`: `"YYYY-MM-DD HH:MM"` for timed events and the
/// floating date `"YYYY-MM-DD"` for all-day ones.
fn local_span(e: &Event, offsets: &dyn Offsets) -> (String, String) {
    if e.all_day {
        (time::format_date(e.start), time::format_date(e.end))
    } else {
        (
            time::format_local(e.start, offsets),
            time::format_local(e.end, offsets),
        )
    }
}

/// One event as the MCP tools and the CLI's JSON output present it.
///
/// Keys: account, calendar, id, uid, title, location, start, end, start_local,
/// end_local, all_day, status, response, busy, url and, when `with_description`,
/// description. `start`/`end` are RFC 3339 UTC instants, or `YYYY-MM-DD` dates for
/// all-day events (the end date is exclusive); `start_local`/`end_local` are local
/// timestamps for timed events and the same dates for all-day ones.
pub fn event_json(e: &Event, offsets: &dyn Offsets, with_description: bool) -> Value {
    let (start_local, end_local) = local_span(e, offsets);
    let (start, end) = if e.all_day {
        (time::format_date(e.start), time::format_date(e.end))
    } else {
        (
            time::format_rfc3339_utc(e.start),
            time::format_rfc3339_utc(e.end),
        )
    };
    let mut value = json!({
        "account": e.key.account,
        "calendar": e.key.calendar,
        "id": e.key.id,
        "uid": e.uid,
        "title": e.title,
        "location": e.location,
        "start": start,
        "end": end,
        "start_local": start_local,
        "end_local": end_local,
        "all_day": e.all_day,
        "status": e.status.as_str(),
        "response": e.response.as_str(),
        "busy": e.busy,
        "url": e.url,
    });
    if with_description && let Value::Object(object) = &mut value {
        object.insert("description".to_owned(), Value::from(e.description.clone()));
    }
    value
}

/// The `start` form used by [`event_json`]: an RFC 3339 UTC instant, or `YYYY-MM-DD` for an
/// all-day event.
fn start_text(e: &Event) -> String {
    if e.all_day {
        time::format_date(e.start)
    } else {
        time::format_rfc3339_utc(e.start)
    }
}

/// One feed row as the `list_changes` tool presents it.
///
/// Keys: seq, cursor (the row's own position, so a client can store it), at (RFC 3339 UTC),
/// type, account and, when the change carries an event, calendar, id, start and event (the
/// event with its description). `message` is present when the change has a sentence with it,
/// i.e. the error of a failing sync.
pub fn change_json(row: &FeedRow, feed: &str, offsets: &dyn Offsets) -> Value {
    let change = &row.change;
    let cursor = Cursor {
        feed: feed.to_owned(),
        seq: row.seq,
    };
    let mut value = json!({
        "seq": row.seq,
        "cursor": cursor.encode(),
        "at": time::format_rfc3339_utc(row.at),
        "type": change.kind.as_str(),
        "account": change.account,
    });
    if let Value::Object(object) = &mut value {
        if let Some(event) = &change.event {
            object.insert(
                "calendar".to_owned(),
                Value::from(event.key.calendar.clone()),
            );
            object.insert("id".to_owned(), Value::from(event.key.id.clone()));
            object.insert("start".to_owned(), Value::from(start_text(event)));
            object.insert("event".to_owned(), event_json(event, offsets, true));
        }
        if !change.message.is_empty() {
            object.insert("message".to_owned(), Value::from(change.message.clone()));
        }
    }
    value
}

/// Tabs, carriage returns and line feeds in a field become spaces, so one event is
/// always exactly one line.
fn one_field(text: &str) -> String {
    text.chars()
        .map(|c| {
            if matches!(c, '\t' | '\n' | '\r') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

/// `"start_local\tend_local\ttitle\tlocation\taccount\tcalendar\tid"`: one tab
/// separated line, with control characters in the fields flattened to spaces and an
/// empty title shown as `"(no title)"`.
pub fn event_line(e: &Event, offsets: &dyn Offsets) -> String {
    let (start_local, end_local) = local_span(e, offsets);
    let title = if e.title.is_empty() {
        "(no title)".to_owned()
    } else {
        e.title.clone()
    };
    [
        start_local,
        end_local,
        title,
        e.location.clone(),
        e.key.account.clone(),
        e.key.calendar.clone(),
        e.key.id.clone(),
    ]
    .iter()
    .map(|field| one_field(field))
    .collect::<Vec<String>>()
    .join("\t")
}
