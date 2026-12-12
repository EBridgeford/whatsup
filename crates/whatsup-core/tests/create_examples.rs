#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use whatsup_core::create::{self, CaldavCreate, Created, GoogleCreate, as_event, google_body};
use whatsup_core::event::NewEvent;
use whatsup_core::google::GoogleEndpoints;
use whatsup_core::http::{self, HttpRequest, HttpResponse, Machine, SourceError};
use whatsup_core::ical::{self, NoZones};
use whatsup_core::time::parse_rfc3339;

const ACCOUNT: &str = "me@example.com";
const API: &str = "https://api.example.test/calendar/v3";

/// The one event every example describes: an hour with the dentist.
fn dentist() -> NewEvent {
    NewEvent {
        calendar: "family@group.calendar.google.com".to_owned(),
        title: "Dentist".to_owned(),
        location: "123 Main St".to_owned(),
        description: "Cleaning".to_owned(),
        start: 1_797_364_800,
        end: 1_797_368_400,
        all_day: false,
    }
}

fn event_id() -> String {
    "2e2981b5367dbf02ff9a932aa7afe2c7ba850e5e27cc7fa0d31774c31186fb44".to_owned()
}

fn endpoints() -> GoogleEndpoints {
    GoogleEndpoints {
        auth: "https://auth.example.test/authorize".to_owned(),
        token: "https://token.example.test/token".to_owned(),
        api: API.to_owned(),
    }
}

fn response(status: u16, body: Vec<u8>) -> HttpResponse {
    HttpResponse {
        status,
        headers: Vec::new(),
        body,
    }
}

/// Runs a one-request create against exactly `answer` and reports what it sent.
fn run<M: Machine<Output = Created>>(
    mut machine: M,
    answer: HttpResponse,
) -> (Vec<HttpRequest>, Result<Created, SourceError>) {
    let mut seen = Vec::new();
    let mut script = Some(answer);
    let outcome = http::drive(&mut machine, &mut |request| {
        seen.push(request);
        script.take().ok_or_else(|| {
            SourceError::Transport("the create asked for more than one answer".to_owned())
        })
    });
    (seen, outcome)
}

fn utc(text: &str) -> i64 {
    parse_rfc3339(text).unwrap()
}

#[test]
fn the_event_id_of_one_fixed_input_is_pinned() {
    let new = dentist();
    assert_eq!(create::check(&new), Ok(()));
    let id = create::event_id(&new);
    assert_eq!(id, event_id());
    assert_eq!(id.len(), 64);
    assert!(
        id.bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
    // Location and description are not part of the identity.
    let mut edited = new.clone();
    edited.location = "elsewhere".to_owned();
    edited.description = "something else".to_owned();
    assert_eq!(create::event_id(&edited), id);
    // The fields that are do change it.
    let mut other = new.clone();
    other.title.push('!');
    assert_ne!(create::event_id(&other), id);
}

#[test]
fn check_names_every_refusal() {
    let good = dentist();
    assert_eq!(create::check(&good), Ok(()));

    let mut empty_calendar = good.clone();
    empty_calendar.calendar = String::new();
    assert_eq!(
        create::check(&empty_calendar),
        Err("a calendar is required".to_owned())
    );

    for title in ["", "   ", "\t\n"] {
        let mut empty_title = good.clone();
        empty_title.title = title.to_owned();
        assert_eq!(
            create::check(&empty_title),
            Err("a title is required".to_owned())
        );
    }

    let mut backwards = good.clone();
    backwards.start = 200;
    backwards.end = 100;
    assert_eq!(
        create::check(&backwards),
        Err("the event ends before it starts".to_owned())
    );

    // A zero-length timed event is fine.
    let mut instant = good.clone();
    instant.end = instant.start;
    assert_eq!(create::check(&instant), Ok(()));

    let mut all_day = good.clone();
    all_day.all_day = true;
    all_day.start = utc("2026-12-24T00:00:00Z");
    all_day.end = utc("2026-12-25T00:00:00Z");
    assert_eq!(create::check(&all_day), Ok(()));

    let mut not_midnight = all_day.clone();
    not_midnight.start += 1;
    assert_eq!(
        create::check(&not_midnight),
        Err("an all-day event must start and end at UTC midnight".to_owned())
    );

    let mut empty_day = all_day.clone();
    empty_day.end = empty_day.start;
    assert_eq!(
        create::check(&empty_day),
        Err("an all-day event must end after it starts".to_owned())
    );
}

#[test]
fn the_google_body_carries_the_documented_fields_and_nothing_else() {
    let new = dentist();
    let body: Value = serde_json::from_slice(&google_body(&new)).unwrap();
    assert_eq!(
        body,
        json!({
            "id": event_id(),
            "summary": "Dentist",
            "location": "123 Main St",
            "description": "Cleaning",
            "start": {"dateTime": "2026-12-15T20:00:00Z"},
            "end": {"dateTime": "2026-12-15T21:00:00Z"},
            "extendedProperties": {"private": {"whatsup": "created"}},
        })
    );
    assert!(body.get("attendees").is_none());
    assert!(body.get("recurrence").is_none());

    // Empty optional text is omitted entirely.
    let mut bare = new.clone();
    bare.location = String::new();
    bare.description = String::new();
    let body: Value = serde_json::from_slice(&google_body(&bare)).unwrap();
    assert!(body.get("location").is_none());
    assert!(body.get("description").is_none());
}

#[test]
fn the_google_body_uses_dates_for_an_all_day_event() {
    let mut new = dentist();
    new.all_day = true;
    new.start = utc("2026-12-24T00:00:00Z");
    new.end = utc("2026-12-25T00:00:00Z");
    let body: Value = serde_json::from_slice(&google_body(&new)).unwrap();
    assert_eq!(body["start"], json!({"date": "2026-12-24"}));
    assert_eq!(body["end"], json!({"date": "2026-12-25"}));
}

#[test]
fn the_google_create_sends_exactly_one_documented_request() {
    let new = dentist();
    let (seen, outcome) = run(
        GoogleCreate::new(endpoints(), ACCOUNT, "test-token", new.clone()),
        response(200, google_body(&new)),
    );
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(request.method, "POST");
    assert_eq!(
        request.url,
        format!("{API}/calendars/family%40group.calendar.google.com/events?sendUpdates=none")
    );
    assert_eq!(
        request.headers,
        vec![
            ("Authorization".to_owned(), "Bearer test-token".to_owned()),
            ("Content-Type".to_owned(), "application/json".to_owned()),
        ]
    );
    assert_eq!(request.body, google_body(&new));
    let text = String::from_utf8(request.body.clone()).unwrap();
    assert!(!text.contains("attendees"));
    assert!(!text.contains("recurrence"));
    // The server echoed the event, so the create reads it back through the item parser.
    assert_eq!(outcome, Ok(Created::Created(as_event(ACCOUNT, &new, ""))));
}

#[test]
fn google_statuses_map_to_the_documented_answers() {
    let new = dentist();

    let exists = run(
        GoogleCreate::new(endpoints(), ACCOUNT, "test-token", new.clone()),
        response(409, br#"{"error":{"code":409}}"#.to_vec()),
    );
    assert_eq!(exists.1, Ok(Created::Exists { id: event_id() }));

    let unauthorized = run(
        GoogleCreate::new(endpoints(), ACCOUNT, "test-token", new.clone()),
        response(401, Vec::new()),
    );
    assert!(matches!(unauthorized.1, Err(SourceError::Auth(_))));

    let forbidden = run(
        GoogleCreate::new(endpoints(), ACCOUNT, "test-token", new.clone()),
        response(403, Vec::new()),
    );
    assert_eq!(
        forbidden.1,
        Err(SourceError::Refused(
            "Google refused the create (403): this account's sign-in does not cover writing, or you may not write to this calendar."
                .to_owned()
        ))
    );

    let missing = run(
        GoogleCreate::new(endpoints(), ACCOUNT, "test-token", new.clone()),
        response(404, Vec::new()),
    );
    assert_eq!(
        missing.1,
        Err(SourceError::Refused(
            "Google has no calendar with that id for this account.".to_owned()
        ))
    );

    let other = run(
        GoogleCreate::new(endpoints(), ACCOUNT, "test-token", new.clone()),
        response(500, Vec::new()),
    );
    assert_eq!(
        other.1,
        Err(SourceError::Http {
            status: 500,
            url: format!("{API}/calendars/family%40group.calendar.google.com/events"),
        })
    );

    let garbage = run(
        GoogleCreate::new(endpoints(), ACCOUNT, "test-token", new.clone()),
        response(200, b"not json".to_vec()),
    );
    assert!(matches!(garbage.1, Err(SourceError::Malformed(_))));

    let no_event = run(
        GoogleCreate::new(endpoints(), ACCOUNT, "test-token", new),
        response(200, br#"{"summary":"Dentist"}"#.to_vec()),
    );
    assert!(matches!(no_event.1, Err(SourceError::Malformed(_))));
}

#[test]
fn a_failed_google_create_names_the_path_without_its_query() {
    for status in [401, 500] {
        let (seen, outcome) = run(
            GoogleCreate::new(endpoints(), ACCOUNT, "test-token", dentist()),
            response(status, Vec::new()),
        );
        assert!(seen[0].url.contains("sendUpdates=none"), "{seen:?}");
        let error = outcome.unwrap_err();
        let text = error.to_string();
        assert!(!text.contains("sendUpdates"), "{text}");
        assert!(!text.contains('?'), "{text}");
        assert!(
            text.contains(&format!(
                "{API}/calendars/family%40group.calendar.google.com/events"
            )),
            "{text}"
        );
    }
}

fn small_ics() -> String {
    let dtstamp = utc("2026-12-01T00:00:00Z");
    create::ics(&dentist(), dtstamp)
}

#[test]
fn the_ics_example_is_exactly_pinned() {
    let expected = format!(
        "BEGIN:VCALENDAR\r\n\
         VERSION:2.0\r\n\
         PRODID:-//whatsup//EN\r\n\
         BEGIN:VEVENT\r\n\
         UID:{}\r\n\
         DTSTAMP:20261201T000000Z\r\n\
         DTSTART:20261215T200000Z\r\n\
         DTEND:20261215T210000Z\r\n\
         SUMMARY:Dentist\r\n\
         LOCATION:123 Main St\r\n\
         DESCRIPTION:Cleaning\r\n\
         X-WHATSUP-CREATED:1\r\n\
         END:VEVENT\r\n\
         END:VCALENDAR\r\n",
        event_id()
    );
    assert_eq!(small_ics(), expected);
}

#[test]
fn the_ics_reads_back_as_the_created_event() {
    let new = dentist();
    let text = small_ics();
    let (events, warnings) = ical::parse_events(ACCOUNT, &new.calendar, &text, &NoZones);
    assert_eq!(warnings, Vec::<String>::new());
    assert_eq!(
        events,
        vec![as_event(ACCOUNT, &new, &create::event_id(&new))]
    );
}

#[test]
fn an_all_day_ics_uses_dates_and_reads_back_all_day() {
    let mut new = dentist();
    new.all_day = true;
    new.start = utc("2026-12-24T00:00:00Z");
    new.end = utc("2026-12-25T00:00:00Z");
    let text = create::ics(&new, utc("2026-12-01T00:00:00Z"));
    assert!(text.contains("DTSTART;VALUE=DATE:20261224\r\n"), "{text}");
    assert!(text.contains("DTEND;VALUE=DATE:20261225\r\n"), "{text}");
    let (events, warnings) = ical::parse_events(ACCOUNT, &new.calendar, &text, &NoZones);
    assert_eq!(warnings, Vec::<String>::new());
    assert_eq!(
        events,
        vec![as_event(ACCOUNT, &new, &create::event_id(&new))]
    );
}

/// The lines of an iCalendar document, split on CRLF; the document must end with one.
fn lines(text: &str) -> Vec<String> {
    assert!(text.ends_with("\r\n"), "{text}");
    let mut parts: Vec<String> = text.split("\r\n").map(str::to_owned).collect();
    assert_eq!(parts.pop().as_deref(), Some(""));
    parts
}

#[test]
fn a_long_non_ascii_title_is_folded_at_seventy_five_octets() {
    let mut new = dentist();
    new.title =
        "Wöchentliches Planungstreffen über die Quartalsziele und die nächsten Schritte".to_owned();
    new.location = "Raum „Großer Saal\", 3. Stock".to_owned();
    let text = create::ics(&new, utc("2026-12-01T00:00:00Z"));
    let folded = lines(&text);
    assert!(
        folded.iter().any(|line| line.starts_with(' ')),
        "the long title should have produced a continuation line: {text}"
    );
    for line in &folded {
        assert!(line.len() <= 75, "line is {} octets: {line:?}", line.len());
        assert!(!line.contains('\n'));
    }
    let (events, warnings) = ical::parse_events(ACCOUNT, &new.calendar, &text, &NoZones);
    assert_eq!(warnings, Vec::<String>::new());
    assert_eq!(
        events,
        vec![as_event(ACCOUNT, &new, &create::event_id(&new))]
    );
}

#[test]
fn text_with_control_characters_cannot_start_a_property_of_its_own() {
    let mut new = dentist();
    new.title = "line\rATTENDEE:mailto:x@example.com\u{1b}[31m\ttab".to_owned();
    new.description = "a\\b;c,d\ne".to_owned();
    let text = create::ics(&new, utc("2026-12-01T00:00:00Z"));
    // No content line begins with the injected property, however the server splits lines.
    for line in text.split(['\r', '\n']) {
        assert!(!line.starts_with("ATTENDEE"), "{line:?}");
        assert!(!line.contains('\u{1b}'), "{line:?}");
    }
    let (events, warnings) = ical::parse_events(ACCOUNT, &new.calendar, &text, &NoZones);
    assert_eq!(warnings, Vec::<String>::new());
    // The carriage return reads back as a line break inside the title and the escape is gone.
    let mut read_back = as_event(ACCOUNT, &new, &create::event_id(&new));
    read_back.title = "line\nATTENDEE:mailto:x@example.com[31m\ttab".to_owned();
    assert_eq!(events, vec![read_back]);
}

fn caldav(calendar: &str) -> CaldavCreate {
    let mut new = dentist();
    new.calendar = calendar.to_owned();
    CaldavCreate::new(
        "https://caldav.example.test/",
        ACCOUNT,
        "me",
        "hunter2",
        new,
        utc("2026-12-01T00:00:00Z"),
    )
}

#[test]
fn the_caldav_create_puts_one_resource_and_sends_exactly_one_request() {
    let new = {
        let mut new = dentist();
        new.calendar = "/dav/calendars/user/me/Default/".to_owned();
        new
    };
    let (seen, outcome) = run(
        caldav("/dav/calendars/user/me/Default/"),
        response(201, Vec::new()),
    );
    assert_eq!(seen.len(), 1);
    let request = &seen[0];
    assert_eq!(request.method, "PUT");
    assert_eq!(
        request.url,
        format!(
            "https://caldav.example.test/dav/calendars/user/me/Default/{}.ics",
            create::event_id(&new)
        )
    );
    assert_eq!(
        request.headers,
        vec![
            (
                "Authorization".to_owned(),
                "Basic bWU6aHVudGVyMg==".to_owned()
            ),
            (
                "Content-Type".to_owned(),
                "text/calendar; charset=utf-8".to_owned()
            ),
            ("If-None-Match".to_owned(), "*".to_owned()),
        ]
    );
    assert_eq!(
        request.body,
        create::ics(&new, utc("2026-12-01T00:00:00Z")).into_bytes()
    );
    let expected = as_event(ACCOUNT, &new, &create::event_id(&new));
    assert_eq!(outcome, Ok(Created::Created(expected)));
}

#[test]
fn a_calendar_id_without_a_trailing_slash_gets_exactly_one_before_the_file_name() {
    for calendar in [
        "/dav/calendars/user/me/Default",
        "/dav/calendars/user/me/Default/",
        "/dav/calendars/user/me/Default///",
    ] {
        let mut expected = dentist();
        expected.calendar = calendar.to_owned();
        let id = create::event_id(&expected);
        let (seen, _) = run(caldav(calendar), response(204, Vec::new()));
        assert_eq!(
            seen[0].url,
            format!("https://caldav.example.test/dav/calendars/user/me/Default/{id}.ics"),
            "calendar {calendar:?}"
        );
    }
}

#[test]
fn a_caldav_create_off_the_account_origin_is_refused_before_any_request() {
    for calendar in ["//other.example.com/x", "https://other.example.com/x"] {
        let (seen, outcome) = run(caldav(calendar), response(201, Vec::new()));
        assert!(seen.is_empty(), "{calendar}: {seen:?}");
        match outcome {
            Err(SourceError::Refused(sentence)) => {
                assert!(
                    sentence.contains("https://other.example.com:443"),
                    "{calendar}: {sentence}"
                );
                assert!(
                    !sentence.contains("bWU6aHVudGVyMg=="),
                    "the refusal carries the sign-in: {sentence}"
                );
            }
            other => panic!("expected Refused for {calendar}, got {other:?}"),
        }
    }
}

#[test]
fn caldav_statuses_map_to_the_documented_answers() {
    let new = {
        let mut new = dentist();
        new.calendar = "/dav/calendars/user/me/Default/".to_owned();
        new
    };
    let url = format!(
        "https://caldav.example.test/dav/calendars/user/me/Default/{}.ics",
        create::event_id(&new)
    );

    let created = run(
        caldav("/dav/calendars/user/me/Default/"),
        response(204, Vec::new()),
    );
    assert_eq!(
        created.1,
        Ok(Created::Created(as_event(
            ACCOUNT,
            &new,
            &create::event_id(&new)
        )))
    );

    let exists = run(
        caldav("/dav/calendars/user/me/Default/"),
        response(412, Vec::new()),
    );
    assert_eq!(
        exists.1,
        Ok(Created::Exists {
            id: create::event_id(&new)
        })
    );

    let unauthorized = run(
        caldav("/dav/calendars/user/me/Default/"),
        response(401, Vec::new()),
    );
    assert!(matches!(unauthorized.1, Err(SourceError::Auth(_))));

    let forbidden = run(
        caldav("/dav/calendars/user/me/Default/"),
        response(403, Vec::new()),
    );
    assert_eq!(
        forbidden.1,
        Err(SourceError::Refused(
            "The CalDAV server refused the create (403): you may not write to this calendar."
                .to_owned()
        ))
    );

    let missing = run(
        caldav("/dav/calendars/user/me/Default/"),
        response(404, Vec::new()),
    );
    assert_eq!(
        missing.1,
        Err(SourceError::Refused(
            "The CalDAV server has no calendar at that address.".to_owned()
        ))
    );

    let other = run(
        caldav("/dav/calendars/user/me/Default/"),
        response(507, Vec::new()),
    );
    assert_eq!(other.1, Err(SourceError::Http { status: 507, url }));
}

#[test]
fn a_failed_caldav_create_names_the_path_without_its_query() {
    for status in [401, 507] {
        let (seen, outcome) = run(
            caldav("/dav/calendars/user/me/Default/?SECRETQUERY=1"),
            response(status, Vec::new()),
        );
        assert!(seen[0].url.contains("SECRETQUERY=1"), "{seen:?}");
        let error = outcome.unwrap_err();
        let text = error.to_string();
        assert!(!text.contains("SECRETQUERY"), "{text}");
        assert!(!text.contains('?'), "{text}");
        assert!(
            text.contains("https://caldav.example.test/dav/calendars/user/me/Default/"),
            "{text}"
        );
    }
}

#[test]
fn a_google_answer_that_is_one_event_resource_parses() {
    let new = dentist();
    let body = google_body(&new);
    let event = whatsup_core::google::parse_event(ACCOUNT, &new.calendar, &body).unwrap();
    assert_eq!(event, Some(as_event(ACCOUNT, &new, "")));
    assert!(matches!(
        whatsup_core::google::parse_event(ACCOUNT, &new.calendar, b"not json"),
        Err(SourceError::Malformed(_))
    ));
    assert_eq!(
        whatsup_core::google::parse_event(ACCOUNT, &new.calendar, br#"{"summary":"x"}"#),
        Ok(None)
    );
}
