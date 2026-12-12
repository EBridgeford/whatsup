#![allow(clippy::unwrap_used, clippy::expect_used)]

use whatsup_core::caldav::{
    CaldavSync, DavProp, basic_auth, calendar_query_body, parse_multistatus,
    propfind_calendars_body, propfind_home_body, propfind_principal_body,
};
use whatsup_core::event::{Calendar, Event, EventKey, Fetched, Response, Status, Window};
use whatsup_core::http::{self, HttpRequest, HttpResponse, Machine, SourceError};
use whatsup_core::ical::{self, NoZones, ZoneResolver};
use whatsup_core::time::{Civil, epoch_from_civil, parse_rfc3339};

const PRINCIPAL: &str = include_str!("fixtures/caldav/propfind_principal.xml");
const HOME: &str = include_str!("fixtures/caldav/propfind_home.xml");
const CALENDARS: &str = include_str!("fixtures/caldav/propfind_calendars.xml");
const QUERY_DEFAULT: &str = include_str!("fixtures/caldav/query_default.xml");
const QUERY_PERSONAL: &str = include_str!("fixtures/caldav/query_personal.xml");
const QUERY_422: &str = include_str!("fixtures/caldav/query_422.xml");
const UNEXPANDED: &str = include_str!("fixtures/caldav/resource_unexpanded.ics");

const BASE: &str = "https://caldav.example.com/";
const USER: &str = "kittens@example.com";
const PASSWORD: &str = "app-password";
const ACCOUNT: &str = "caldav";

const UID_WEEKLY: &str = "add65fb2-ebdb-455b-b346-8c8673064b27";
const UID_BIRTHDAY: &str = "9b2f0c1e-5a4d-4e77-9c1b-2f8e6d0a3c11";
const UID_DENTIST: &str = "6d0a3f8b-2c1e-4a7b-9f10-111213141516";
const UID_EXPAND_LIMIT: &str = "e7c1a0d4-1111-2222-3333-444455556666";

const DEFAULT_ID: &str = "/dav/calendars/user/kittens@example.com/Default";
const PERSONAL_ID: &str = "/dav/calendars/user/kittens@example.com/Personal";

/// The window the scripted sync runs for: December 2026.
fn december() -> Window {
    Window {
        start: at("2026-12-01T00:00:00Z"),
        end: at("2027-01-01T00:00:00Z"),
    }
}

fn at(text: &str) -> i64 {
    parse_rfc3339(text).unwrap()
}

fn answer(status: u16, body: &str) -> HttpResponse {
    HttpResponse {
        status,
        headers: Vec::new(),
        body: body.as_bytes().to_vec(),
    }
}

fn calendar_data(body: &str) -> Vec<String> {
    parse_multistatus(body.as_bytes())
        .unwrap()
        .into_iter()
        .flat_map(|response| response.props)
        .filter_map(|prop| match prop {
            DavProp::CalendarData(text) => Some(text),
            _ => None,
        })
        .collect()
}

fn base_event(calendar: &str, uid: &str, start: i64) -> Event {
    Event {
        key: EventKey {
            account: ACCOUNT.to_owned(),
            calendar: calendar.to_owned(),
            id: uid.to_owned(),
        },
        uid: uid.to_owned(),
        title: String::new(),
        location: String::new(),
        description: String::new(),
        start,
        end: start,
        all_day: false,
        status: Status::Confirmed,
        response: Response::None,
        busy: true,
        url: String::new(),
    }
}

fn timed(calendar: &str, uid: &str, start: &str, end: &str, title: &str) -> Event {
    let mut event = base_event(calendar, uid, at(start));
    event.end = at(end);
    event.title = title.to_owned();
    event
}

fn as_instance(mut event: Event, recurrence_id: &str) -> Event {
    event.key.id = format!("{}#{recurrence_id}", event.uid);
    event
}

/// The four weekly instances of the expanded fixture, in document order.
fn weekly_instances() -> Vec<Event> {
    vec![
        timed(
            DEFAULT_ID,
            UID_WEEKLY,
            "2026-12-15T20:00:00Z",
            "2026-12-15T21:00:00Z",
            "Weekly sync",
        ),
        as_instance(
            timed(
                DEFAULT_ID,
                UID_WEEKLY,
                "2026-12-16T20:00:00Z",
                "2026-12-16T21:00:00Z",
                "Weekly sync",
            ),
            "20261216T200000Z",
        ),
        as_instance(
            timed(
                DEFAULT_ID,
                UID_WEEKLY,
                "2026-12-17T21:30:00Z",
                "2026-12-17T22:30:00Z",
                "Weekly sync (moved)",
            ),
            "20261217T200000Z",
        ),
        {
            let mut cancelled = as_instance(
                timed(
                    DEFAULT_ID,
                    UID_WEEKLY,
                    "2026-12-18T20:00:00Z",
                    "2026-12-18T21:00:00Z",
                    "Weekly sync",
                ),
                "20261218T200000Z",
            );
            cancelled.status = Status::Cancelled;
            cancelled
        },
    ]
}

fn birthday() -> Event {
    let mut event = base_event(DEFAULT_ID, UID_BIRTHDAY, at("2026-12-24T00:00:00Z"));
    event.end = at("2026-12-25T00:00:00Z");
    event.title = "Ada's birthday".to_owned();
    event.all_day = true;
    event.busy = false;
    event
}

fn dentist() -> Event {
    let mut event = timed(
        PERSONAL_ID,
        UID_DENTIST,
        "2026-12-20T15:00:00Z",
        "2026-12-20T16:00:00Z",
        "Dentist",
    );
    event.location = "12 Oak Street".to_owned();
    event
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn body_text(request: &HttpRequest) -> String {
    String::from_utf8(request.body.clone()).unwrap()
}

/// A fixed-offset stand-in for America/Chicago in December (CST, UTC-6).
struct Central;

impl ZoneResolver for Central {
    fn to_epoch(&self, tzid: &str, civil: &Civil) -> Option<i64> {
        (tzid == "America/Chicago").then(|| epoch_from_civil(civil) + 6 * 3_600)
    }
}

#[test]
fn f41_expanded_default_resource_has_four_instances() {
    let responses = parse_multistatus(QUERY_DEFAULT.as_bytes()).unwrap();
    assert_eq!(responses.len(), 2);
    assert!(responses.iter().all(|response| response.status_ok));
    assert!(
        responses[0]
            .href
            .ends_with("add65fb2-ebdb-455b-b346-8c8673064b27.ics")
    );

    let data = calendar_data(QUERY_DEFAULT);
    assert_eq!(data.len(), 2);
    let (events, warnings) = ical::parse_events(ACCOUNT, DEFAULT_ID, &data[0], &NoZones);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(events, weekly_instances());
}

#[test]
fn f41_all_day_instance_is_a_floating_date() {
    let data = calendar_data(QUERY_DEFAULT);
    let (events, warnings) = ical::parse_events(ACCOUNT, DEFAULT_ID, &data[1], &NoZones);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(events, vec![birthday()]);
}

#[test]
fn f42_unexpanded_resource_resolves_tzid() {
    let (events, warnings) = ical::parse_events(ACCOUNT, DEFAULT_ID, UNEXPANDED, &Central);
    let expected_master = timed(
        DEFAULT_ID,
        UID_WEEKLY,
        "2026-12-15T20:00:00Z",
        "2026-12-15T21:00:00Z",
        "Weekly sync",
    );
    let expected_override = as_instance(
        timed(
            DEFAULT_ID,
            UID_WEEKLY,
            "2026-12-22T22:30:00Z",
            "2026-12-22T23:30:00Z",
            "Weekly sync (moved)",
        ),
        "20261222T140000",
    );
    assert_eq!(events, vec![expected_master, expected_override]);
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].contains("RRULE"), "{warnings:?}");
}

#[test]
fn f42_unknown_time_zone_skips_and_warns() {
    let (events, warnings) = ical::parse_events(ACCOUNT, DEFAULT_ID, UNEXPANDED, &NoZones);
    assert!(events.is_empty());
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[0].contains("America/Chicago"), "{warnings:?}");
    assert!(warnings[1].contains("America/Chicago"), "{warnings:?}");
}

#[test]
fn f43_expansion_limit_is_not_status_ok() {
    let responses = parse_multistatus(QUERY_422.as_bytes()).unwrap();
    assert_eq!(responses.len(), 1);
    let response = &responses[0];
    assert!(response.href.ends_with(&format!("{UID_EXPAND_LIMIT}.ics")));
    assert!(!response.status_ok);
    assert_eq!(response.props, vec![DavProp::CalendarData(String::new())]);
}

/// Runs a whole sync against scripted answers, returning the requests it made.
fn run_script(
    answers: Vec<HttpResponse>,
) -> (
    Result<whatsup_core::event::Fetched, SourceError>,
    Vec<HttpRequest>,
) {
    let mut machine = CaldavSync::new(BASE, ACCOUNT, USER, PASSWORD, december(), Box::new(NoZones));
    let mut answers = answers.into_iter();
    let mut requests = Vec::new();
    let mut send = |request: HttpRequest| {
        requests.push(request);
        answers
            .next()
            .ok_or_else(|| SourceError::Transport("ran out of scripted answers".to_owned()))
    };
    let output = http::drive(&mut machine, &mut send);
    drop(send);
    (output, requests)
}

fn discovery() -> Vec<HttpResponse> {
    vec![
        answer(207, PRINCIPAL),
        answer(207, HOME),
        answer(207, CALENDARS),
    ]
}

/// `PRINCIPAL` with its principal href replaced by `href`.
fn principal_href(href: &str) -> String {
    PRINCIPAL.replace("/dav/principals/user/kittens@example.com/", href)
}

/// `HOME` with its home-set href replaced by `href`.
fn home_href(href: &str) -> String {
    HOME.replace("/dav/calendars/user/kittens@example.com/", href)
}

/// Asserts the sync stopped with a refusal naming `needle` and without the sign-in.
fn assert_refused(output: &Result<Fetched, SourceError>, needle: &str) {
    match output {
        Err(SourceError::Refused(sentence)) => {
            assert!(sentence.contains(needle), "{sentence}");
            assert!(
                !sentence.contains(&basic_auth(USER, PASSWORD)),
                "the refusal carries the sign-in: {sentence}"
            );
        }
        other => panic!("expected Refused, got {other:?}"),
    }
}

#[test]
fn scripted_sync_discovers_two_calendars() {
    let mut answers = discovery();
    answers.push(answer(207, QUERY_DEFAULT));
    answers.push(answer(207, QUERY_PERSONAL));
    let (output, requests) = run_script(answers);
    let fetched = output.unwrap();

    assert_eq!(
        requests
            .iter()
            .map(|request| request.method.as_str())
            .collect::<Vec<_>>(),
        vec!["PROPFIND", "PROPFIND", "PROPFIND", "REPORT", "REPORT"]
    );
    let principal = format!("{BASE}dav/principals/user/{USER}/");
    let home = format!("{BASE}dav/calendars/user/{USER}/");
    assert_eq!(requests[0].url, BASE);
    assert_eq!(header(&requests[0], "Depth"), Some("0"));
    assert_eq!(body_text(&requests[0]), propfind_principal_body());
    assert_eq!(requests[1].url, principal);
    assert_eq!(header(&requests[1], "Depth"), Some("0"));
    assert_eq!(body_text(&requests[1]), propfind_home_body());
    assert_eq!(requests[2].url, home);
    assert_eq!(header(&requests[2], "Depth"), Some("1"));
    assert_eq!(body_text(&requests[2]), propfind_calendars_body());
    assert_eq!(requests[3].url, format!("{home}Default/"));
    assert_eq!(header(&requests[3], "Depth"), Some("1"));
    assert_eq!(body_text(&requests[3]), calendar_query_body(december()));
    assert_eq!(requests[4].url, format!("{home}Personal/"));
    assert_eq!(header(&requests[4], "Depth"), Some("1"));
    assert_eq!(body_text(&requests[4]), calendar_query_body(december()));
    let auth = basic_auth(USER, PASSWORD);
    for request in &requests {
        assert_eq!(header(request, "Authorization"), Some(auth.as_str()));
        assert_eq!(
            header(request, "Content-Type"),
            Some("application/xml; charset=utf-8")
        );
    }

    assert_eq!(
        fetched.calendars,
        vec![
            Calendar {
                id: DEFAULT_ID.to_owned(),
                name: "Default".to_owned(),
            },
            Calendar {
                id: PERSONAL_ID.to_owned(),
                name: "Personal".to_owned(),
            },
        ]
    );
    let mut expected = weekly_instances();
    expected.push(birthday());
    expected.push(dentist());
    assert_eq!(fetched.events, expected);
    assert!(fetched.warnings.is_empty(), "{:?}", fetched.warnings);
}

#[test]
fn scripted_sync_needs_sign_in_on_401() {
    let (output, requests) = run_script(vec![answer(401, "")]);
    assert!(matches!(output, Err(SourceError::Auth(_))), "{output:?}");
    assert_eq!(requests.len(), 1);
}

#[test]
fn scripted_sync_fails_on_other_statuses() {
    let (output, _requests) = run_script(vec![answer(500, "")]);
    assert!(
        matches!(output, Err(SourceError::Http { status: 500, .. })),
        "{output:?}"
    );
}

#[test]
fn scripted_sync_reports_a_missing_principal() {
    let (output, _requests) = run_script(vec![answer(207, "<D:multistatus xmlns:D=\"DAV:\"/>")]);
    match output {
        Err(SourceError::Malformed(message)) => {
            assert!(message.contains("current-user-principal"), "{message}")
        }
        other => panic!("expected Malformed, got {other:?}"),
    }
}

#[test]
fn scripted_sync_warns_when_the_server_cannot_expand_a_resource() {
    let mut answers = discovery();
    answers.push(answer(207, QUERY_422));
    answers.push(answer(207, QUERY_PERSONAL));
    let (output, _requests) = run_script(answers);
    let fetched = output.unwrap();
    assert_eq!(fetched.calendars.len(), 2);
    assert_eq!(
        fetched.incomplete,
        vec![DEFAULT_ID.to_owned()],
        "the calendar with the unexpandable resource is listed but incomplete"
    );
    assert_eq!(fetched.events, vec![dentist()]);
    assert_eq!(fetched.warnings.len(), 1, "{:?}", fetched.warnings);
    let warning = &fetched.warnings[0];
    assert!(warning.contains(UID_EXPAND_LIMIT), "{warning}");
    assert!(warning.contains("could not expand"), "{warning}");
}

#[test]
fn scripted_sync_keeps_a_calendar_whose_report_was_refused_but_marks_it_incomplete() {
    let mut answers = discovery();
    answers.push(answer(403, ""));
    answers.push(answer(207, QUERY_PERSONAL));
    let (output, requests) = run_script(answers);
    let fetched = output.unwrap();
    assert_eq!(requests.len(), 5, "the other calendar is still queried");
    assert_eq!(fetched.calendars.len(), 2);
    assert_eq!(fetched.incomplete, vec![DEFAULT_ID.to_owned()]);
    assert_eq!(fetched.events, vec![dentist()]);
    assert_eq!(fetched.warnings.len(), 1, "{:?}", fetched.warnings);
    let warning = &fetched.warnings[0];
    assert!(warning.contains(DEFAULT_ID), "{warning}");
    assert!(warning.contains("403"), "{warning}");
}

#[test]
fn parse_multistatus_understands_absolute_url_hrefs() {
    let body = format!(
        "<D:multistatus xmlns:D=\"DAV:\"><D:response>\
         <D:href>{BASE}dav/calendars/user/kittens%40example.com/Default/</D:href>\
         <D:propstat><D:prop><D:displayname>Default</D:displayname></D:prop>\
         <D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response></D:multistatus>"
    );
    let responses = parse_multistatus(body.as_bytes()).unwrap();
    assert_eq!(responses.len(), 1);
    assert_eq!(
        whatsup_core::caldav::resolve_href(BASE, &responses[0].href),
        format!("{BASE}dav/calendars/user/kittens%40example.com/Default/")
    );
}

#[test]
fn scripted_sync_accepts_absolute_url_hrefs() {
    let principal = PRINCIPAL.replace(
        "/dav/principals/user/kittens@example.com/",
        &format!("{BASE}dav/principals/user/kittens@example.com/"),
    );
    let home = HOME.replace(
        "/dav/calendars/user/kittens@example.com/",
        &format!("{BASE}dav/calendars/user/kittens@example.com/"),
    );
    let calendars = CALENDARS.replace(
        "/dav/calendars/user/kittens@example.com/",
        &format!("{BASE}dav/calendars/user/kittens@example.com/"),
    );
    let mut answers = vec![
        answer(207, &principal),
        answer(207, &home),
        answer(207, &calendars),
    ];
    answers.push(answer(207, QUERY_DEFAULT));
    answers.push(answer(207, QUERY_PERSONAL));
    let (output, requests) = run_script(answers);
    let fetched = output.unwrap();
    let directory = format!("{BASE}dav/calendars/user/{USER}/");
    assert_eq!(requests[0].url, BASE);
    assert_eq!(
        requests[1].url,
        format!("{BASE}dav/principals/user/{USER}/")
    );
    assert_eq!(requests[2].url, directory);
    assert_eq!(requests[3].url, format!("{directory}Default/"));
    assert_eq!(requests[4].url, format!("{directory}Personal/"));
    assert_eq!(fetched.calendars.len(), 2);
    assert_eq!(fetched.calendars[0].id, DEFAULT_ID);
    assert_eq!(fetched.events.len(), 6);
}

#[test]
fn percent_encoded_calendar_hrefs_keep_the_request_and_decode_the_id() {
    let calendars = CALENDARS.replace("/Default/", "/My%20Calendar/");
    let mut answers = vec![
        answer(207, PRINCIPAL),
        answer(207, HOME),
        answer(207, &calendars),
    ];
    answers.push(answer(207, QUERY_DEFAULT));
    answers.push(answer(207, QUERY_PERSONAL));
    let (output, requests) = run_script(answers);
    let fetched = output.unwrap();
    assert_eq!(
        requests[3].url,
        format!("{BASE}dav/calendars/user/{USER}/My%20Calendar/")
    );
    assert_eq!(
        fetched.calendars[0].id,
        "/dav/calendars/user/kittens@example.com/My Calendar"
    );
    assert_eq!(fetched.calendars[0].name, "Default");
}

#[test]
fn an_off_origin_principal_href_is_refused_before_any_request_to_it() {
    let (output, requests) = run_script(vec![answer(
        207,
        &principal_href("https://other.example.com/p/"),
    )]);
    assert_refused(&output, "https://other.example.com:443");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, BASE);
}

#[test]
fn a_scheme_relative_principal_href_is_refused_before_any_request_to_it() {
    let (output, requests) =
        run_script(vec![answer(207, &principal_href("//other.example.com/p/"))]);
    assert_refused(&output, "https://other.example.com:443");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, BASE);
}

#[test]
fn a_principal_href_that_downgrades_to_plain_http_is_refused() {
    let (output, requests) = run_script(vec![answer(
        207,
        &principal_href("http://caldav.example.com/p/"),
    )]);
    assert_refused(&output, "http://caldav.example.com:80");
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, BASE);
}

#[test]
fn an_off_origin_home_set_href_is_refused_before_any_request_to_it() {
    let mut answers = vec![
        answer(207, PRINCIPAL),
        answer(207, &home_href("https://other.example.com/c/")),
    ];
    answers.push(answer(207, CALENDARS));
    let (output, requests) = run_script(answers);
    assert_refused(&output, "https://other.example.com:443");
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].url, BASE);
    assert_eq!(
        requests[1].url,
        format!("{BASE}dav/principals/user/{USER}/")
    );
}

#[test]
fn an_off_origin_calendar_href_fails_the_sync_without_a_report_to_it() {
    let calendars = CALENDARS.replace(
        "/dav/calendars/user/kittens@example.com/Default/",
        "https://other.example.com/x/",
    );
    let mut answers = discovery();
    answers[2] = answer(207, &calendars);
    answers.push(answer(207, QUERY_DEFAULT));
    answers.push(answer(207, QUERY_PERSONAL));
    let (output, requests) = run_script(answers);
    assert_refused(&output, "https://other.example.com:443");
    assert_eq!(requests.len(), 3, "{:?}", requests);
    assert!(
        requests
            .iter()
            .all(|request| !request.url.contains("other.example.com")),
        "{:?}",
        requests
    );
    assert!(
        requests.iter().all(|request| request.url.starts_with(BASE)),
        "{:?}",
        requests
    );
}

#[test]
fn absolute_same_origin_hrefs_still_work() {
    for principal_url in [
        format!("{BASE}dav/principals/user/{USER}/"),
        format!("https://CALDAV.example.com:443/dav/principals/user/{USER}/"),
    ] {
        let mut answers = vec![
            answer(207, &principal_href(&principal_url)),
            answer(207, HOME),
            answer(207, CALENDARS),
        ];
        answers.push(answer(207, QUERY_DEFAULT));
        answers.push(answer(207, QUERY_PERSONAL));
        let (output, requests) = run_script(answers);
        let fetched = match output {
            Ok(fetched) => fetched,
            Err(error) => panic!("{principal_url}: {error:?}"),
        };
        assert_eq!(requests[1].url, principal_url);
        assert_eq!(fetched.calendars.len(), 2);
        assert_eq!(fetched.events.len(), 6);
    }
}

#[test]
fn caldav_failures_name_the_path_and_never_the_query() {
    // The account URL itself carries a query; a 500 on the first PROPFIND keeps the path.
    let base = "https://caldav.example.com/dav/?SECRETQUERY=1";
    let mut machine = CaldavSync::new(base, ACCOUNT, USER, PASSWORD, december(), Box::new(NoZones));
    let mut requests = Vec::new();
    let outcome = http::drive(&mut machine, &mut |request| {
        requests.push(request);
        Ok(answer(500, ""))
    });
    assert!(requests[0].url.contains("SECRETQUERY=1"), "{requests:?}");
    let error = outcome.unwrap_err();
    assert_eq!(
        error,
        SourceError::Http {
            status: 500,
            url: "https://caldav.example.com/dav/".to_owned(),
        }
    );
    let text = error.to_string();
    assert!(!text.contains("SECRETQUERY"), "{text}");
    assert!(!text.contains('?'), "{text}");

    // A calendar href that carries a query is answered 401: the sentence names the path.
    let calendars = CALENDARS.replace("/Default/", "/Default/?SECRETQUERY=1");
    let answers = vec![
        answer(207, PRINCIPAL),
        answer(207, HOME),
        answer(207, &calendars),
        answer(401, ""),
    ];
    let (output, requests) = run_script(answers);
    assert!(requests[3].url.contains("SECRETQUERY=1"), "{requests:?}");
    let error = output.unwrap_err();
    assert!(matches!(&error, SourceError::Auth(_)), "{error:?}");
    let text = error.to_string();
    assert!(!text.contains("SECRETQUERY"), "{text}");
    assert!(!text.contains('?'), "{text}");
    assert!(text.contains(DEFAULT_ID), "{text}");
}

#[test]
fn a_machine_that_was_never_started_does_not_panic() {
    let mut machine = CaldavSync::new(BASE, ACCOUNT, USER, PASSWORD, december(), Box::new(NoZones));
    assert!(matches!(
        machine.step(Some(answer(207, PRINCIPAL))),
        whatsup_core::http::Step::Done(Err(SourceError::Malformed(_)))
    ));
}
