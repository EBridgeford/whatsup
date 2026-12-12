#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Map, Value, json};
use tear_pbt::prelude::*;
use whatsup_core::event::{Calendar, Event, EventKey, Fetched, Response, Status, Window};
use whatsup_core::google::{self, GoogleEndpoints, GoogleSync};
use whatsup_core::http::{self, HttpResponse, SourceError, percent_encode};
use whatsup_core::time::{days_from_civil, format_date, format_rfc3339_utc, is_valid_date};

const ACCOUNT: &str = "me@example.com";
const CALENDAR: &str = "calendar@example.com";

/// The event fields that Google JSON can carry.
#[derive(Clone, Debug)]
struct Case {
    id: String,
    title: String,
    location: String,
    description: String,
    uid: String,
    url: String,
    start: i64,
    end: i64,
    all_day: bool,
    status: Status,
    response: Response,
    busy: bool,
}

fn text() -> Gen<String> {
    gens::one_of([
        gens::constant_from([
            "\"quoted\"",
            "café ☕",
            "naïve — dash",
            "🎉 party",
            "line\nbreak",
            "tab\there",
            "back\\slash",
            "comma, semicolon; equals=",
        ])
        .map(str::to_owned),
        gens::string().max_len(16),
    ])
}

fn status_gen() -> Gen<Status> {
    gens::constant_from([Status::Confirmed, Status::Tentative, Status::Cancelled])
}

fn response_gen() -> Gen<Response> {
    gens::constant_from([
        Response::None,
        Response::NeedsAction,
        Response::Accepted,
        Response::Tentative,
        Response::Declined,
    ])
}

fn case_gen() -> Gen<Case> {
    // Whole days from 2000-01-01; 36_000 keeps every generated date well inside 2000..2100.
    let day_2000 = days_from_civil(2000, 1, 1);
    let head = gens::tuple((gens::string().max_len(12), text(), text(), text()));
    let middle = gens::tuple((
        gens::alphanumeric().max_len(12),
        gens::ascii().max_len(24),
        gens::i64_range(0..=36_000),
        gens::i64_range(0..=86_399),
    ));
    let tail = gens::tuple((
        gens::bool(),
        gens::i64_range(0..=3),
        gens::i64_range(0..=7_200),
        status_gen(),
        response_gen(),
        gens::bool(),
    ));
    gens::tuple((head, middle, tail)).map(
        move |((id, title, location, description), (uid, url, offset, seconds), tail)| {
            let (all_day, days, extra, status, response, busy) = tail;
            let day_start = (day_2000 + offset) * 86_400;
            let (start, end) = if all_day {
                (day_start, day_start + days * 86_400)
            } else {
                let start = day_start + seconds;
                (start, start + extra)
            };
            Case {
                id,
                title,
                location,
                description,
                uid,
                url,
                start,
                end,
                all_day,
                status,
                response,
                busy,
            }
        },
    )
}

fn event_of(case: &Case, account: &str, calendar: &str) -> Event {
    Event {
        key: EventKey {
            account: account.to_owned(),
            calendar: calendar.to_owned(),
            id: case.id.clone(),
        },
        uid: case.uid.clone(),
        title: case.title.clone(),
        location: case.location.clone(),
        description: case.description.clone(),
        start: case.start,
        end: case.end,
        all_day: case.all_day,
        status: case.status,
        response: case.response,
        busy: case.busy,
        url: case.url.clone(),
    }
}

fn google_response_status(response: Response) -> &'static str {
    match response {
        Response::None => "none",
        Response::NeedsAction => "needsAction",
        Response::Accepted => "accepted",
        Response::Tentative => "tentative",
        Response::Declined => "declined",
    }
}

/// Serialises an `Event` the way `events.list` documents it.
fn google_json(event: &Event) -> Value {
    let mut item = Map::new();
    item.insert("kind".to_owned(), json!("calendar#event"));
    item.insert("id".to_owned(), json!(event.key.id));
    item.insert("status".to_owned(), json!(event.status.as_str()));
    item.insert("summary".to_owned(), json!(event.title));
    item.insert("location".to_owned(), json!(event.location));
    item.insert("description".to_owned(), json!(event.description));
    item.insert("iCalUID".to_owned(), json!(event.uid));
    item.insert("htmlLink".to_owned(), json!(event.url));
    if event.all_day {
        item.insert(
            "start".to_owned(),
            json!({"date": format_date(event.start)}),
        );
        item.insert("end".to_owned(), json!({"date": format_date(event.end)}));
    } else {
        item.insert(
            "start".to_owned(),
            json!({"dateTime": format_rfc3339_utc(event.start), "timeZone": "America/Chicago"}),
        );
        item.insert(
            "end".to_owned(),
            json!({"dateTime": format_rfc3339_utc(event.end), "timeZone": "America/Chicago"}),
        );
    }
    item.insert(
        "transparency".to_owned(),
        json!(if event.busy { "opaque" } else { "transparent" }),
    );
    if event.response != Response::None {
        item.insert(
            "attendees".to_owned(),
            json!([
                {"email": ACCOUNT, "self": true, "organizer": true,
                 "responseStatus": google_response_status(event.response)}
            ]),
        );
    }
    Value::Object(item)
}

fn response_json(body: Value) -> HttpResponse {
    HttpResponse {
        status: 200,
        headers: Vec::new(),
        body: serde_json::to_vec(&body).unwrap(),
    }
}

#[test]
fn events_round_trip_through_google_json() {
    property(gens::vec(case_gen(), 0..=6), |_cx, cases| {
        let events: Vec<Event> = cases
            .iter()
            .map(|case| event_of(case, ACCOUNT, CALENDAR))
            .collect();
        let items: Vec<Value> = events.iter().map(google_json).collect();
        let body = serde_json::to_vec(&json!({
            "kind": "calendar#events",
            "summary": CALENDAR,
            "items": items,
        }))
        .unwrap();
        let (parsed, next) = google::parse_events(ACCOUNT, CALENDAR, &body).unwrap();
        assert_eq!(next, None);
        assert_eq!(parsed, events);
    })
    .failure_dir("none")
    .check();
}

fn json_tree() -> Gen<Value> {
    let base = gens::one_of([
        gens::constant(Value::Null),
        gens::bool().map(Value::Bool),
        gens::i64_range(-1_000_000..=1_000_000).map(|number| Value::Number(number.into())),
        gens::string().max_len(12).map(Value::String),
    ]);
    gens::recursive(base, |inner| {
        gens::one_of([
            gens::vec(inner.clone(), 0..=3).map(Value::Array),
            gens::btree_map(gens::string().max_len(8), inner, 0..=3)
                .map(|map| Value::Object(map.into_iter().collect())),
        ])
    })
    .max_depth(3)
}

#[test]
fn parsers_never_panic_on_arbitrary_bytes() {
    property(gens::bytes(), |_cx, bytes| {
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let _events = google::parse_events(ACCOUNT, CALENDAR, &bytes);
        let _calendars = google::parse_calendar_list(&bytes);
        let _client = google::parse_client_file(&text);
        let _callback = google::parse_callback(&text, "state");
        let _token = google::parse_token_response(&HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: bytes.clone(),
        });
    })
    .failure_dir("none")
    .check();
}

#[test]
fn parsers_never_panic_on_arbitrary_json() {
    property(json_tree(), |_cx, tree| {
        let body = serde_json::to_vec(&tree).unwrap();
        let text = serde_json::to_string(&tree).unwrap();
        let _events = google::parse_events(ACCOUNT, CALENDAR, &body);
        let _calendars = google::parse_calendar_list(&body);
        let _client = google::parse_client_file(&text);
        let _token = google::parse_token_response(&HttpResponse {
            status: 200,
            headers: Vec::new(),
            body: body.clone(),
        });
        let _failed_token = google::parse_token_response(&HttpResponse {
            status: 400,
            headers: Vec::new(),
            body,
        });
    })
    .failure_dir("none")
    .check();
}

#[test]
fn callback_returns_the_code_for_the_matching_state() {
    property(
        gens::tuple((gens::string().max_len(24), gens::string().max_len(24))),
        |_cx, (state, code)| {
            let target = format!(
                "/?state={}&code={}",
                percent_encode(&state),
                percent_encode(&code)
            );
            assert_eq!(google::parse_callback(&target, &state), Ok(code));
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn callback_rejects_a_different_state() {
    property(
        gens::tuple((
            gens::string().max_len(24),
            gens::string().max_len(24),
            gens::string().max_len(24),
        ))
        .filter(|(state, other, _)| state != other),
        |_cx, (state, other, code)| {
            let target = format!(
                "/?state={}&code={}",
                percent_encode(&state),
                percent_encode(&code)
            );
            assert!(matches!(
                google::parse_callback(&target, &other),
                Err(SourceError::Auth(_))
            ));
        },
    )
    .failure_dir("none")
    .check();
}

fn calendar_entry() -> Gen<(String, String)> {
    gens::tuple((gens::string().max_len(10), gens::string().max_len(10)))
}

#[test]
fn google_sync_visits_every_calendar_page_and_event_page_in_order() {
    let calendar_pages = gens::vec(gens::vec(calendar_entry(), 0..=2), 1..=3);
    let cases_gen = calendar_pages.flat_map(|pages| {
        let calendar_count: usize = pages.iter().map(Vec::len).sum();
        let page_gen = gens::vec(gens::vec(case_gen(), 0..=2), 1..=3);
        let calendar_pages = pages.clone();
        gens::vec(page_gen, calendar_count)
            .map(move |event_pages| (calendar_pages.clone(), event_pages))
    });
    property(cases_gen, |_cx, (calendar_pages, event_pages)| {
        let flat_calendars: Vec<(String, String)> =
            calendar_pages.iter().flatten().cloned().collect();
        assert_eq!(flat_calendars.len(), event_pages.len());

        let mut responses: Vec<HttpResponse> = Vec::new();
        for (index, page) in calendar_pages.iter().enumerate() {
            let items: Vec<Value> = page
                .iter()
                .map(|(id, name)| json!({"id": id, "summary": name}))
                .collect();
            let mut body = Map::new();
            body.insert("items".to_owned(), Value::Array(items));
            if index + 1 < calendar_pages.len() {
                body.insert(
                    "nextPageToken".to_owned(),
                    Value::String(format!("calendar-page-{index}")),
                );
            }
            responses.push(response_json(Value::Object(body)));
        }

        let mut expected_events: Vec<Event> = Vec::new();
        for (calendar, pages) in flat_calendars.iter().zip(event_pages.iter()) {
            for (index, page) in pages.iter().enumerate() {
                let mut items: Vec<Value> = Vec::new();
                for case in page {
                    let event = event_of(case, ACCOUNT, &calendar.0);
                    items.push(google_json(&event));
                    expected_events.push(event);
                }
                let mut body = Map::new();
                body.insert("items".to_owned(), Value::Array(items));
                if index + 1 < pages.len() {
                    body.insert(
                        "nextPageToken".to_owned(),
                        Value::String(format!("event-page-{index}")),
                    );
                }
                responses.push(response_json(Value::Object(body)));
            }
        }

        let expected_requests =
            calendar_pages.len() + event_pages.iter().map(Vec::len).sum::<usize>();
        let expected_calendars: Vec<Calendar> = flat_calendars
            .iter()
            .map(|(id, name)| Calendar {
                id: id.clone(),
                name: name.clone(),
            })
            .collect();
        assert!(
            expected_events
                .iter()
                .all(|event| is_valid_date_epoch(event.start))
        );

        let endpoints = GoogleEndpoints {
            auth: "https://auth.example.test/authorize".to_owned(),
            token: "https://token.example.test/token".to_owned(),
            api: "https://api.example.test/calendar/v3".to_owned(),
        };
        let window = Window {
            start: days_from_civil(2026, 12, 1) * 86_400,
            end: days_from_civil(2027, 1, 1) * 86_400,
        };
        let mut machine = GoogleSync::new(endpoints, ACCOUNT, "token", window);
        let mut script = responses.into_iter();
        let mut requests = 0usize;
        let outcome = http::drive(&mut machine, &mut |_request| {
            requests += 1;
            script.next().ok_or_else(|| {
                SourceError::Transport(
                    "the machine asked for more answers than scripted".to_owned(),
                )
            })
        });

        assert_eq!(requests, expected_requests);
        assert_eq!(
            outcome,
            Ok(Fetched {
                calendars: expected_calendars,
                incomplete: Vec::new(),
                events: expected_events,
                warnings: Vec::new(),
            })
        );
    })
    .failure_dir("none")
    .check();
}

/// A token endpoint failure says the status and, at most, a fixed RFC 6749 code: no value
/// that came from the endpoint. Both strings carry a marker nobody's fixed code can be.
#[test]
fn token_endpoint_failures_never_repeat_upstream_text() {
    let body_gen = gens::tuple((
        gens::i64_range(400..=599),
        gens::string().max_len(24),
        gens::string().max_len(24),
    ));
    property(body_gen, |_cx, (status, error, description)| {
        let status = u16::try_from(status).unwrap();
        let error = format!("MARKER-{error}");
        let description = format!("MARKER-{description}");
        let body = serde_json::to_vec(&json!({
            "error": error,
            "error_description": description,
        }))
        .unwrap();
        let outcome = google::parse_token_response(&HttpResponse {
            status,
            headers: Vec::new(),
            body,
        });
        let failure = outcome.expect_err("a non-2xx answer is never a token");
        let text = failure.to_string();
        assert!(!text.contains("MARKER-"), "{status}: {text}");
        assert!(!text.contains(&error), "{status}: {text}");
        assert!(!text.contains(&description), "{status}: {text}");
        assert!(text.contains(&status.to_string()), "{status}: {text}");
    })
    .failure_dir("none")
    .check();
}

/// All events are generated from real dates, so the all-day encoding always round-trips.
fn is_valid_date_epoch(epoch: i64) -> bool {
    let days = epoch.div_euclid(86_400);
    let (year, month, day) = whatsup_core::time::civil_from_days(days);
    is_valid_date(year, month, day)
}
