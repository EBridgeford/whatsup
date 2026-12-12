#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Tear properties for the hand-rolled MCP core: no input makes the server panic, no
//! answer is more than one line, no argument reaches the cache's writers by accident, no
//! revision but [PROTOCOL_VERSION] reaches the backend at all, and the read surface
//! (list_changes, upcoming, list_events) never repeats, skips or leaks past a filter.

use serde_json::{Map, Value, json};
use tear_pbt::prelude::*;
use whatsup_core::event::{Calendar, Event, EventKey, NewEvent, Response, Status, Window};
use whatsup_core::feed::{Change, ChangeType, Cursor, FeedRow, check_cursor};
use whatsup_core::mcp::{
    Backend, ChangePage, PROTOCOL_VERSION, Tier, handle_line, tool_tier, tools,
};
use whatsup_core::render::{event_json, event_line};
use whatsup_core::time::{
    FixedOffset, Offsets, days_from_civil, format_date, format_rfc3339_utc, local_midnight,
    parse_date, parse_rfc3339,
};

/// A fixed local zone for every property: US Central Standard Time.
const ZONE: FixedOffset = FixedOffset(-5 * 3_600);

/// Days bounding every generated instant of the render properties: about the year 53 to
/// the year 9900, so RFC 3339 and date text stays unambiguous.
const FIRST_DAY: i64 = -700_000;
const LAST_DAY: i64 = 2_900_000;

const DAY: i64 = 86_400;

/// The instant the near events are built around: 2026-12-15T12:00:00Z.
fn now_instant() -> i64 {
    days_from_civil(2026, 12, 15) * DAY + 12 * 3_600
}

fn account_gen() -> Gen<String> {
    gens::constant_from(["a", "b"]).map(str::to_owned)
}

fn calendar_gen() -> Gen<String> {
    gens::constant_from(["c1", "c2"]).map(str::to_owned)
}

fn id_gen() -> Gen<String> {
    gens::constant_from(["e1", "e2", "e3", "e4"]).map(str::to_owned)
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

/// An event from small key sets (so collisions happen) and times near [now_instant], so
/// windows, start paging and the change feed all have something to work on.
fn near_event_gen() -> Gen<Event> {
    let identity = gens::tuple((account_gen(), calendar_gen(), id_gen()));
    let timing = gens::tuple((
        gens::i64_range(-3..=50),
        gens::i64_range(0..=59),
        gens::bool(),
        gens::i64_range(-2..=3),
        gens::i64_range(0..=4),
    ));
    let meta = gens::tuple((
        status_gen(),
        response_gen(),
        gens::bool(),
        gens::string().max_len(12),
    ));
    gens::tuple((identity, timing, meta)).map(
        |(
            (account, calendar, id),
            (hours, minutes, all_day, day, span),
            (status, response, busy, title),
        )| {
            let (start, end) = if all_day {
                let start = (now_instant().div_euclid(DAY) + day) * DAY;
                (start, start + span * DAY)
            } else {
                let start = now_instant() + hours * 3_600 + minutes * 60;
                (start, start + span * 3_600)
            };
            Event {
                key: EventKey {
                    account,
                    calendar,
                    id: id.clone(),
                },
                uid: id,
                title,
                location: String::new(),
                description: String::new(),
                start,
                end,
                all_day,
                status,
                response,
                busy,
                url: String::new(),
            }
        },
    )
}

/// One generated event with arbitrary text and instants anywhere in the calendar, for
/// the rendering properties.
#[derive(Clone, Debug, Arbitrary)]
struct EventCase {
    #[arbitrary(with = gens::string().max_len(10))]
    account: String,
    #[arbitrary(with = gens::string().max_len(10))]
    calendar: String,
    #[arbitrary(with = gens::string().max_len(10))]
    id: String,
    #[arbitrary(with = gens::string().max_len(14))]
    uid: String,
    #[arbitrary(with = gens::string().max_len(14))]
    title: String,
    #[arbitrary(with = gens::string().max_len(14))]
    location: String,
    #[arbitrary(with = gens::string().max_len(14))]
    description: String,
    #[arbitrary(with = gens::i64_range(FIRST_DAY..=LAST_DAY))]
    first_day: i64,
    #[arbitrary(with = gens::i64_range(FIRST_DAY..=LAST_DAY))]
    second_day: i64,
    all_day: bool,
    busy: bool,
    #[arbitrary(with = status_gen())]
    status: Status,
    #[arbitrary(with = response_gen())]
    response: Response,
    #[arbitrary(with = gens::string().max_len(14))]
    url: String,
}

impl EventCase {
    fn event(&self) -> Event {
        let (first, second) = if self.first_day <= self.second_day {
            (self.first_day, self.second_day)
        } else {
            (self.second_day, self.first_day)
        };
        let (start, end) = if self.all_day {
            (first.saturating_mul(DAY), second.saturating_mul(DAY))
        } else {
            (
                first.saturating_mul(DAY).saturating_add(3_600),
                second.saturating_mul(DAY).saturating_add(7_200),
            )
        };
        Event {
            key: EventKey {
                account: self.account.clone(),
                calendar: self.calendar.clone(),
                id: self.id.clone(),
            },
            uid: self.uid.clone(),
            title: self.title.clone(),
            location: self.location.clone(),
            description: self.description.clone(),
            start,
            end,
            all_day: self.all_day,
            status: self.status,
            response: self.response,
            busy: self.busy,
            url: self.url.clone(),
        }
    }
}

fn event_case() -> Gen<EventCase> {
    EventCase::arbitrary()
}

/// One feed row per event: added, changed or account trouble, cycling, in seq order.
fn rows_from(events: &[Event]) -> Vec<FeedRow> {
    let mut rows = Vec::with_capacity(events.len());
    for (index, event) in events.iter().enumerate() {
        let (kind, carried, message) = match index % 3 {
            0 => (ChangeType::EventAdded, Some(event.clone()), String::new()),
            1 => (ChangeType::EventChanged, Some(event.clone()), String::new()),
            _ => (
                ChangeType::AccountTrouble,
                None,
                format!("{index}: sign-in is needed again"),
            ),
        };
        rows.push(FeedRow {
            seq: index as i64 + 1,
            at: now_instant() + index as i64 * 60,
            change: Change {
                kind,
                account: event.key.account.clone(),
                event: carried,
                message,
            },
        });
    }
    rows
}

/// How many times each backend method ran.
#[derive(Default)]
struct Counts {
    permit: usize,
    status: usize,
    accounts: usize,
    calendars: usize,
    events: usize,
    event: usize,
    changes: usize,
    sync: usize,
    create: usize,
}

impl Counts {
    fn total(&self) -> usize {
        self.permit
            + self.status
            + self.accounts
            + self.calendars
            + self.events
            + self.event
            + self.changes
            + self.sync
            + self.create
    }
}

/// An in-memory backend with a real change feed: `changes` goes through [check_cursor],
/// exactly as the store does.
struct Fake {
    now: i64,
    zone: FixedOffset,
    events: Vec<Event>,
    calendars: Vec<(String, Calendar)>,
    feed: Vec<FeedRow>,
    feed_id: String,
    last_seq: i64,
    last_dropped_seq: i64,
    last_events: Vec<Event>,
    last_window: (i64, i64),
    last_types: Vec<ChangeType>,
    last_account: Option<String>,
    last_limit: usize,
    last_permit: Option<Tier>,
    last_create: Option<(String, NewEvent)>,
    write_permit: Option<String>,
    counts: Counts,
}

fn fake() -> Fake {
    Fake {
        now: now_instant(),
        zone: ZONE,
        events: Vec::new(),
        calendars: Vec::new(),
        feed: Vec::new(),
        feed_id: "0123456789abcdef".to_owned(),
        last_seq: 0,
        last_dropped_seq: 0,
        last_events: Vec::new(),
        last_window: (0, 0),
        last_types: Vec::new(),
        last_account: None,
        last_limit: 0,
        last_permit: None,
        last_create: None,
        write_permit: None,
        counts: Counts::default(),
    }
}

impl Backend for Fake {
    fn now(&self) -> i64 {
        self.now
    }

    fn permit(&mut self, tier: Tier) -> Result<(), String> {
        self.counts.permit += 1;
        self.last_permit = Some(tier);
        match (&self.write_permit, tier) {
            (Some(sentence), Tier::Write) => Err(sentence.clone()),
            _ => Ok(()),
        }
    }

    fn offsets(&self) -> &dyn Offsets {
        &self.zone
    }

    fn status(&mut self) -> Result<Value, String> {
        self.counts.status += 1;
        Ok(json!({"accounts": [], "events": self.events.len()}))
    }

    fn accounts(&mut self) -> Result<Value, String> {
        self.counts.accounts += 1;
        Ok(json!({"accounts": []}))
    }

    fn calendars(&mut self) -> Result<Vec<(String, Calendar)>, String> {
        self.counts.calendars += 1;
        Ok(self.calendars.clone())
    }

    fn events(&mut self, from: i64, to: i64, query: Option<&str>) -> Result<Vec<Event>, String> {
        self.counts.events += 1;
        self.last_window = (from, to);
        let window = Window {
            start: from,
            end: to,
        };
        let needle = query.map(str::to_lowercase);
        let mut found: Vec<Event> = self
            .events
            .iter()
            .filter(|event| window.overlaps(event))
            .filter(|event| match &needle {
                None => true,
                Some(needle) => {
                    event.title.to_lowercase().contains(needle)
                        || event.location.to_lowercase().contains(needle)
                        || event.description.to_lowercase().contains(needle)
                }
            })
            .cloned()
            .collect();
        found.sort_by(|a, b| (a.start, &a.key).cmp(&(b.start, &b.key)));
        self.last_events = found.clone();
        Ok(found)
    }

    fn event(&mut self, key: &EventKey) -> Result<Option<Event>, String> {
        self.counts.event += 1;
        Ok(self.events.iter().find(|event| event.key == *key).cloned())
    }

    fn changes(
        &mut self,
        after: Option<&str>,
        limit: usize,
        types: &[ChangeType],
        account: Option<&str>,
    ) -> Result<ChangePage, String> {
        self.counts.changes += 1;
        self.last_types = types.to_vec();
        self.last_account = account.map(str::to_owned);
        self.last_limit = limit;
        let newest = self.last_seq;
        let oldest = self.feed.first().map(|row| row.seq);
        let after_seq = check_cursor(after, &self.feed_id, oldest, newest, self.last_dropped_seq)
            .map_err(|error| error.to_string())?;
        let matching: Vec<&FeedRow> = self
            .feed
            .iter()
            .filter(|row| row.seq > after_seq)
            .filter(|row| types.is_empty() || types.contains(&row.change.kind))
            .filter(|row| account.is_none_or(|wanted| wanted == row.change.account))
            .collect();
        let keep = limit.max(1).min(matching.len());
        let has_more = keep < matching.len();
        let rows: Vec<FeedRow> = matching[..keep].iter().map(|row| (*row).clone()).collect();
        let seq = rows.last().map(|row| row.seq).unwrap_or(after_seq);
        let cursor = Cursor {
            feed: self.feed_id.clone(),
            seq,
        }
        .encode();
        Ok(ChangePage {
            feed: self.feed_id.clone(),
            rows,
            cursor,
            has_more,
        })
    }

    fn sync(&mut self, _account: Option<&str>) -> Result<Value, String> {
        self.counts.sync += 1;
        Ok(json!({"accounts": 0}))
    }

    fn create(&mut self, account: &str, new: &NewEvent) -> Result<Value, String> {
        self.counts.create += 1;
        self.last_create = Some((account.to_owned(), new.clone()));
        Ok(json!({"status": "created", "account": account, "calendar": new.calendar}))
    }
}

/// The `params._meta` block with the given revision in it, as a client sends it.
fn meta(revision: &str) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": revision,
        "io.modelcontextprotocol/clientInfo": {"name": "opencode", "version": "2.5.0"},
        "io.modelcontextprotocol/clientCapabilities": {
            "elicitation": {"form": {}, "url": {}},
            "roots": {},
            "extensions": {"io.modelcontextprotocol/events": {}},
        },
    })
}

/// Adds the `_meta` block naming [PROTOCOL_VERSION] to a params object, when it is one.
fn with_meta(params: Value) -> Value {
    match params {
        Value::Object(mut fields) => {
            fields.insert("_meta".to_owned(), meta(PROTOCOL_VERSION));
            Value::Object(fields)
        }
        other => other,
    }
}

/// One request message for a tool call.
fn call_message(name: &str, arguments: &Value) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments, "_meta": meta(PROTOCOL_VERSION)},
    })
}

/// Runs one tool call and returns the answer, asserting it is one line of JSON-RPC with
/// the request's id.
fn answer_of(backend: &mut Fake, message: Value) -> Value {
    let text = serde_json::to_string(&message).unwrap();
    let out = handle_line(&text, backend).expect("a request is always answered");
    assert!(!out.contains('\n'), "answer embeds a newline: {out}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(answer["jsonrpc"], "2.0");
    assert_eq!(answer["id"], 1);
    answer
}

/// Runs one tool call that must succeed, returning its structured content.
fn structure(backend: &mut Fake, name: &str, arguments: Value) -> Value {
    let answer = answer_of(backend, call_message(name, &arguments));
    assert!(
        answer.get("error").is_none(),
        "{name} {arguments}: unexpected error: {answer}"
    );
    assert_eq!(
        answer["result"]["isError"], false,
        "{name} {arguments} was refused: {answer}"
    );
    answer["result"]["structuredContent"].clone()
}

/// Sends one `tools/call` and returns the parsed answer with the backend that ran it.
fn tool_call(name: &str, arguments: &Value) -> (Value, Fake) {
    let mut backend = fake();
    let answer = answer_of(&mut backend, call_message(name, arguments));
    (answer, backend)
}

/// The start instant of a rendered event, parsed back from its JSON.
fn start_of(value: &Value) -> i64 {
    let start = value["start"].as_str().unwrap();
    if value["all_day"].as_bool().unwrap() {
        parse_date(start).unwrap()
    } else {
        parse_rfc3339(start).unwrap()
    }
}

/// The half-open window of a rendered event, parsed back from its JSON.
fn bounds(value: &Value) -> (i64, i64) {
    let start = start_of(value);
    let end_text = value["end"].as_str().unwrap();
    let end = if value["all_day"].as_bool().unwrap() {
        parse_date(end_text).unwrap()
    } else {
        parse_rfc3339(end_text).unwrap()
    };
    (start, end)
}

/// Whether the rendered event overlaps `[from, to)`, restated independently.
fn overlaps(value: &Value, from: i64, to: i64) -> bool {
    let (start, end) = bounds(value);
    if end > start {
        end > from && start < to
    } else {
        start >= from && start < to
    }
}

/// An independent restatement of the identity every event object must carry.
fn require_identity(event: &Value) {
    for key in ["account", "calendar", "id", "start"] {
        let field = event
            .get(key)
            .unwrap_or_else(|| panic!("event has no {key}: {event}"));
        assert!(field.is_string(), "event {key} is not a string: {event}");
    }
}

/// Whether `arguments` could legitimately be a `sync` call: nothing but a string account.
fn valid_sync_arguments(arguments: &Value) -> bool {
    match arguments.as_object() {
        None => false,
        Some(object) => {
            object.keys().all(|key| ["account"].contains(&key.as_str()))
                && object.get("account").is_none_or(|value| value.is_string())
        }
    }
}

#[test]
fn handle_line_answers_at_most_one_valid_line() {
    property(gens::string(), |_cx, line| {
        let mut backend = fake();
        let Some(text) = handle_line(&line, &mut backend) else {
            return;
        };
        assert!(!text.contains('\n'), "two lines in one answer: {text:?}");
        let value: Value = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("not one JSON message ({error}): {text:?}"));
        assert_eq!(value["jsonrpc"], "2.0", "not JSON-RPC 2.0: {text}");
    })
    .failure_dir("none")
    .check();
}

/// An arbitrary JSON value, nested at most two deep.
fn value_gen() -> Gen<Value> {
    gens::recursive(
        gens::one_of([
            gens::constant(Value::Null),
            gens::bool().map(Value::Bool),
            gens::i64_range(-1_000..=1_000).map(Value::from),
            gens::string().max_len(12).map(Value::String),
        ]),
        |inner: Gen<Value>| -> Gen<Value> {
            gens::one_of([
                gens::vec(inner.clone(), 0..=3).map(Value::Array),
                gens::vec(
                    gens::tuple((gens::string().max_len(8), inner.clone())),
                    0..=3,
                )
                .map(|pairs| Value::Object(pairs.into_iter().collect())),
            ])
        },
    )
    .max_depth(2)
}

/// A request-shaped message: sometimes valid, sometimes missing or spoiling a part,
/// including the `_meta` revision a stateless client must carry.
fn request_gen() -> Gen<Value> {
    gens::tuple((
        gens::one_of([
            gens::i64_range(0..=10).map(Value::from),
            gens::string().max_len(8).map(Value::String),
            gens::constant(Value::Null),
        ]),
        gens::option(gens::constant_from(["2.0", "1.0", ""])),
        gens::constant_from([
            "ping",
            "tools/list",
            "initialize",
            "tools/call",
            "server/discover",
            "notifications/initialized",
            "nope",
        ]),
        value_gen(),
        gens::option(gens::constant_from([
            PROTOCOL_VERSION,
            "2025-11-25",
            "2025-06-18",
            "",
        ])),
    ))
    .map(|(id, version, method, params, revision)| {
        let mut object = Map::new();
        if let Some(version) = version {
            object.insert("jsonrpc".to_owned(), Value::from(version));
        }
        object.insert("id".to_owned(), id);
        object.insert("method".to_owned(), Value::from(method));
        let params = match (params, revision) {
            (Value::Object(mut fields), Some(revision)) => {
                fields.insert("_meta".to_owned(), meta(revision));
                Value::Object(fields)
            }
            (params, _) => params,
        };
        object.insert("params".to_owned(), params);
        Value::Object(object)
    })
}

#[test]
fn arbitrary_messages_get_a_consistent_answer() {
    property(
        gens::one_of([value_gen(), request_gen()]),
        |_cx, message| {
            let text = serde_json::to_string(&message).unwrap();
            let mut backend = fake();
            let Some(out) = handle_line(&text, &mut backend) else {
                return;
            };
            assert!(!out.contains('\n'), "two lines in one answer: {out:?}");
            let answer: Value = serde_json::from_str(&out).unwrap();
            assert_eq!(answer["jsonrpc"], "2.0", "not JSON-RPC 2.0: {out}");
            if let Value::Object(object) = &message
                && object.contains_key("id")
                && object.get("method").and_then(Value::as_str).is_some()
            {
                assert_eq!(
                    answer.get("id"),
                    object.get("id"),
                    "the answer must echo the request id: {out}"
                );
                let has_result = answer.get("result").is_some();
                let has_error = answer.get("error").is_some();
                assert!(
                    has_result != has_error,
                    "exactly one of result/error: {out}"
                );
            }
        },
    )
    .failure_dir("none")
    .check();
}

/// The tool names `tools/list` offers, restated independently.
const KNOWN_TOOLS: [&str; 9] = [
    "status",
    "list_accounts",
    "list_calendars",
    "list_events",
    "upcoming",
    "get_event",
    "list_changes",
    "sync",
    "create_event",
];

/// Whether `arguments` could legitimately be a `create_event` call: only its seven
/// fields, the five required ones strings, the times both instants or both dates, and
/// the rules event creation states.
fn valid_create_arguments(arguments: &Value) -> bool {
    let Some(object) = arguments.as_object() else {
        return false;
    };
    const FIELDS: [&str; 7] = [
        "account",
        "calendar",
        "title",
        "start",
        "end",
        "location",
        "description",
    ];
    if object.keys().any(|key| !FIELDS.contains(&key.as_str())) {
        return false;
    }
    let text = |field: &str| object.get(field).and_then(Value::as_str);
    let (Some(calendar), Some(title), Some(start), Some(end)) =
        (text("calendar"), text("title"), text("start"), text("end"))
    else {
        return false;
    };
    if object.get("account").and_then(Value::as_str).is_none() {
        return false;
    }
    for field in ["location", "description"] {
        if object.get(field).is_some_and(|value| !value.is_string()) {
            return false;
        }
    }
    if calendar.is_empty() || title.trim().is_empty() {
        return false;
    }
    match (parse_rfc3339(start), parse_rfc3339(end)) {
        (Ok(start), Ok(end)) => start <= end,
        (Err(_), Err(_)) => match (parse_date(start), parse_date(end)) {
            (Ok(start), Ok(end)) => start < end,
            _ => false,
        },
        _ => false,
    }
}

#[test]
fn only_sync_and_create_write_and_only_a_valid_call_runs_them() {
    let names = gens::one_of([
        gens::constant_from([
            "status",
            "list_accounts",
            "list_calendars",
            "list_events",
            "upcoming",
            "get_event",
            "list_changes",
            "sync",
            "create_event",
            "Sync",
            "delete_all",
            "nope",
            "",
        ])
        .map(str::to_owned),
        gens::string().max_len(12),
    ]);
    property(
        gens::tuple((names, value_gen())),
        |_cx, (name, arguments)| {
            let (answer, backend) = tool_call(&name, &arguments);
            assert!(backend.counts.sync <= 1, "sync ran twice");
            assert!(backend.counts.create <= 1, "create ran twice");
            let known = KNOWN_TOOLS.contains(&name.as_str());
            assert_eq!(
                backend.counts.permit,
                usize::from(known),
                "permit is asked once per known tool call, not for {name:?}"
            );
            if backend.counts.sync > 0 {
                assert_eq!(name, "sync", "sync ran for tool {name:?} with {arguments}");
                assert!(
                    valid_sync_arguments(&arguments),
                    "sync ran with invalid arguments {arguments}"
                );
            } else if name == "sync" {
                assert!(
                    !valid_sync_arguments(&arguments),
                    "a valid sync call did not sync: {arguments}"
                );
            }
            if backend.counts.create > 0 {
                assert_eq!(
                    name, "create_event",
                    "create ran for tool {name:?} with {arguments}"
                );
                assert!(
                    valid_create_arguments(&arguments),
                    "create ran with invalid arguments {arguments}"
                );
            } else if name == "create_event" {
                assert!(
                    !valid_create_arguments(&arguments),
                    "a valid create call did not create: {arguments}"
                );
            }
            if !known {
                assert_eq!(
                    answer["error"]["code"], -32602,
                    "an unknown tool must be rejected: {answer}"
                );
            }
        },
    )
    .failure_dir("none")
    .check();
}

/// Plausible `create_event` arguments: the contract's fields carrying strings, near-miss
/// dates and instants, numbers or nulls, and sometimes a field the tool does not know.
fn create_arguments_gen() -> Gen<Value> {
    let value = gens::one_of([
        gens::string().max_len(10).map(Value::String),
        gens::constant_from([
            "2026-12-16",
            "2026-12-17",
            "2026-12-16T15:00:00Z",
            "2026-12-16T09:00:00-06:00",
            "2026-02-30",
            "2026-12-16T25:00:00Z",
            "",
            "tomorrow",
        ])
        .map(|text| Value::String(text.to_owned())),
        gens::i64_range(-2..=90_000).map(Value::from),
        gens::bool().map(Value::Bool),
        gens::constant(Value::Null),
    ]);
    let field = gens::constant_from([
        "account",
        "calendar",
        "title",
        "start",
        "end",
        "location",
        "description",
        "attendees",
        "repeat",
    ]);
    gens::vec(gens::tuple((field, value)), 0..=7).map(|pairs| {
        Value::Object(
            pairs
                .into_iter()
                .map(|(field, value)| (field.to_owned(), value))
                .collect(),
        )
    })
}

#[test]
fn create_event_arguments_never_panic_the_server() {
    property(create_arguments_gen(), |_cx, arguments| {
        let mut backend = fake();
        let answer = answer_of(&mut backend, call_message("create_event", &arguments));
        let has_result = answer.get("result").is_some();
        let has_error = answer.get("error").is_some();
        assert!(has_result != has_error, "{arguments}: {answer}");
        if has_error {
            assert_eq!(answer["error"]["code"], -32602, "{arguments}: {answer}");
        }
        assert!(backend.counts.create <= 1, "create ran twice: {arguments}");
        assert!(
            backend.counts.total() <= 2,
            "too many backend calls: {answer}"
        );
    })
    .failure_dir("none")
    .check();
}

#[test]
fn a_write_refusal_never_runs_the_create() {
    property(create_arguments_gen(), |_cx, arguments| {
        let mut backend = fake();
        backend.write_permit = Some("Creating events is off.".to_owned());
        let answer = answer_of(&mut backend, call_message("create_event", &arguments));
        let result = &answer["result"];
        assert_eq!(result["isError"], true, "{arguments}: {answer}");
        assert_eq!(
            result["content"][0]["text"], "Creating events is off.",
            "{arguments}: {answer}"
        );
        assert_eq!(backend.counts.create, 0, "a refusal created: {arguments}");
        assert_eq!(
            backend.counts.total(),
            1,
            "a refusal ran another method: {answer}"
        );
    })
    .failure_dir("none")
    .check();
}
#[test]
fn no_revision_but_the_one_reaches_the_backend() {
    let tools = gens::constant_from([
        "status",
        "list_accounts",
        "list_calendars",
        "list_events",
        "upcoming",
        "get_event",
        "list_changes",
        "sync",
    ]);
    let methods = gens::constant_from([
        "tools/call",
        "tools/list",
        "server/discover",
        "ping",
        "nope",
    ]);
    property(
        gens::tuple((
            gens::string()
                .max_len(12)
                .filter(|revision| revision != PROTOCOL_VERSION),
            tools,
            value_gen(),
            methods,
        )),
        |_cx, (revision, name, arguments, method)| {
            let params = if method == "tools/call" {
                json!({"name": name, "arguments": arguments, "_meta": meta(&revision)})
            } else {
                json!({"_meta": meta(&revision)})
            };
            let message = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
            let text = serde_json::to_string(&message).unwrap();
            let mut backend = fake();
            let out = handle_line(&text, &mut backend).expect("a request is answered");
            assert!(!out.contains('\n'), "two lines in one answer: {out:?}");
            let answer: Value = serde_json::from_str(&out).unwrap();
            assert!(answer.get("result").is_none(), "{revision:?}: {out}");
            assert_eq!(answer["error"]["code"], -32022, "{revision:?}: {out}");
            assert_eq!(
                answer["error"]["message"],
                format!("whatsup speaks only MCP revision {PROTOCOL_VERSION}."),
                "{revision:?}: {out}"
            );
            assert_eq!(
                answer["error"]["data"]["supported"],
                json!([PROTOCOL_VERSION]),
                "{revision:?}: {out}"
            );
            assert_eq!(answer["error"]["data"]["requested"], revision, "{out}");
            assert_eq!(
                backend.counts.total(),
                0,
                "revision {revision:?} ran a backend method: {out}"
            );
        },
    )
    .failure_dir("none")
    .check();
}

/// A params object with arbitrary extra fields, as a sloppy client might send.
fn params_gen() -> Gen<Value> {
    gens::vec(gens::tuple((gens::string().max_len(8), value_gen())), 0..=3)
        .map(|fields| Value::Object(fields.into_iter().collect()))
}

#[test]
fn the_one_revision_never_gets_a_revision_error() {
    property(
        gens::tuple((
            gens::constant_from(["ping", "tools/list", "server/discover", "nope"]),
            params_gen(),
        )),
        |_cx, (method, params)| {
            let message = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": method,
                "params": with_meta(params),
            });
            let text = serde_json::to_string(&message).unwrap();
            let mut backend = fake();
            let out = handle_line(&text, &mut backend).expect("a request is answered");
            let answer: Value = serde_json::from_str(&out).unwrap();
            assert_ne!(
                answer["error"]["code"], -32022,
                "the one revision was refused: {out}"
            );
        },
    )
    .failure_dir("none")
    .check();
}

#[test]
fn every_tool_schema_is_closed_and_answers_or_names_a_required_field() {
    let list = tools();
    let mut names: Vec<String> = Vec::new();
    for tool in &list {
        let name = tool["name"].as_str().unwrap().to_owned();
        assert!(!names.contains(&name), "duplicate tool name {name}");
        names.push(name.clone());

        let schema = &tool["inputSchema"];
        assert!(schema.is_object(), "{name} has no inputSchema object");
        assert_eq!(schema["type"], "object", "{name}");
        assert_eq!(schema["additionalProperties"], false, "{name}");
        assert!(schema["properties"].is_object(), "{name}");
        assert!(
            schema["required"]
                .as_array()
                .is_none_or(|required| required.iter().all(Value::is_string)),
            "{name}"
        );

        let required: Vec<&str> = schema["required"]
            .as_array()
            .map(|required| required.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default();
        let (answer, _backend) = tool_call(&name, &json!({}));
        match answer.get("error") {
            Some(error) => {
                assert_eq!(error["code"], -32602, "{name}: {answer}");
                let message = error["message"].as_str().unwrap();
                assert!(
                    required.iter().any(|field| message.contains(field)),
                    "{name} must name a required field, said {message:?}"
                );
            }
            None => assert_eq!(answer["result"]["isError"], false, "{name}: {answer}"),
        }
    }
    assert_eq!(names.len(), 9);
}

// ---- P1: list_changes paging ------------------------------------------------------------

#[test]
fn list_changes_pages_visit_every_matching_row_once_in_seq_order() {
    let case_gen = gens::tuple((
        gens::vec(near_event_gen(), 0..=12),
        gens::u8_range(1..=4),
        gens::vec(gens::constant_from(ChangeType::ALL), 1..=6).map(|mut types| {
            types.sort();
            types.dedup();
            types
        }),
        gens::option(account_gen()),
    ));
    property(case_gen, |_cx, (events, limit, types, account)| {
        let rows = rows_from(&events);
        let mut backend = fake();
        backend.last_seq = rows.len() as i64;
        backend.feed = rows.clone();

        let expected: Vec<i64> = rows
            .iter()
            .filter(|row| types.contains(&row.change.kind))
            .filter(|row| {
                account
                    .as_deref()
                    .is_none_or(|wanted| wanted == row.change.account)
            })
            .map(|row| row.seq)
            .collect();

        let mut seen: Vec<i64> = Vec::new();
        let mut cursor: Option<String> = None;
        let mut pages = 0;
        loop {
            pages += 1;
            assert!(pages < 2_000, "paging did not terminate");
            let names: Vec<&str> = types.iter().map(|kind| kind.as_str()).collect();
            let mut arguments = json!({"limit": limit, "types": names});
            if let Some(cursor) = &cursor {
                arguments["after"] = json!(cursor);
            }
            if let Some(account) = &account {
                arguments["account"] = json!(account);
            }
            let page = structure(&mut backend, "list_changes", arguments);
            let changes = page["changes"].as_array().unwrap();
            for change in changes {
                seen.push(change["seq"].as_i64().unwrap());
            }
            let next = page["cursor"].as_str().unwrap().to_owned();
            assert!(
                next.starts_with(&backend.feed_id),
                "the cursor is not this feed's: {next}"
            );
            if !page["has_more"].as_bool().unwrap() {
                break;
            }
            assert!(
                Some(&next) != cursor.as_ref(),
                "has_more without moving the cursor: {next}"
            );
            cursor = Some(next);
        }
        assert_eq!(
            seen, expected,
            "following the cursor yields exactly the matching rows once, in seq order"
        );
    })
    .failure_dir("none")
    .check();
}

// ---- P2: upcoming chaining --------------------------------------------------------------

#[test]
fn upcoming_chaining_covers_the_range_exactly_once() {
    let case_gen = gens::tuple((
        gens::vec(near_event_gen(), 0..=12),
        gens::u8_range(1..=3),
        gens::i64_range(1..=48),
    ));
    property(case_gen, |_cx, (events, limit, hours)| {
        let mut backend = fake();
        backend.events = events.clone();
        let now = backend.now;
        let until = now + hours * 3_600;
        let first_after = now - 1;

        let mut expected: Vec<(String, String, String, i64)> = events
            .iter()
            .filter(|event| event.status != Status::Cancelled)
            .filter(|event| {
                let instant = if event.all_day {
                    local_midnight(event.start, &ZONE)
                } else {
                    event.start
                };
                first_after < instant && instant <= until
            })
            .map(|event| {
                (
                    event.key.account.clone(),
                    event.key.calendar.clone(),
                    event.key.id.clone(),
                    event.start,
                )
            })
            .collect();
        expected.sort();

        let mut seen: Vec<(String, String, String, i64)> = Vec::new();
        let mut after = format_rfc3339_utc(first_after);
        let mut pages = 0;
        loop {
            pages += 1;
            assert!(pages < 2_000, "chaining did not terminate");
            let page = structure(
                &mut backend,
                "upcoming",
                json!({"after": after, "hours": hours, "limit": limit}),
            );
            assert_eq!(page["after"], after, "the page echoes its after");
            assert_eq!(page["until"], format_rfc3339_utc(until));
            let events = page["events"].as_array().unwrap();
            let mut previous: Option<i64> = None;
            for event in events {
                let start = start_of(event);
                let instant = if event["all_day"].as_bool().unwrap() {
                    local_midnight(start, &ZONE)
                } else {
                    start
                };
                if let Some(previous) = previous {
                    assert!(
                        previous <= instant,
                        "a page is not in start order: {previous} then {instant}"
                    );
                }
                previous = Some(instant);
                assert!(
                    after_str(&after) < instant && instant <= until,
                    "{event} starts at {instant}, outside ({after}, {}]",
                    format_rfc3339_utc(until)
                );
                seen.push((
                    event["account"].as_str().unwrap().to_owned(),
                    event["calendar"].as_str().unwrap().to_owned(),
                    event["id"].as_str().unwrap().to_owned(),
                    start,
                ));
            }
            let next = page["next_after"].as_str().unwrap().to_owned();
            if !page["truncated"].as_bool().unwrap() {
                assert_eq!(
                    page["next_after"],
                    format_rfc3339_utc(until),
                    "an exhausted page continues at until"
                );
                break;
            }
            if next == format_rfc3339_utc(until) {
                // A page cut at the last instant of the range already holds every event
                // up to it (a page never splits a shared start), so nothing is left.
                break;
            }
            after = next;
        }
        seen.sort();
        assert_eq!(
            seen, expected,
            "consecutive upcoming calls cover every non-cancelled start exactly once"
        );
    })
    .failure_dir("none")
    .check();
}

/// An RFC 3339 instant back as epoch seconds.
fn after_str(text: &str) -> i64 {
    parse_rfc3339(text).unwrap()
}

// ---- P3: list_events filters ------------------------------------------------------------

#[test]
fn list_events_never_leaves_its_filters_or_window() {
    let case_gen = gens::tuple((
        gens::vec(near_event_gen(), 0..=12),
        gens::option(account_gen()),
        gens::option(calendar_gen()),
        gens::bool(),
        gens::i64_range(-60..=12),
        gens::i64_range(1..=96),
        gens::u8_range(1..=5),
    ));
    property(
        case_gen,
        |_cx, (events, account, calendar, include_cancelled, from_hours, span_hours, limit)| {
            let mut backend = fake();
            backend.events = events.clone();
            let now = backend.now;
            let from = now + from_hours * 3_600;
            let to = from + span_hours * 3_600;
            let mut arguments = json!({
                "from": format_rfc3339_utc(from),
                "to": format_rfc3339_utc(to),
                "include_cancelled": include_cancelled,
                "limit": limit,
            });
            if let Some(account) = &account {
                arguments["account"] = json!(account);
            }
            if let Some(calendar) = &calendar {
                arguments["calendar"] = json!(calendar);
            }
            let page = structure(&mut backend, "list_events", arguments);
            let returned = page["events"].as_array().unwrap();
            assert!(returned.len() <= limit as usize);
            for event in returned {
                require_identity(event);
                let event_account = event["account"].as_str().unwrap();
                let event_calendar = event["calendar"].as_str().unwrap();
                if let Some(wanted) = &account {
                    assert_eq!(event_account, wanted, "{event} is not of account {wanted}");
                }
                if let Some(wanted) = &calendar {
                    assert_eq!(
                        event_calendar, wanted,
                        "{event} is not of calendar {wanted}"
                    );
                }
                if !include_cancelled {
                    assert_ne!(
                        event["status"], "cancelled",
                        "a cancelled event leaked: {event}"
                    );
                }
                assert!(
                    overlaps(event, from, to),
                    "{event} does not overlap [{}, {})",
                    format_rfc3339_utc(from),
                    format_rfc3339_utc(to)
                );
                assert!(
                    events.iter().any(|stored| {
                        stored.key.account == event_account
                            && stored.key.calendar == event_calendar
                            && stored.key.id == event["id"].as_str().unwrap()
                            && stored.start == start_of(event)
                    }),
                    "{event} is not one of the stored events"
                );
            }
            // The window really reached the backend, padded by nothing.
            assert_eq!(backend.last_window, (from, to));
        },
    )
    .failure_dir("none")
    .check();
}

// ---- P4: every event object carries its identity ----------------------------------------

#[test]
fn every_event_object_carries_its_identity() {
    property(gens::vec(near_event_gen(), 1..=6), |_cx, events| {
        let rows = rows_from(&events);
        let mut backend = fake();
        backend.events = events.clone();
        backend.last_seq = rows.len() as i64;
        backend.feed = rows;
        let first = events[0].clone();
        backend.calendars = vec![(
            first.key.account.clone(),
            Calendar {
                id: first.key.calendar.clone(),
                name: "Calendar".to_owned(),
            },
        )];

        let from = now_instant() - 30 * DAY;
        let to = now_instant() + 60 * DAY;
        let arguments = json!({
            "from": format_rfc3339_utc(from),
            "to": format_rfc3339_utc(to),
            "include_cancelled": true,
            "limit": 500,
        });
        let listed = structure(&mut backend, "list_events", arguments);
        let listed = listed["events"].as_array().unwrap();
        assert_eq!(
            listed.len(),
            events.len(),
            "every stored event is in the wide window"
        );
        for event in listed {
            require_identity(event);
        }

        let upcoming = structure(
            &mut backend,
            "upcoming",
            json!({"hours": 744, "limit": 500}),
        );
        for event in upcoming["events"].as_array().unwrap() {
            require_identity(event);
        }

        let one = structure(
            &mut backend,
            "get_event",
            json!({
                "account": first.key.account,
                "calendar": first.key.calendar,
                "id": first.key.id,
            }),
        );
        require_identity(&one["event"]);
        assert_eq!(one["event"]["id"], first.key.id);

        let changes = structure(&mut backend, "list_changes", json!({"limit": 100}));
        for change in changes["changes"].as_array().unwrap() {
            for key in ["seq", "cursor", "at", "type", "account"] {
                assert!(change.get(key).is_some(), "change has no {key}: {change}");
            }
            if let Some(event) = change.get("event") {
                require_identity(event);
                for key in ["calendar", "id", "start"] {
                    assert!(
                        change.get(key).is_some(),
                        "a change with an event has no {key}: {change}"
                    );
                }
            }
        }
    })
    .failure_dir("none")
    .check();
}

// ---- P5: the tool list ------------------------------------------------------------------

#[test]
fn the_tool_list_is_unique_and_its_tiers_are_deny_by_default() {
    let list = tools();
    let names: Vec<&str> = list
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        vec![
            "status",
            "list_accounts",
            "list_calendars",
            "list_events",
            "upcoming",
            "get_event",
            "list_changes",
            "sync",
            "create_event"
        ]
    );
    let mut sorted = names.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), names.len(), "tool names must be unique");
    for tool in &list {
        let name = tool["name"].as_str().unwrap();
        let tier = tool_tier(name);
        assert_eq!(
            tier,
            if name == "create_event" {
                Tier::Write
            } else {
                Tier::Read
            },
            "{name}"
        );
        let writes = tier == Tier::Write;
        assert_eq!(
            tool["annotations"]["readOnlyHint"],
            json!(!writes && name != "sync"),
            "{name}"
        );
        assert_eq!(
            tool["annotations"]["openWorldHint"],
            json!(writes || name == "sync"),
            "{name}"
        );
    }
}

#[test]
fn every_name_outside_the_eight_read_tools_is_write() {
    let read = [
        "status",
        "list_accounts",
        "list_calendars",
        "list_events",
        "upcoming",
        "get_event",
        "list_changes",
        "sync",
    ];
    let names = gens::one_of([
        gens::constant_from(read).map(str::to_owned),
        gens::string().max_len(24),
    ]);
    property(names, |_cx, name| {
        if read.contains(&name.as_str()) {
            assert_eq!(tool_tier(&name), Tier::Read, "{name:?}");
        } else {
            assert_eq!(tool_tier(&name), Tier::Write, "{name:?}");
        }
    })
    .failure_dir("none")
    .check();
}

#[test]
fn event_lines_are_one_tab_separated_line() {
    property(event_case(), |_cx, case| {
        let line = event_line(&case.event(), &ZONE);
        assert!(!line.contains('\n'), "line feed in {line:?}");
        assert!(!line.contains('\r'), "carriage return in {line:?}");
        assert_eq!(
            line.matches('\t').count(),
            6,
            "expected seven fields: {line:?}"
        );
    })
    .failure_dir("none")
    .check();
}

#[test]
fn event_json_keeps_every_key_and_the_order() {
    property(event_case(), |_cx, case| {
        let event = case.event();
        let value = event_json(&event, &ZONE, false);
        for key in [
            "account",
            "calendar",
            "id",
            "uid",
            "title",
            "location",
            "start",
            "end",
            "start_local",
            "end_local",
            "all_day",
            "status",
            "response",
            "busy",
            "url",
        ] {
            assert!(value.get(key).is_some(), "missing {key}: {value}");
        }
        assert!(value.get("description").is_none(), "{value}");

        let described = event_json(&event, &ZONE, true);
        assert_eq!(described["description"], event.description);
        assert_eq!(described["start"], value["start"]);
        assert_eq!(described["end"], value["end"]);

        let start = value["start"].as_str().unwrap();
        let end = value["end"].as_str().unwrap();
        assert!(start <= end, "start {start} sorts after end {end}");
        assert_eq!(value["all_day"], event.all_day);
        assert_eq!(value["status"], event.status.as_str());
        assert_eq!(value["response"], event.response.as_str());
        assert_eq!(value["title"], event.title);
        assert_eq!(value["busy"], event.busy);
        if event.all_day {
            assert_eq!(start, format_date(event.start));
            assert_eq!(value["start_local"], start);
            assert_eq!(value["end_local"], end);
        } else {
            assert_eq!(start, format_rfc3339_utc(event.start));
            assert_eq!(end, format_rfc3339_utc(event.end));
        }
    })
    .failure_dir("none")
    .check();
}
