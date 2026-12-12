#![allow(clippy::unwrap_used, clippy::expect_used)]

use tear_pbt::prelude::*;
use whatsup_core::caldav::{calendar_query_body, parse_multistatus};
use whatsup_core::event::{Event, EventKey, Response, Status, Window};
use whatsup_core::ical::{self, NoZones, escape_text, unescape_text, unfold};
use whatsup_core::time::format_ical_utc;

const QUERY_DEFAULT: &str = include_str!("fixtures/caldav/query_default.xml");
const QUEUE_422: &str = include_str!("fixtures/caldav/query_422.xml");
const CALENDARS: &str = include_str!("fixtures/caldav/propfind_calendars.xml");
const UNEXPANDED: &str = include_str!("fixtures/caldav/resource_unexpanded.ics");

/// Text that survives escaping: no control characters except LF and HTAB, which
/// [`escape_text`] turns into a `\n` escape or keeps verbatim.
fn escapable() -> Gen<String> {
    gens::string()
        .max_len(24)
        .filter(|s| !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t'))
}

/// A text property value: arbitrary Unicode that escaping round-trips.
fn text() -> Gen<String> {
    escapable()
}

/// An event UID: non-empty, not whitespace only, and escaping round-trips it.
fn uid() -> Gen<String> {
    gens::string().min_len(1).max_len(12).filter(|s| {
        !s.trim().is_empty() && !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')
    })
}

/// A logical content line: no CR or LF and no leading space (folds are inserted separately).
fn line() -> Gen<String> {
    gens::string_of(
        gens::constant_from(['a', 'B', '1', ' ', ';', ',', '\\', 'é', '-']),
        1..=24,
    )
    .filter(|s| !s.starts_with(' ') && !s.starts_with('\t'))
}

/// Inserts CRLF plus one space at each cut point (a char index into `line`).
fn fold(line: &str, cuts: &[usize]) -> String {
    let chars: Vec<char> = line.chars().collect();
    let mut points: Vec<usize> = cuts
        .iter()
        .copied()
        .filter(|&at| at < chars.len())
        .collect();
    points.sort_unstable();
    points.dedup();
    let mut out = String::new();
    for (i, ch) in chars.iter().enumerate() {
        if points.binary_search(&i).is_ok() {
            out.push_str("\r\n ");
        }
        out.push(*ch);
    }
    out
}

/// Folds a content line every `width` bytes, at char boundaries.
fn fold_at(line: &str, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0usize;
    for ch in line.chars() {
        if used >= width {
            out.push_str("\r\n ");
            used = 1;
        }
        out.push(ch);
        used += ch.len_utf8();
    }
    out
}

#[test]
fn folding_then_unfolding_restores_the_logical_lines() {
    let lines = gens::vec(line(), 1..=6);
    let cuts = gens::vec(gens::vec(gens::usize_range(0..=30), 0..=4), 1..=6);
    property(gens::tuple((lines, cuts)), |_cx, (lines, cuts)| {
        let mut text = String::new();
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                text.push_str("\r\n");
            }
            let points = cuts.get(i).map_or(&[][..], Vec::as_slice);
            text.push_str(&fold(line, points));
        }
        assert_eq!(unfold(&text), lines, "unfolding {text:?}");
    })
    .failure_dir("none")
    .check();
}

#[test]
fn escaping_text_round_trips() {
    property(
        gens::string()
            .max_len(40)
            .filter(|s| !s.chars().any(|c| c.is_control() && c != '\n' && c != '\t')),
        |_cx, value| {
            assert_eq!(
                unescape_text(&escape_text(&value)),
                value,
                "escaping {value:?}"
            );
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn escaping_never_leaves_a_control_character_behind() {
    property(gens::string().max_len(40), |_cx, value| {
        let escaped = escape_text(&value);
        assert!(
            !escaped.chars().any(|c| c.is_control() && c != '\t'),
            "escaping {value:?} left a control character in {escaped:?}"
        );
    })
    .failure_dir("none")
    .check();
}

/// One event to render and read back.
#[derive(Clone, Debug)]
struct Case {
    uid: String,
    title: String,
    location: String,
    description: String,
    all_day: bool,
    start: i64,
    end: i64,
}

impl Case {
    fn event(&self) -> Event {
        Event {
            key: EventKey {
                account: "acct".to_owned(),
                calendar: "cal".to_owned(),
                id: self.uid.clone(),
            },
            uid: self.uid.clone(),
            title: self.title.clone(),
            location: self.location.clone(),
            description: self.description.clone(),
            start: self.start,
            end: self.end,
            all_day: self.all_day,
            status: Status::Confirmed,
            response: Response::None,
            busy: true,
            url: String::new(),
        }
    }
}

fn timed_case() -> Gen<Case> {
    gens::tuple((
        uid(),
        text(),
        text(),
        text(),
        gens::i64_range(0..=40_000),
        gens::i64_range(0..=108_000),
        gens::i64_range(0..=7_200),
    ))
    .map(|(uid, title, location, description, day, offset, length)| {
        let start = day * 86_400 + offset;
        Case {
            uid,
            title,
            location,
            description,
            all_day: false,
            start,
            end: start + length,
        }
    })
}

fn all_day_case() -> Gen<Case> {
    gens::tuple((
        uid(),
        text(),
        text(),
        text(),
        gens::i64_range(0..=40_000),
        gens::i64_range(1..=7),
    ))
    .map(|(uid, title, location, description, day, days)| {
        let start = day * 86_400;
        Case {
            uid,
            title,
            location,
            description,
            all_day: true,
            start,
            end: start + days * 86_400,
        }
    })
}

fn render(case: &Case) -> String {
    let mut lines = vec![
        "BEGIN:VCALENDAR".to_owned(),
        "VERSION:2.0".to_owned(),
        "PRODID:-//whatsup tests//EN".to_owned(),
        "BEGIN:VEVENT".to_owned(),
        format!("UID:{}", escape_text(&case.uid)),
    ];
    if case.all_day {
        let start = format_ical_utc(case.start);
        let end = format_ical_utc(case.end);
        lines.push(format!("DTSTART;VALUE=DATE:{}", &start[..8]));
        lines.push(format!("DTEND;VALUE=DATE:{}", &end[..8]));
    } else {
        lines.push(format!("DTSTART:{}", format_ical_utc(case.start)));
        lines.push(format!("DTEND:{}", format_ical_utc(case.end)));
    }
    lines.push(format!("SUMMARY:{}", escape_text(&case.title)));
    lines.push(format!("LOCATION:{}", escape_text(&case.location)));
    lines.push(format!("DESCRIPTION:{}", escape_text(&case.description)));
    lines.push("STATUS:CONFIRMED".to_owned());
    lines.push("TRANSP:OPAQUE".to_owned());
    lines.push("END:VEVENT".to_owned());
    lines.push("END:VCALENDAR".to_owned());

    let mut text = String::new();
    for line in &lines {
        text.push_str(&fold_at(line, 60));
        text.push_str("\r\n");
    }
    text
}

#[test]
fn rendered_events_parse_back_identically() {
    property(gens::one_of([timed_case(), all_day_case()]), |_cx, case| {
        let ics = render(&case);
        let (events, warnings) = ical::parse_events("acct", "cal", &ics, &NoZones);
        assert!(warnings.is_empty(), "{warnings:?} for {ics:?}");
        assert_eq!(events, vec![case.event()], "for {ics:?}");
    })
    .failure_dir("none")
    .check();
}

fn mutate(text: &str, edits: &[(usize, u8)]) -> String {
    let mut lines: Vec<String> = text.split('\n').map(str::to_owned).collect();
    for &(index, op) in edits {
        if lines.is_empty() {
            break;
        }
        let at = index % lines.len();
        match op % 3 {
            0 => {
                lines.remove(at);
            }
            1 => {
                let copied = lines[at].clone();
                lines.insert(at, copied);
            }
            _ => {
                if let Some(slot) = lines.get_mut(at) {
                    slot.clear();
                }
            }
        }
    }
    lines.join("\n")
}

fn check_events(text: &str) {
    let (events, _warnings) = ical::parse_events("acct", "cal", text, &NoZones);
    for event in &events {
        assert!(event.end >= event.start, "{event:?} from {text:?}");
    }
    drop(parse_multistatus(text.as_bytes()));
}

#[test]
fn parsers_survive_arbitrary_text() {
    property(gens::string().max_len(160), |_cx, text| {
        check_events(&text);
    })
    .failure_dir("none")
    .check();
}

#[test]
fn parsers_survive_mutated_fixtures() {
    let edits = gens::vec(
        gens::tuple((gens::usize_range(0..=200), gens::u8_range(0..=2))),
        0..=6,
    );
    property(edits, |_cx, edits| {
        for fixture in [QUERY_DEFAULT, QUEUE_422, CALENDARS, UNEXPANDED] {
            let mutated = mutate(fixture, &edits);
            check_events(&mutated);
        }
    })
    .failure_dir("none")
    .check();
}

#[test]
fn calendar_query_body_is_well_formed_xml_with_the_window() {
    let windows = gens::tuple((
        gens::i64_range(-1_000_000_000..=4_000_000_000),
        gens::i64_range(0..=200_000_000),
    ));
    property(windows, |_cx, (start, length)| {
        let window = Window {
            start,
            end: start.saturating_add(length),
        };
        let body = calendar_query_body(window);
        let document = roxmltree::Document::parse(&body).unwrap();
        let root = document.root_element();
        assert_eq!(root.tag_name().name(), "calendar-query");
        let start_text = format_ical_utc(window.start);
        let end_text = format_ical_utc(window.end);
        let expand = document
            .descendants()
            .find(|node| node.tag_name().name() == "expand")
            .unwrap();
        assert_eq!(expand.attribute("start"), Some(start_text.as_str()));
        assert_eq!(expand.attribute("end"), Some(end_text.as_str()));
        let time_range = document
            .descendants()
            .find(|node| node.tag_name().name() == "time-range")
            .unwrap();
        assert_eq!(time_range.attribute("start"), Some(start_text.as_str()));
        assert_eq!(time_range.attribute("end"), Some(end_text.as_str()));
    })
    .failure_dir("none")
    .check();
}
