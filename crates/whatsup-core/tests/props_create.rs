#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use tear_pbt::prelude::*;
use whatsup_core::create::{self, CaldavCreate, Created, GoogleCreate, as_event, google_body, ics};
use whatsup_core::event::NewEvent;
use whatsup_core::google::{self, GoogleEndpoints};
use whatsup_core::http::{self, HttpResponse, Machine, SourceError};
use whatsup_core::ical::{self, NoZones};
use whatsup_core::time::days_from_civil;

const ACCOUNT: &str = "me@example.com";

/// Text that Google JSON and iCalendar both carry: quotes, escapes, commas and non-ASCII.
///
/// Control characters other than LF and HTAB are left out: iCalendar escaping turns line
/// breaks into `\n` and drops the rest, so they would not read back identically.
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
            " leading and trailing ",
        ])
        .map(str::to_owned),
        gens::string().max_len(24),
    ])
    .filter(|s| !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t'))
}

fn calendar() -> Gen<String> {
    gens::one_of([
        gens::constant_from([
            "family@group.calendar.google.com",
            "team@group.calendar.google.com",
            "/dav/calendars/user/me/Default/",
            "/dav/calendars/user/me/Default",
            "primary",
        ])
        .map(str::to_owned),
        gens::alphanumeric().max_len(24).filter(|id| !id.is_empty()),
    ])
}

/// Whole days from 2000-01-01; 36_000 keeps every generated date well inside 2000..2100.
fn new_event_gen() -> Gen<NewEvent> {
    let day_2000 = days_from_civil(2000, 1, 1);
    let head = gens::tuple((calendar(), text(), text(), text()));
    let middle = gens::tuple((
        gens::i64_range(0..=36_000),
        gens::i64_range(0..=86_399),
        gens::i64_range(1..=30),
        gens::i64_range(0..=7_200),
    ));
    gens::tuple((head, middle, gens::bool())).map(
        move |(
            (calendar, title, location, description),
            (offset, seconds, days, extra),
            all_day,
        )| {
            let day_start = (day_2000 + offset) * 86_400;
            let (start, end) = if all_day {
                (day_start, day_start + days * 86_400)
            } else {
                let start = day_start + seconds;
                (start, start + extra)
            };
            NewEvent {
                calendar,
                title,
                location,
                description,
                start,
                end,
                all_day,
            }
        },
    )
}

fn created_that_passes_check() -> Gen<NewEvent> {
    new_event_gen().filter(|new| create::check(new).is_ok())
}

#[test]
fn a_google_body_reads_back_as_the_created_event() {
    property(created_that_passes_check(), |_cx, new| {
        let body: Value = serde_json::from_slice(&google_body(&new)).unwrap();
        let page = serde_json::to_vec(&json!({"items": [body]})).unwrap();
        let (events, next) = google::parse_events(ACCOUNT, &new.calendar, &page).unwrap();
        assert_eq!(next, None);
        assert_eq!(events, vec![as_event(ACCOUNT, &new, "")]);
    })
    .failure_dir("none")
    .check();
}

#[test]
fn an_ics_reads_back_as_the_created_event() {
    property(
        gens::tuple((
            created_that_passes_check(),
            gens::i64_range(0..=4_000_000_000),
        )),
        |_cx, (new, dtstamp)| {
            let text = ics(&new, dtstamp);
            let (events, warnings) = ical::parse_events(ACCOUNT, &new.calendar, &text, &NoZones);
            assert_eq!(warnings, Vec::<String>::new());
            let expected = as_event(ACCOUNT, &new, &create::event_id(&new));
            assert_eq!(events, vec![expected]);
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn an_event_id_is_sixty_four_lowercase_hex_characters_and_deterministic() {
    property(new_event_gen(), |_cx, new| {
        let id = create::event_id(&new);
        assert_eq!(id.len(), 64, "{id}");
        assert!(
            id.bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
            "{id}"
        );
        assert_eq!(create::event_id(&new.clone()), id);

        let mut changed = new.clone();
        changed.calendar.push('x');
        assert_ne!(create::event_id(&changed), id);

        let mut changed = new.clone();
        changed.title.push('x');
        assert_ne!(create::event_id(&changed), id);

        let mut changed = new.clone();
        changed.start += 1;
        assert_ne!(create::event_id(&changed), id);

        let mut changed = new.clone();
        changed.end += 86_400;
        assert_ne!(create::event_id(&changed), id);
    })
    .failure_dir("none")
    .check();
}

#[test]
fn every_ics_line_is_at_most_seventy_five_octets_and_ends_crlf() {
    property(
        gens::tuple((new_event_gen(), gens::i64_range(0..=4_000_000_000))),
        |_cx, (new, dtstamp)| {
            let text = ics(&new, dtstamp);
            assert!(text.ends_with("\r\n"), "{text:?}");
            let mut parts: Vec<&str> = text.split("\r\n").collect();
            assert_eq!(parts.pop(), Some(""));
            for line in parts {
                assert!(line.len() <= 75, "line is {} octets: {line:?}", line.len());
                assert!(!line.contains('\n'), "{line:?}");
            }
        },
    )
    .failure_dir("none")
    .check();
}

/// Runs a one-request create against `answer` and reports how many requests it made.
fn requests_for<M: Machine<Output = Created>>(mut machine: M, answer: HttpResponse) -> usize {
    let mut requests = 0usize;
    let mut script = Some(answer);
    let _outcome = http::drive(&mut machine, &mut |_request| {
        requests += 1;
        script.take().ok_or_else(|| {
            SourceError::Transport("the create asked for more than one answer".to_owned())
        })
    });
    requests
}

fn endpoints() -> GoogleEndpoints {
    GoogleEndpoints {
        auth: "https://auth.example.test/authorize".to_owned(),
        token: "https://token.example.test/token".to_owned(),
        api: "https://api.example.test/calendar/v3".to_owned(),
    }
}

#[test]
fn both_creates_send_exactly_one_request_for_any_answer() {
    property(
        gens::tuple((gens::i64_range(100..=599), gens::bytes())),
        |_cx, (status, body)| {
            let status = u16::try_from(status).unwrap();
            let answer = HttpResponse {
                status,
                headers: Vec::new(),
                body,
            };
            let google_new = NewEvent {
                calendar: "calendar@example.com".to_owned(),
                title: "Lunch".to_owned(),
                location: String::new(),
                description: String::new(),
                start: 0,
                end: 3_600,
                all_day: false,
            };
            let caldav_new = NewEvent {
                calendar: "/dav/calendars/user/me/Default/".to_owned(),
                ..google_new.clone()
            };
            assert_eq!(
                requests_for(
                    GoogleCreate::new(endpoints(), ACCOUNT, "token", google_new),
                    answer.clone()
                ),
                1
            );
            assert_eq!(
                requests_for(
                    CaldavCreate::new(
                        "https://caldav.example.test/",
                        ACCOUNT,
                        "me",
                        "hunter2",
                        caldav_new,
                        0
                    ),
                    answer
                ),
                1
            );
        },
    )
    .failure_dir("none")
    .check();
}
