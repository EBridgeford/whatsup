#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Tear properties for the hand-rolled MCP core and the event rendering every answer
//! goes through: no input makes the server panic, no answer is more than one line, no
//! argument can reach the cache's writers by accident, and no revision but
//! [PROTOCOL_VERSION] reaches the backend at all.

use serde_json::{Map, Value, json};
use tear_pbt::prelude::*;
use whatsup_core::event::{Event, EventKey, NotifiedKey, Response, Status, Window};
use whatsup_core::mcp::{Backend, PROTOCOL_VERSION, handle_line, tools};
use whatsup_core::render::{event_json, event_line};
use whatsup_core::time::{
    FixedOffset, Offsets, format_date, format_rfc3339_utc, parse_date, parse_rfc3339,
};

/// A fixed local zone for every property: US Central Standard Time.
const ZONE: FixedOffset = FixedOffset(-5 * 3_600);

/// Days bounding every generated instant: about the year 53 to the year 9900, so
/// RFC 3339 and date text stays unambiguous.
const FIRST_DAY: i64 = -700_000;
const LAST_DAY: i64 = 2_900_000;

/// An in-memory backend that counts the two calls with side effects.
struct Fake {
    now: i64,
    zone: FixedOffset,
    events: Vec<Event>,
    last_events: Vec<Event>,
    last_window: (i64, i64),
    pending: Vec<Event>,
    status_calls: usize,
    event_calls: usize,
    pending_calls: usize,
    sync_calls: usize,
    notify_calls: usize,
    notified: Vec<NotifiedKey>,
}

fn fake() -> Fake {
    Fake {
        now: 0,
        zone: ZONE,
        events: Vec::new(),
        last_events: Vec::new(),
        last_window: (0, 0),
        pending: Vec::new(),
        status_calls: 0,
        event_calls: 0,
        pending_calls: 0,
        sync_calls: 0,
        notify_calls: 0,
        notified: Vec::new(),
    }
}

impl Fake {
    /// How many backend methods were called at all, of any kind.
    fn touched(&self) -> usize {
        self.status_calls
            + self.event_calls
            + self.pending_calls
            + self.sync_calls
            + self.notify_calls
    }
}

impl Backend for Fake {
    fn now(&self) -> i64 {
        self.now
    }

    fn offsets(&self) -> &dyn Offsets {
        &self.zone
    }

    fn status(&mut self) -> Result<Value, String> {
        self.status_calls += 1;
        Ok(json!({"accounts": [], "events": self.events.len()}))
    }

    fn events(&mut self, from: i64, to: i64, query: Option<&str>) -> Result<Vec<Event>, String> {
        self.event_calls += 1;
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

    fn pending(&mut self, _lead: Option<i64>) -> Result<Vec<Event>, String> {
        self.pending_calls += 1;
        Ok(self.pending.clone())
    }

    fn sync(&mut self) -> Result<Value, String> {
        self.sync_calls += 1;
        Ok(json!({"accounts": 0}))
    }

    fn notify(&mut self, _title: &str, _body: &str, keys: &[NotifiedKey]) -> Result<Value, String> {
        self.notify_calls += 1;
        self.notified = keys.to_vec();
        Ok(json!({"notified": keys.len()}))
    }
}

/// One generated event, with arbitrary text so hostile titles and identifiers are
/// exercised everywhere they are rendered or echoed.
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
    #[arbitrary(
        with = gens::constant_from([Status::Confirmed, Status::Tentative, Status::Cancelled])
    )]
    status: Status,
    #[arbitrary(
        with = gens::constant_from([
            Response::None,
            Response::NeedsAction,
            Response::Accepted,
            Response::Tentative,
            Response::Declined,
        ])
    )]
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
        // All-day events sit on UTC midnight; timed ones get fixed times of day, so
        // start <= end always holds.
        let (start, end) = if self.all_day {
            (first.saturating_mul(86_400), second.saturating_mul(86_400))
        } else {
            (
                first.saturating_mul(86_400).saturating_add(3_600),
                second.saturating_mul(86_400).saturating_add(7_200),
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

/// Sends one `tools/call` and returns the parsed single answer line.
fn tool_call(name: &str, arguments: &Value) -> (Value, Fake) {
    let message = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments, "_meta": meta(PROTOCOL_VERSION)},
    });
    let text = serde_json::to_string(&message).unwrap();
    let mut backend = fake();
    let out = handle_line(&text, &mut backend).expect("a request is always answered");
    assert!(!out.contains('\n'), "answer embeds a newline: {out}");
    let answer: Value = serde_json::from_str(&out).unwrap();
    assert_eq!(answer["jsonrpc"], "2.0");
    assert_eq!(answer["id"], 1);
    (answer, backend)
}

/// The start and end of a rendered event, parsed back from its JSON.
fn bounds(value: &Value) -> (i64, i64) {
    let start = value["start"].as_str().unwrap();
    let end = value["end"].as_str().unwrap();
    if value["all_day"].as_bool().unwrap() {
        (parse_date(start).unwrap(), parse_date(end).unwrap())
    } else {
        (parse_rfc3339(start).unwrap(), parse_rfc3339(end).unwrap())
    }
}

/// An independent restatement of the `notify` argument rules, so the property can tell
/// a legitimate call from an accidental one.
fn valid_notify_arguments(arguments: &Value) -> bool {
    let Some(object) = arguments.as_object() else {
        return false;
    };
    if object
        .keys()
        .any(|key| !["title", "body", "events"].contains(&key.as_str()))
    {
        return false;
    }
    let Some(title) = object.get("title").and_then(Value::as_str) else {
        return false;
    };
    if title.is_empty() || title.chars().count() > 200 {
        return false;
    }
    let Some(body) = object.get("body").and_then(Value::as_str) else {
        return false;
    };
    if body.chars().count() > 2_000 {
        return false;
    }
    match object.get("events") {
        None | Some(Value::Null) => true,
        Some(Value::Array(items)) => {
            items.len() <= 100
                && items.iter().all(|item| {
                    let Some(event) = item.as_object() else {
                        return false;
                    };
                    event
                        .keys()
                        .all(|key| ["account", "calendar", "id", "start"].contains(&key.as_str()))
                        && ["account", "calendar", "id", "start"]
                            .iter()
                            .all(|key| event.get(*key).and_then(Value::as_str).is_some())
                        && event
                            .get("start")
                            .and_then(Value::as_str)
                            .is_some_and(|text| parse_rfc3339(text).is_ok())
                })
        }
        Some(_) => false,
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

#[test]
fn only_sync_and_notify_reach_the_backend() {
    let names = gens::one_of([
        gens::constant_from([
            "status",
            "list_events",
            "upcoming",
            "pending_reminders",
            "sync",
            "notify",
            "Sync",
            "delete_all",
            "",
        ])
        .map(str::to_owned),
        gens::string().max_len(12),
    ]);
    property(
        gens::tuple((names, value_gen())),
        |_cx, (name, arguments)| {
            let (answer, backend) = tool_call(&name, &arguments);
            assert!(backend.sync_calls <= 1);
            assert!(backend.notify_calls <= 1);
            if backend.sync_calls > 0 {
                assert_eq!(name, "sync", "sync ran for tool {name:?} with {arguments}");
                assert!(
                    arguments.as_object().is_some_and(Map::is_empty),
                    "sync ran with arguments {arguments}"
                );
            }
            if backend.notify_calls > 0 {
                assert_eq!(
                    name, "notify",
                    "notify ran for tool {name:?} with {arguments}"
                );
                assert!(
                    valid_notify_arguments(&arguments),
                    "notify ran with invalid arguments {arguments}"
                );
            }
            if ![
                "status",
                "list_events",
                "upcoming",
                "pending_reminders",
                "sync",
                "notify",
            ]
            .contains(&name.as_str())
            {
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

#[test]
fn no_revision_but_the_one_reaches_the_backend() {
    let tools = gens::constant_from([
        "status",
        "list_events",
        "upcoming",
        "pending_reminders",
        "sync",
        "notify",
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
                backend.touched(),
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

#[test]
fn list_events_truncates_in_backend_order_within_the_window() {
    let instant = gens::i64_range(FIRST_DAY * 86_400..=LAST_DAY * 86_400);
    property(
        gens::tuple((
            gens::vec(event_case(), 0..=10),
            instant.clone(),
            instant,
            gens::u8_range(1..=8),
        )),
        |_cx, (cases, a, b, limit)| {
            let mut backend = fake();
            backend.events = cases.iter().map(EventCase::event).collect();
            let (from, to) = if a <= b { (a, b) } else { (b, a) };
            let arguments = json!({
                "from": format_rfc3339_utc(from),
                "to": format_rfc3339_utc(to),
                "limit": limit,
            });
            let message = json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "tools/call",
                "params": {
                    "name": "list_events",
                    "arguments": arguments,
                    "_meta": meta(PROTOCOL_VERSION),
                },
            });
            let text = serde_json::to_string(&message).unwrap();
            let out = handle_line(&text, &mut backend).expect("a request is answered");
            let answer: Value = serde_json::from_str(&out).unwrap();
            assert!(answer.get("error").is_none(), "unexpected error: {answer}");
            let result = &answer["result"];
            assert_eq!(result["isError"], false, "{answer}");
            let limit = limit as usize;
            assert_eq!(backend.last_window, (from, to));
            let values = result["structuredContent"]["events"].as_array().unwrap();
            assert!(values.len() <= limit, "{} > {limit}", values.len());
            assert_eq!(
                result["structuredContent"]["truncated"],
                json!(backend.last_events.len() > limit)
            );
            for (index, value) in values.iter().enumerate() {
                assert_eq!(
                    *value,
                    event_json(&backend.last_events[index], &ZONE, false),
                    "event {index} is not backend order"
                );
                let (start, end) = bounds(value);
                let inside = if end > start {
                    start < to && end > from
                } else {
                    start >= from && start < to
                };
                assert!(
                    inside,
                    "event {index} starts {start} and ends {end}, outside [{from}, {to})"
                );
            }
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
    assert_eq!(names.len(), 6);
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
