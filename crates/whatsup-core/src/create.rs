//! Creating one event upstream: pure request builders and answer parsers, as sans-IO machines.
//!
//! Nothing here touches the network or a clock: [`GoogleCreate`] and [`CaldavCreate`] emit one
//! request each, and read the answer to it, so the shell can perform the write and report the
//! result. The event id is derived from the event's identity fields, which makes creating the
//! same event twice harmless: the second write is refused upstream and reported as existing.

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::caldav::{basic_auth, off_origin_sentence, resolve_href, same_origin};
use crate::event::{Event, EventKey, NewEvent, Response, Status};
use crate::google::{self, GoogleEndpoints};
use crate::http::{
    HttpRequest, HttpResponse, Machine, SourceError, Step, percent_encode, without_query,
};
use crate::ical::escape_text;
use crate::time::{format_date, format_ical_utc, format_rfc3339_utc};

/// One whole day in seconds: an all-day event starts and ends on multiples of it.
const DAY: i64 = 86_400;

/// The most octets of content on one iCalendar line, excluding the CRLF.
const LINE_OCTETS: usize = 75;

/// Checks that `new` describes an event that can be created.
///
/// The event has to name a calendar and a title, and its times have to be consistent: a timed
/// event may be zero-length but may not end before it starts, and an all-day event has to
/// start and end at UTC midnight with a positive length.
pub fn check(new: &NewEvent) -> Result<(), String> {
    if new.calendar.is_empty() {
        return Err("a calendar is required".to_owned());
    }
    if new.title.trim().is_empty() {
        return Err("a title is required".to_owned());
    }
    if new.all_day {
        if new.start.rem_euclid(DAY) != 0 || new.end.rem_euclid(DAY) != 0 {
            return Err("an all-day event must start and end at UTC midnight".to_owned());
        }
        if new.end <= new.start {
            return Err("an all-day event must end after it starts".to_owned());
        }
    } else if new.end < new.start {
        return Err("the event ends before it starts".to_owned());
    }
    Ok(())
}

/// The event's id: the SHA-256 of its calendar, title, start, end and all-day flag.
///
/// Location and description are left out, so editing where an event happens or what it is
/// about does not change its identity. The 64 lowercase hex characters are valid both as a
/// Google event id and as an iCalendar UID.
pub fn event_id(new: &NewEvent) -> String {
    let flag = if new.all_day { "1" } else { "0" };
    let mut hasher = Sha256::new();
    hasher.update(new.calendar.as_bytes());
    hasher.update([0u8]);
    hasher.update(new.title.as_bytes());
    hasher.update([0u8]);
    hasher.update(new.start.to_string().as_bytes());
    hasher.update([0u8]);
    hasher.update(new.end.to_string().as_bytes());
    hasher.update([0u8]);
    hasher.update(flag.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// The event a create described, as whatsup's own event shape.
pub fn as_event(account: &str, new: &NewEvent, uid: &str) -> Event {
    Event {
        key: EventKey {
            account: account.to_owned(),
            calendar: new.calendar.clone(),
            id: event_id(new),
        },
        uid: uid.to_owned(),
        title: new.title.clone(),
        location: new.location.clone(),
        description: new.description.clone(),
        start: new.start,
        end: new.end,
        all_day: new.all_day,
        status: Status::Confirmed,
        response: Response::None,
        busy: true,
        url: String::new(),
    }
}

/// What one create did upstream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Created {
    /// The server now holds the event, as it answered it.
    Created(Event),
    /// The server already held an event with this id, so nothing was written.
    Exists { id: String },
}

/// The JSON body of a Google `events.insert`: one event, no attendees, no recurrence.
pub fn google_body(new: &NewEvent) -> Vec<u8> {
    let mut body = Map::new();
    body.insert("id".to_owned(), Value::String(event_id(new)));
    body.insert("summary".to_owned(), Value::String(new.title.clone()));
    if !new.location.is_empty() {
        body.insert("location".to_owned(), Value::String(new.location.clone()));
    }
    if !new.description.is_empty() {
        body.insert(
            "description".to_owned(),
            Value::String(new.description.clone()),
        );
    }
    let (start, end) = if new.all_day {
        (
            json!({"date": format_date(new.start)}),
            json!({"date": format_date(new.end)}),
        )
    } else {
        (
            json!({"dateTime": format_rfc3339_utc(new.start)}),
            json!({"dateTime": format_rfc3339_utc(new.end)}),
        )
    };
    body.insert("start".to_owned(), start);
    body.insert("end".to_owned(), end);
    body.insert(
        "extendedProperties".to_owned(),
        json!({"private": {"whatsup": "created"}}),
    );
    serde_json::to_vec(&Value::Object(body)).unwrap_or_default()
}

/// The Google create machine: one `events.insert`, then the answer it got.
pub struct GoogleCreate {
    ep: GoogleEndpoints,
    account: String,
    access_token: String,
    new: NewEvent,
    sent: bool,
}

impl GoogleCreate {
    pub fn new(ep: GoogleEndpoints, account: &str, access_token: &str, new: NewEvent) -> Self {
        Self {
            ep,
            account: account.to_owned(),
            access_token: access_token.to_owned(),
            new,
            sent: false,
        }
    }

    fn url(&self) -> String {
        format!(
            "{}/calendars/{}/events?sendUpdates=none",
            self.ep.api,
            percent_encode(&self.new.calendar)
        )
    }

    fn answer(&self, response: HttpResponse) -> Result<Created, SourceError> {
        let full = self.url();
        let url = without_query(&full);
        match response.status {
            401 => Err(SourceError::Auth(format!(
                "Google rejected the access token (401 on {url})"
            ))),
            403 => Err(SourceError::Refused(
                "Google refused the create (403): this account's sign-in does not cover writing, or you may not write to this calendar."
                    .to_owned(),
            )),
            404 => Err(SourceError::Refused(
                "Google has no calendar with that id for this account.".to_owned(),
            )),
            409 => Ok(Created::Exists {
                id: event_id(&self.new),
            }),
            status if (200..300).contains(&status) => {
                match google::parse_event(&self.account, &self.new.calendar, &response.body)? {
                    Some(event) => Ok(Created::Created(event)),
                    None => Err(SourceError::Malformed(
                        "Google's answer to the create held no event".to_owned(),
                    )),
                }
            }
            status => Err(SourceError::Http {
                status,
                url: url.to_owned(),
            }),
        }
    }
}

impl Machine for GoogleCreate {
    type Output = Created;

    fn step(&mut self, input: Option<HttpResponse>) -> Step<Created> {
        match (input, self.sent) {
            (None, false) => {
                self.sent = true;
                Step::Send(HttpRequest {
                    method: "POST".to_owned(),
                    url: self.url(),
                    headers: vec![
                        (
                            "Authorization".to_owned(),
                            format!("Bearer {}", self.access_token),
                        ),
                        ("Content-Type".to_owned(), "application/json".to_owned()),
                    ],
                    body: google_body(&self.new),
                })
            }
            (None, true) => Step::Done(Err(SourceError::Malformed(
                "Google create was restarted in the middle of a request".to_owned(),
            ))),
            (Some(response), true) => Step::Done(self.answer(response)),
            (Some(_), false) => Step::Done(Err(SourceError::Malformed(
                "Google create got an answer it never asked for".to_owned(),
            ))),
        }
    }
}

/// The `ics` date value of a UTC-midnight epoch: `YYYYMMDD`.
fn date_value(epoch: i64) -> String {
    format_date(epoch).replace('-', "")
}

/// Folds one iCalendar content line to at most [`LINE_OCTETS`] octets per output line.
///
/// Continuation lines start with one space, which counts toward their own 75-octet budget.
/// A multi-byte UTF-8 sequence is never split between lines.
fn fold(line: &str) -> String {
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(bytes.len() + 8);
    let mut start = 0usize;
    let mut first = true;
    loop {
        let budget = if first { LINE_OCTETS } else { LINE_OCTETS - 1 };
        let mut end = (start + budget).min(bytes.len());
        while !line.is_char_boundary(end) {
            end -= 1;
        }
        if !first {
            out.push(' ');
        }
        out.push_str(line.get(start..end).unwrap_or(""));
        out.push_str("\r\n");
        first = false;
        if end >= bytes.len() {
            return out;
        }
        start = end;
    }
}

/// The iCalendar resource for one new event: CRLF lines, folded at 75 octets.
pub fn ics(new: &NewEvent, dtstamp: i64) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push("BEGIN:VCALENDAR".to_owned());
    lines.push("VERSION:2.0".to_owned());
    lines.push("PRODID:-//whatsup//EN".to_owned());
    lines.push("BEGIN:VEVENT".to_owned());
    lines.push(format!("UID:{}", event_id(new)));
    lines.push(format!("DTSTAMP:{}", format_ical_utc(dtstamp)));
    if new.all_day {
        lines.push(format!("DTSTART;VALUE=DATE:{}", date_value(new.start)));
        lines.push(format!("DTEND;VALUE=DATE:{}", date_value(new.end)));
    } else {
        lines.push(format!("DTSTART:{}", format_ical_utc(new.start)));
        lines.push(format!("DTEND:{}", format_ical_utc(new.end)));
    }
    lines.push(format!("SUMMARY:{}", escape_text(&new.title)));
    if !new.location.is_empty() {
        lines.push(format!("LOCATION:{}", escape_text(&new.location)));
    }
    if !new.description.is_empty() {
        lines.push(format!("DESCRIPTION:{}", escape_text(&new.description)));
    }
    lines.push("X-WHATSUP-CREATED:1".to_owned());
    lines.push("END:VEVENT".to_owned());
    lines.push("END:VCALENDAR".to_owned());
    let mut out = String::new();
    for line in lines {
        out.push_str(&fold(&line));
    }
    out
}

/// The CalDAV create machine: one `PUT` of one `.ics` resource, then the answer it got.
pub struct CaldavCreate {
    account: String,
    base_url: String,
    auth: String,
    new: NewEvent,
    url: String,
    body: Vec<u8>,
    sent: bool,
}

impl CaldavCreate {
    pub fn new(
        base_url: &str,
        account: &str,
        username: &str,
        password: &str,
        new: NewEvent,
        now: i64,
    ) -> Self {
        let calendar = resolve_href(base_url, &new.calendar);
        let directory = calendar.trim_end_matches('/');
        let url = format!("{directory}/{}.ics", event_id(&new));
        let body = ics(&new, now).into_bytes();
        Self {
            account: account.to_owned(),
            base_url: base_url.trim().to_owned(),
            auth: basic_auth(username, password),
            new,
            url,
            body,
            sent: false,
        }
    }

    fn answer(&self, response: HttpResponse) -> Result<Created, SourceError> {
        match response.status {
            401 => Err(SourceError::Auth(format!(
                "the CalDAV server rejected the sign-in for {} (401 on {})",
                self.account,
                without_query(&self.url)
            ))),
            403 => Err(SourceError::Refused(
                "The CalDAV server refused the create (403): you may not write to this calendar."
                    .to_owned(),
            )),
            404 => Err(SourceError::Refused(
                "The CalDAV server has no calendar at that address.".to_owned(),
            )),
            412 => Ok(Created::Exists {
                id: event_id(&self.new),
            }),
            status if (200..300).contains(&status) => Ok(Created::Created(as_event(
                &self.account,
                &self.new,
                &event_id(&self.new),
            ))),
            status => Err(SourceError::Http {
                status,
                url: without_query(&self.url).to_owned(),
            }),
        }
    }
}

impl Machine for CaldavCreate {
    type Output = Created;

    fn step(&mut self, input: Option<HttpResponse>) -> Step<Created> {
        match (input, self.sent) {
            (None, false) => {
                if !same_origin(&self.url, &self.base_url) {
                    return Step::Done(Err(SourceError::Refused(off_origin_sentence(
                        &self.account,
                        &self.url,
                        &self.base_url,
                    ))));
                }
                self.sent = true;
                Step::Send(HttpRequest {
                    method: "PUT".to_owned(),
                    url: self.url.clone(),
                    headers: vec![
                        ("Authorization".to_owned(), self.auth.clone()),
                        (
                            "Content-Type".to_owned(),
                            "text/calendar; charset=utf-8".to_owned(),
                        ),
                        ("If-None-Match".to_owned(), "*".to_owned()),
                    ],
                    body: self.body.clone(),
                })
            }
            (None, true) => Step::Done(Err(SourceError::Malformed(
                "the CalDAV create was restarted in the middle of a request".to_owned(),
            ))),
            (Some(response), true) => Step::Done(self.answer(response)),
            (Some(_), false) => Step::Done(Err(SourceError::Malformed(
                "the CalDAV create got an answer it never asked for".to_owned(),
            ))),
        }
    }
}
