#![allow(clippy::unwrap_used, clippy::expect_used)]

use whatsup_core::event::{Calendar, Event, EventKey, Fetched, Response, Status, Window};
use whatsup_core::google::{self, GoogleEndpoints, GoogleSync};
use whatsup_core::http::{self, HttpRequest, HttpResponse, SourceError};
use whatsup_core::time::{Civil, epoch_from_civil};

const ACCOUNT: &str = "me@example.com";
const CALENDAR: &str = "me@example.com";
const API: &str = "https://api.example.test/calendar/v3";

const CALENDAR_LIST_PAGE_1: &str = include_str!("fixtures/google/calendar_list_page1.json");
const CALENDAR_LIST_PAGE_2: &str = include_str!("fixtures/google/calendar_list_page2.json");
const EVENTS_PAGE_1_TIMED: &str = include_str!("fixtures/google/events_page1_timed.json");
const EVENTS_PAGE_2: &str =
    include_str!("fixtures/google/events_page2_allday_recurring_cancelled.json");
const EVENTS_CANCELLED_STRING: &str =
    include_str!("fixtures/google/events_cancelled_string_original_start.json");

const NEXT_PAGE: &str = "CiAKGjBpNDd2Nmp2Zml2cXRwYjBpOXA";

fn utc(year: i32, month: u8, day: u8, hour: u8, minute: u8) -> i64 {
    epoch_from_civil(&Civil {
        year,
        month,
        day,
        hour,
        minute,
        second: 0,
    })
}

fn midnight(year: i32, month: u8, day: u8) -> i64 {
    utc(year, month, day, 0, 0)
}

/// An event with every optional field empty, ready to be adjusted field by field.
fn event(calendar: &str, id: &str) -> Event {
    Event {
        key: EventKey {
            account: ACCOUNT.to_owned(),
            calendar: calendar.to_owned(),
            id: id.to_owned(),
        },
        uid: String::new(),
        title: String::new(),
        location: String::new(),
        description: String::new(),
        start: 0,
        end: 0,
        all_day: false,
        status: Status::Confirmed,
        response: Response::None,
        busy: true,
        url: String::new(),
    }
}

fn timed_event(calendar: &str) -> Event {
    let mut event = event(calendar, "6r8j2v1q3h9m4k5n7p0s2t4u6v");
    event.uid = "6r8j2v1q3h9m4k5n7p0s2t4u6v@google.com".to_owned();
    event.title = "1:1 with Sam".to_owned();
    event.location = "Zoom".to_owned();
    event.start = utc(2026, 12, 15, 20, 0);
    event.end = utc(2026, 12, 15, 20, 30);
    event.response = Response::Accepted;
    event.url = "https://www.google.com/calendar/event?eid=ZXhhbXBsZQ".to_owned();
    event
}

fn birthday_event(calendar: &str) -> Event {
    let mut event = event(calendar, "adac0ffe1234");
    event.uid = "adac0ffe1234@google.com".to_owned();
    event.title = "Ada's birthday".to_owned();
    event.start = midnight(2026, 12, 24);
    event.end = midnight(2026, 12, 25);
    event.all_day = true;
    event.busy = false;
    event.url = "https://www.google.com/calendar/event?eid=ZXhhbXBsZTI".to_owned();
    event
}

fn weekly_sync_event(calendar: &str) -> Event {
    let mut event = event(calendar, "6r8j2v1q3h9m4k5n7p0s2t4u6v_20261222T200000Z");
    event.uid = "6r8j2v1q3h9m4k5n7p0s2t4u6v@google.com".to_owned();
    event.title = "Weekly sync".to_owned();
    event.location = "Meet".to_owned();
    event.start = utc(2026, 12, 22, 20, 0);
    event.end = utc(2026, 12, 22, 21, 0);
    event.response = Response::Accepted;
    event.url = "https://www.google.com/calendar/event?eid=ZXhhbXBsZTM".to_owned();
    event
}

#[test]
fn calendar_list_pages_skip_deleted_entries_and_pick_the_display_name() {
    let (page_one, next) = google::parse_calendar_list(CALENDAR_LIST_PAGE_1.as_bytes()).unwrap();
    assert_eq!(next.as_deref(), Some(NEXT_PAGE));
    assert_eq!(
        page_one,
        vec![Calendar {
            id: "me@example.com".to_owned(),
            name: "me@example.com".to_owned(),
        }]
    );

    let (page_two, next) = google::parse_calendar_list(CALENDAR_LIST_PAGE_2.as_bytes()).unwrap();
    assert_eq!(next, None);
    assert_eq!(
        page_two,
        vec![
            Calendar {
                id: "en.usa#holiday@group.v.calendar.google.com".to_owned(),
                name: "Holidays in the United States".to_owned(),
            },
            Calendar {
                id: "team@group.calendar.google.com".to_owned(),
                name: "Team (read only)".to_owned(),
            },
            Calendar {
                id: "quiet@group.calendar.google.com".to_owned(),
                name: "quiet@group.calendar.google.com".to_owned(),
            },
        ]
    );
}

#[test]
fn timed_event_fixture_parses_exactly() {
    let (events, next) =
        google::parse_events(ACCOUNT, CALENDAR, EVENTS_PAGE_1_TIMED.as_bytes()).unwrap();
    assert_eq!(next.as_deref(), Some(NEXT_PAGE));
    assert_eq!(events, vec![timed_event(CALENDAR)]);
}

#[test]
fn all_day_recurring_and_cancelled_fixture_parses_exactly() {
    let (events, next) = google::parse_events(ACCOUNT, CALENDAR, EVENTS_PAGE_2.as_bytes()).unwrap();
    assert_eq!(next, None);
    // The cancelled exception has no start, so it is skipped rather than turned into an event.
    assert_eq!(
        events,
        vec![birthday_event(CALENDAR), weekly_sync_event(CALENDAR)]
    );
}

#[test]
fn cancelled_exception_with_a_string_original_start_time_parses_exactly() {
    let (events, next) =
        google::parse_events(ACCOUNT, CALENDAR, EVENTS_CANCELLED_STRING.as_bytes()).unwrap();
    assert_eq!(next, None);
    let mut cancelled = event(CALENDAR, "6r8j2v1q3h9m4k5n7p0s2t4u6v_20270105T200000Z");
    cancelled.title = "Weekly sync".to_owned();
    cancelled.start = utc(2027, 1, 5, 20, 0);
    cancelled.end = utc(2027, 1, 5, 21, 0);
    cancelled.status = Status::Cancelled;
    // The bare deleted row and the row with an unparsable start are both skipped.
    assert_eq!(events, vec![cancelled]);
}

fn endpoints() -> GoogleEndpoints {
    GoogleEndpoints {
        auth: "https://auth.example.test/authorize".to_owned(),
        token: "https://token.example.test/token".to_owned(),
        api: API.to_owned(),
    }
}

fn window() -> Window {
    Window {
        start: midnight(2026, 12, 1),
        end: midnight(2027, 1, 1),
    }
}

fn get(url: &str) -> HttpRequest {
    HttpRequest {
        method: "GET".to_owned(),
        url: url.to_owned(),
        headers: vec![("Authorization".to_owned(), "Bearer test-token".to_owned())],
        body: Vec::new(),
    }
}

fn ok(body: &str) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: Vec::new(),
        body: body.as_bytes().to_vec(),
    }
}

#[test]
fn google_sync_walks_two_calendar_pages_and_two_event_pages_then_lists_its_404_calendar_as_incomplete()
 {
    let second_calendar_page = serde_json::json!({
        "kind": "calendar#calendarList",
        "items": [
            {"kind": "calendar#calendarListEntry", "id": "b@example.com", "summary": "B",
             "accessRole": "reader"}
        ]
    })
    .to_string();
    let mut script = [
        ok(CALENDAR_LIST_PAGE_1),
        ok(&second_calendar_page),
        ok(EVENTS_PAGE_1_TIMED),
        ok(EVENTS_PAGE_2),
        HttpResponse {
            status: 404,
            headers: Vec::new(),
            body: Vec::new(),
        },
    ]
    .into_iter();

    let mut machine = GoogleSync::new(endpoints(), ACCOUNT, "test-token", window());
    let mut seen: Vec<HttpRequest> = Vec::new();
    let fetched = http::drive(&mut machine, &mut |request| {
        seen.push(request);
        script.next().ok_or_else(|| {
            SourceError::Transport("the machine asked for more answers than scripted".to_owned())
        })
    });

    let calendar_list = format!("{API}/users/me/calendarList?maxResults=250");
    let events_a = format!(
        "{API}/calendars/me%40example.com/events?singleEvents=true&showDeleted=false&maxResults=2500\
         &timeMin=2026-12-01T00%3A00%3A00Z&timeMax=2027-01-01T00%3A00%3A00Z"
    );
    let events_b = format!(
        "{API}/calendars/b%40example.com/events?singleEvents=true&showDeleted=false&maxResults=2500\
         &timeMin=2026-12-01T00%3A00%3A00Z&timeMax=2027-01-01T00%3A00%3A00Z"
    );
    assert_eq!(
        seen,
        vec![
            get(&calendar_list),
            get(&format!("{calendar_list}&pageToken={NEXT_PAGE}")),
            get(&events_a),
            get(&format!("{events_a}&pageToken={NEXT_PAGE}")),
            get(&events_b),
        ]
    );

    assert_eq!(
        fetched,
        Ok(Fetched {
            calendars: vec![
                Calendar {
                    id: "me@example.com".to_owned(),
                    name: "me@example.com".to_owned(),
                },
                Calendar {
                    id: "b@example.com".to_owned(),
                    name: "B".to_owned(),
                },
            ],
            incomplete: vec!["b@example.com".to_owned()],
            events: vec![
                timed_event("me@example.com"),
                birthday_event("me@example.com"),
                weekly_sync_event("me@example.com"),
            ],
            warnings: vec!["skipped calendar b@example.com: answered 404".to_owned()],
        })
    );
}

/// Drives a sync to an event page that carries `pageToken=SECRETPAGE`, answered `status`.
fn a_failure_on_a_paged_event_request(status: u16) -> (Vec<HttpRequest>, SourceError) {
    let mut script = [
        ok(r#"{"items":[{"id":"me@example.com"}]}"#),
        ok(r#"{"items":[],"nextPageToken":"SECRETPAGE"}"#),
        HttpResponse {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        },
    ]
    .into_iter();
    let mut machine = GoogleSync::new(endpoints(), ACCOUNT, "test-token", window());
    let mut seen: Vec<HttpRequest> = Vec::new();
    let outcome = http::drive(&mut machine, &mut |request| {
        seen.push(request);
        script.next().ok_or_else(|| {
            SourceError::Transport("the machine asked for more answers than scripted".to_owned())
        })
    });
    (seen, outcome.unwrap_err())
}

#[test]
fn google_sync_failures_name_the_path_and_never_the_page_token() {
    for (status, auth) in [(401, true), (500, false)] {
        let (seen, error) = a_failure_on_a_paged_event_request(status);
        assert!(
            seen.last().unwrap().url.contains("pageToken=SECRETPAGE"),
            "{seen:?}"
        );
        if auth {
            assert!(matches!(&error, SourceError::Auth(_)), "{error:?}");
        } else {
            assert_eq!(
                error,
                SourceError::Http {
                    status,
                    url: format!("{API}/calendars/me%40example.com/events"),
                }
            );
        }
        let text = error.to_string();
        assert!(!text.contains("SECRETPAGE"), "{text}");
        assert!(!text.contains('?'), "{text}");
        assert!(
            text.contains(&format!("{API}/calendars/me%40example.com/events")),
            "{text}"
        );
    }
}

#[test]
fn google_sync_reports_a_401_as_an_auth_error() {
    let mut machine = GoogleSync::new(endpoints(), ACCOUNT, "test-token", window());
    let mut seen: Vec<HttpRequest> = Vec::new();
    let outcome = http::drive(&mut machine, &mut |request| {
        seen.push(request);
        Ok(HttpResponse {
            status: 401,
            headers: Vec::new(),
            body: br#"{"error":{"code":401,"message":"Invalid Credentials"}}"#.to_vec(),
        })
    });
    assert!(matches!(outcome, Err(SourceError::Auth(_))));
    assert_eq!(
        seen,
        vec![get(&format!("{API}/users/me/calendarList?maxResults=250"))]
    );
}
