//! An RFC 5545 subset: line unfolding, text escaping and reading VEVENTs.
//!
//! Only what a CalDAV/Google client needs: the top-level VEVENT components of a
//! VCALENDAR, their times and the handful of properties that map onto [`Event`].

use crate::event::{Event, EventKey, Response, Status};
use crate::time::{Civil, IcalTime, epoch_from_civil, parse_ical_duration, parse_ical_time};

/// Resolves a `TZID` label plus a civil time to an instant.
///
/// The core has no time zone database, so the shell supplies one.
pub trait ZoneResolver {
    fn to_epoch(&self, tzid: &str, civil: &Civil) -> Option<i64>;
}

/// A [`ZoneResolver`] that knows no time zones (every lookup is `None`).
pub struct NoZones;

impl ZoneResolver for NoZones {
    fn to_epoch(&self, _tzid: &str, _civil: &Civil) -> Option<i64> {
        None
    }
}

/// Splits `text` into logical lines: CRLF or LF line ends, and continuation lines
/// (starting with one space or tab) joined onto the line before them.
pub fn unfold(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let continuation = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t'));
        match continuation {
            Some(rest) => match out.last_mut() {
                Some(last) => last.push_str(rest),
                None => out.push(rest.to_owned()),
            },
            None => out.push(line.to_owned()),
        }
    }
    out
}

/// Decodes the RFC 5545 text escapes `\\`, `\;`, `\,`, `\n` and `\N`.
///
/// Escapes that the RFC does not define are kept verbatim (backslash included), so
/// no input is lost.
pub fn unescape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some(';') => out.push(';'),
            Some(',') => out.push(','),
            Some('n') | Some('N') => out.push('\n'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Encodes a text value for an iCalendar property (the inverse of [`unescape_text`]).
///
/// RFC 5545 TEXT allows no raw control characters except HTAB, and a raw CR or LF would end
/// the content line. So every line break (`\r\n`, a lone `\r` or a lone `\n`) becomes the
/// escape `\n`, a horizontal tab is kept, and every other control character is dropped.
pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push_str("\\\\"),
            ';' => out.push_str("\\;"),
            ',' => out.push_str("\\,"),
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                out.push_str("\\n");
            }
            '\n' => out.push_str("\\n"),
            '\t' => out.push('\t'),
            other if other.is_control() => {}
            other => out.push(other),
        }
    }
    out
}

/// One unfolded content line: `NAME[;PARAM=VALUE...]:VALUE`.
struct ContentLine<'a> {
    /// The property name, uppercased.
    name: String,
    /// Parameter names (uppercased) and values (quotes stripped).
    params: Vec<(String, String)>,
    /// The raw value, not unescaped.
    value: &'a str,
}

impl<'a> ContentLine<'a> {
    fn parse(line: &'a str) -> Option<ContentLine<'a>> {
        let mut quoted = false;
        let mut colon = None;
        for (i, b) in line.bytes().enumerate() {
            match b {
                b'"' => quoted = !quoted,
                b':' if !quoted => {
                    colon = Some(i);
                    break;
                }
                _ => {}
            }
        }
        let colon = colon?;
        let head = line.get(..colon)?;
        let value = line.get(colon + 1..)?;
        let mut parts = split_outside_quotes(head).into_iter();
        let name = parts.next()?.trim().to_ascii_uppercase();
        if name.is_empty() {
            return None;
        }
        let params = parts.filter_map(parse_param).collect();
        Some(ContentLine {
            name,
            params,
            value,
        })
    }

    fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// Splits the name-and-parameters part of a line on `;`, ignoring quoted values.
fn split_outside_quotes(head: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut quoted = false;
    let mut start = 0usize;
    for (i, b) in head.bytes().enumerate() {
        match b {
            b'"' => quoted = !quoted,
            b';' if !quoted => {
                out.push(head.get(start..i).unwrap_or(""));
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(head.get(start..).unwrap_or(""));
    out
}

fn parse_param(part: &str) -> Option<(String, String)> {
    let (key, value) = part.split_once('=')?;
    let key = key.trim().to_ascii_uppercase();
    if key.is_empty() {
        return None;
    }
    let value = value.trim();
    let value = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(value);
    Some((key, value.to_owned()))
}

/// A `DTSTART`/`DTEND` property: its raw value and the parameters that matter.
struct Stamp {
    value: String,
    tzid: Option<String>,
    value_type: Option<String>,
}

impl Stamp {
    fn from(line: &ContentLine<'_>) -> Stamp {
        Stamp {
            value: line.value.to_owned(),
            tzid: line.param("TZID").map(str::to_owned),
            value_type: line.param("VALUE").map(str::to_ascii_uppercase),
        }
    }
}

/// The properties of one VEVENT while it is being read.
#[derive(Default)]
struct Pending {
    uid: Option<String>,
    summary: Option<String>,
    location: Option<String>,
    description: Option<String>,
    url: Option<String>,
    status: Option<String>,
    transp: Option<String>,
    dtstart: Option<Stamp>,
    dtend: Option<Stamp>,
    duration: Option<String>,
    recurrence_id: Option<String>,
    rrule: bool,
}

impl Pending {
    fn record(&mut self, line: &ContentLine<'_>) {
        match line.name.as_str() {
            "UID" if self.uid.is_none() => self.uid = Some(line.value.to_owned()),
            "SUMMARY" if self.summary.is_none() => self.summary = Some(line.value.to_owned()),
            "LOCATION" if self.location.is_none() => self.location = Some(line.value.to_owned()),
            "DESCRIPTION" if self.description.is_none() => {
                self.description = Some(line.value.to_owned());
            }
            "URL" if self.url.is_none() => self.url = Some(line.value.to_owned()),
            "STATUS" if self.status.is_none() => self.status = Some(line.value.to_owned()),
            "TRANSP" if self.transp.is_none() => self.transp = Some(line.value.to_owned()),
            "DTSTART" if self.dtstart.is_none() => self.dtstart = Some(Stamp::from(line)),
            "DTEND" if self.dtend.is_none() => self.dtend = Some(Stamp::from(line)),
            "DURATION" if self.duration.is_none() => self.duration = Some(line.value.to_owned()),
            "RECURRENCE-ID" if self.recurrence_id.is_none() => {
                self.recurrence_id = Some(line.value.to_owned());
            }
            "RRULE" => self.rrule = true,
            _ => {}
        }
    }
}

/// Resolves a date or date-time property to an instant and whether it is a whole-day value.
fn resolve_stamp(
    stamp: &Stamp,
    zones: &dyn ZoneResolver,
    warnings: &mut Vec<String>,
    uid: &str,
    what: &str,
) -> Option<(i64, bool)> {
    let parsed = match parse_ical_time(stamp.value.trim()) {
        Ok(time) => time,
        Err(err) => {
            warnings.push(format!("{uid}: ignored {what}: {err}"));
            return None;
        }
    };
    let declared_date = stamp
        .value_type
        .as_deref()
        .is_some_and(|kind| kind.eq_ignore_ascii_case("DATE"));
    match parsed {
        IcalTime::Date(epoch) => Some((epoch, true)),
        IcalTime::Utc(epoch) => {
            if declared_date {
                warnings.push(format!(
                    "{uid}: {what} says VALUE=DATE but holds a date-time"
                ));
            }
            Some((epoch, false))
        }
        IcalTime::Floating(civil) => match stamp.tzid.as_deref() {
            Some(tzid) => match zones.to_epoch(tzid, &civil) {
                Some(epoch) => Some((epoch, false)),
                None => {
                    warnings.push(format!(
                        "{uid}: unknown time zone {tzid:?} in {what}; the VEVENT was skipped"
                    ));
                    None
                }
            },
            None => {
                warnings.push(format!("{uid}: {what} is a floating time; read as UTC"));
                Some((epoch_from_civil(&civil), false))
            }
        },
    }
}

fn finish_event(
    pending: Pending,
    account: &str,
    calendar: &str,
    zones: &dyn ZoneResolver,
    events: &mut Vec<Event>,
    warnings: &mut Vec<String>,
) {
    let Some(raw_uid) = pending.uid else {
        warnings.push(format!("{calendar}: a VEVENT without UID was skipped"));
        return;
    };
    if raw_uid.trim().is_empty() {
        warnings.push(format!(
            "{calendar}: a VEVENT with an empty UID was skipped"
        ));
        return;
    }
    let uid = unescape_text(&raw_uid);
    let Some(stamp) = pending.dtstart.as_ref() else {
        warnings.push(format!("{uid}: a VEVENT without DTSTART was skipped"));
        return;
    };
    let Some((start, all_day)) = resolve_stamp(stamp, zones, warnings, &uid, "DTSTART") else {
        return;
    };

    let mut end = match pending.dtend.as_ref() {
        Some(dtend) => resolve_stamp(dtend, zones, warnings, &uid, "DTEND").map(|(at, _)| at),
        None => None,
    };
    if end.is_none()
        && let Some(duration) = pending.duration.as_deref()
    {
        match parse_ical_duration(duration.trim()) {
            Ok(seconds) => end = Some(start.saturating_add(seconds)),
            Err(err) => warnings.push(format!("{uid}: ignored DURATION: {err}")),
        }
    }
    let end = end.unwrap_or(if all_day {
        start.saturating_add(86_400)
    } else {
        start
    });
    let end = end.max(start);

    let status = match pending.status.as_deref().map(str::trim) {
        Some(value) if value.eq_ignore_ascii_case("CANCELLED") => Status::Cancelled,
        Some(value) if value.eq_ignore_ascii_case("TENTATIVE") => Status::Tentative,
        _ => Status::Confirmed,
    };
    let busy = !pending
        .transp
        .as_deref()
        .is_some_and(|value| value.trim().eq_ignore_ascii_case("TRANSPARENT"));
    let id = match pending.recurrence_id.as_deref() {
        Some(recurrence) => format!("{uid}#{}", recurrence.trim()),
        None => uid.clone(),
    };

    events.push(Event {
        key: EventKey {
            account: account.to_owned(),
            calendar: calendar.to_owned(),
            id,
        },
        uid: uid.clone(),
        title: pending
            .summary
            .map_or_else(String::new, |text| unescape_text(&text)),
        location: pending
            .location
            .map_or_else(String::new, |text| unescape_text(&text)),
        description: pending
            .description
            .map_or_else(String::new, |text| unescape_text(&text)),
        start,
        end,
        all_day,
        status,
        response: Response::None,
        busy,
        url: pending
            .url
            .map_or_else(String::new, |text| unescape_text(&text)),
    });

    if pending.rrule {
        warnings.push(format!(
            "{uid}: the server did not expand the recurrence (RRULE present); only one instance is used"
        ));
    }
}

/// Whether the component stack is inside a top-level VEVENT of a VCALENDAR.
fn in_vevent(stack: &[String]) -> bool {
    stack.first().is_some_and(|root| root == "VCALENDAR")
        && stack.get(1).is_some_and(|child| child == "VEVENT")
}

/// Reads every top-level VEVENT of `ics` as an [`Event`], plus warnings for what it skipped.
///
/// The calendar name is copied into every key; nothing here can panic.
pub fn parse_events(
    account: &str,
    calendar: &str,
    ics: &str,
    zones: &dyn ZoneResolver,
) -> (Vec<Event>, Vec<String>) {
    let mut events = Vec::new();
    let mut warnings = Vec::new();
    let mut stack: Vec<String> = Vec::new();
    let mut current: Option<Pending> = None;

    for line in unfold(ics) {
        let Some(content) = ContentLine::parse(&line) else {
            continue;
        };
        match content.name.as_str() {
            "BEGIN" => {
                let component = content.value.trim().to_ascii_uppercase();
                if current.is_some()
                    && stack.len() == 1
                    && let Some(pending) = current.take()
                {
                    finish_event(
                        pending,
                        account,
                        calendar,
                        zones,
                        &mut events,
                        &mut warnings,
                    );
                }
                stack.push(component);
                if stack.len() == 2 && in_vevent(&stack) {
                    current = Some(Pending::default());
                }
            }
            "END" => {
                let component = content.value.trim().to_ascii_uppercase();
                if stack.last().is_some_and(|top| top == &component) {
                    stack.pop();
                }
                if !in_vevent(&stack)
                    && let Some(pending) = current.take()
                {
                    finish_event(
                        pending,
                        account,
                        calendar,
                        zones,
                        &mut events,
                        &mut warnings,
                    );
                }
            }
            _ => {
                if stack.len() == 2
                    && in_vevent(&stack)
                    && let Some(pending) = current.as_mut()
                {
                    pending.record(&content);
                }
            }
        }
    }

    if let Some(pending) = current.take() {
        finish_event(
            pending,
            account,
            calendar,
            zones,
            &mut events,
            &mut warnings,
        );
    }

    (events, warnings)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use crate::time::parse_rfc3339;

    fn at(s: &str) -> i64 {
        parse_rfc3339(s).unwrap()
    }

    fn parse(ics: &str) -> (Vec<Event>, Vec<String>) {
        parse_events("acct", "cal", ics, &NoZones)
    }

    #[test]
    fn unfold_joins_crlf_and_lf_folds() {
        assert_eq!(
            unfold("SUMMARY:long\r\n name\n\there\r\nSUMMARY:two"),
            vec!["SUMMARY:longnamehere".to_owned(), "SUMMARY:two".to_owned()]
        );
        assert_eq!(unfold(""), vec!["".to_owned()]);
        assert_eq!(unfold(" leading"), vec!["leading".to_owned()]);
    }

    #[test]
    fn escapes_round_trip() {
        let text = "a\\b;c,d\ne é";
        assert_eq!(unescape_text(&escape_text(text)), text);
        assert_eq!(unescape_text(r"a\\b\;c\,d\né"), "a\\b;c,d\né");
        assert_eq!(unescape_text(r"a\qb"), r"a\qb");
        assert_eq!(unescape_text("trailing\\"), "trailing\\");
    }

    #[test]
    fn escaping_turns_line_breaks_into_the_one_escape_and_drops_control_characters() {
        assert_eq!(escape_text("a\r\nb"), "a\\nb");
        assert_eq!(escape_text("a\rb"), "a\\nb");
        assert_eq!(escape_text("a\nb"), "a\\nb");
        assert_eq!(escape_text("a\r\rb"), "a\\n\\nb");
        assert_eq!(escape_text("a\tb"), "a\tb");
        assert_eq!(escape_text("a\u{0}b\u{7f}c\u{85}d\u{9f}e"), "abcde");
        assert_eq!(escape_text("a\\b;c,d"), "a\\\\b\\;c\\,d");
    }

    #[test]
    fn reads_a_timed_event() {
        let ics = "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:abc\r\n\
                   DTSTART:20261215T200000Z\r\nDTEND:20261215T210000Z\r\n\
                   SUMMARY:Weekly sync\r\nLOCATION:Room 1\r\nDESCRIPTION:Hi\\, there\r\n\
                   URL:https://example.com/e/1\r\nSTATUS:TENTATIVE\r\nTRANSP:TRANSPARENT\r\n\
                   END:VEVENT\r\nEND:VCALENDAR\r\n";
        let (events, warnings) = parse(ics);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(events.len(), 1);
        let event = &events[0];
        assert_eq!(event.key.id, "abc");
        assert_eq!(event.uid, "abc");
        assert_eq!(event.title, "Weekly sync");
        assert_eq!(event.location, "Room 1");
        assert_eq!(event.description, "Hi, there");
        assert_eq!(event.url, "https://example.com/e/1");
        assert_eq!(event.start, at("2026-12-15T20:00:00Z"));
        assert_eq!(event.end, at("2026-12-15T21:00:00Z"));
        assert!(!event.all_day);
        assert_eq!(event.status, Status::Tentative);
        assert_eq!(event.response, Response::None);
        assert!(!event.busy);
    }

    #[test]
    fn skips_alarms_timezones_and_todos() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VTIMEZONE\nTZID:X\nEND:VTIMEZONE\nBEGIN:VTODO\nUID:t\n\
                   DTSTART:20261215T200000Z\nEND:VTODO\nBEGIN:VEVENT\nUID:e\n\
                   DTSTART:20261215T200000Z\nBEGIN:VALARM\nTRIGGER:-PT15M\nUID:alarm\nEND:VALARM\n\
                   END:VEVENT\nEND:VCALENDAR\n";
        let (events, warnings) = parse(ics);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].key.id, "e");
    }

    #[test]
    fn all_day_events_default_to_one_day() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:d\nDTSTART;VALUE=DATE:20261224\n\
                   SUMMARY:Birthday\nEND:VEVENT\nEND:VCALENDAR\n";
        let (events, warnings) = parse(ics);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(events.len(), 1);
        assert!(events[0].all_day);
        assert_eq!(events[0].start, at("2026-12-24T00:00:00Z"));
        assert_eq!(events[0].end, at("2026-12-25T00:00:00Z"));
    }

    #[test]
    fn duration_and_end_clamping() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:a\nDTSTART:20261215T200000Z\nDURATION:PT90M\n\
                   END:VEVENT\nBEGIN:VEVENT\nUID:b\nDTSTART:20261215T200000Z\nDTEND:20261215T190000Z\n\
                   END:VEVENT\nBEGIN:VEVENT\nUID:c\nDTSTART:20261215T200000Z\nEND:VEVENT\n\
                   END:VCALENDAR\n";
        let (events, warnings) = parse(ics);
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].end - events[0].start, 5_400);
        assert_eq!(events[1].end, events[1].start);
        assert_eq!(events[2].end, events[2].start);
    }

    #[test]
    fn missing_uid_is_skipped() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nDTSTART:20261215T200000Z\nEND:VEVENT\n\
                   BEGIN:VEVENT\nUID:\nDTSTART:20261215T200000Z\nEND:VEVENT\nEND:VCALENDAR\n";
        let (events, warnings) = parse(ics);
        assert!(events.is_empty());
        assert_eq!(warnings.len(), 2);
    }

    #[test]
    fn recurrence_id_becomes_the_key_and_rrule_warns() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:r\nDTSTART:20261215T200000Z\n\
                   RRULE:FREQ=WEEKLY\nEND:VEVENT\nBEGIN:VEVENT\nUID:r\n\
                   RECURRENCE-ID:20261222T200000Z\nDTSTART:20261222T213000Z\nEND:VEVENT\n\
                   END:VCALENDAR\n";
        let (events, warnings) = parse(ics);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].key.id, "r");
        assert_eq!(events[1].key.id, "r#20261222T200000Z");
        assert_eq!(events[1].start, at("2026-12-22T21:30:00Z"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("RRULE"), "{warnings:?}");
    }

    #[test]
    fn floating_times_are_read_as_utc_with_a_warning() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:f\nDTSTART:20261215T140000\nEND:VEVENT\n\
                   END:VCALENDAR\n";
        let (events, warnings) = parse(ics);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].start, at("2026-12-15T14:00:00Z"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("floating"), "{warnings:?}");
    }

    struct Chicago;

    impl ZoneResolver for Chicago {
        fn to_epoch(&self, tzid: &str, civil: &Civil) -> Option<i64> {
            (tzid == "America/Chicago").then(|| epoch_from_civil(civil) + 6 * 3_600)
        }
    }

    #[test]
    fn tzid_times_use_the_resolver() {
        let ics = "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:z\n\
                   DTSTART;TZID=America/Chicago:20261215T140000\nEND:VEVENT\n\
                   BEGIN:VEVENT\nUID:y\nDTSTART;TZID=Mars/Olympus:20261215T140000\nEND:VEVENT\n\
                   END:VCALENDAR\n";
        let (events, warnings) = parse_events("acct", "cal", ics, &Chicago);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].start, at("2026-12-15T20:00:00Z"));
        assert_eq!(warnings.len(), 1);
        assert!(warnings[0].contains("Mars/Olympus"), "{warnings:?}");
    }

    #[test]
    fn hostile_input_never_panics() {
        for ics in [
            "",
            "BEGIN:VEVENT",
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:x\nDTSTART:99999999999999999999\nEND:VEVENT\n",
            "BEGIN:VCALENDAR\nBEGIN:VEVENT\nUID:x\nDTSTART;TZID=\"a;b:c\":20261215T140000\nEND:VEVENT\nEND:VCALENDAR",
            "garbage\n\nEND:VCALENDAR\nEND:VEVENT\n",
            ":novalue\nBEGIN:\nEND:\n",
        ] {
            let (events, _warnings) = parse(ics);
            for event in &events {
                assert!(event.end >= event.start);
            }
        }
    }
}
