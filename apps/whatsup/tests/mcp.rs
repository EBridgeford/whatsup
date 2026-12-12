#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The mcp command: the two lines OpenCode really sends, then every tool of the final
//! eight, all against the real binary and a fake CalDAV server.

mod common;

use std::collections::BTreeSet;
use std::io::Write;
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use whatsup_core::mcp::PROTOCOL_VERSION;

const DISCOVER_PROBE: &str = r#"{"jsonrpc":"2.0","id":"server-discover-probe-1","method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"opencode","version":"2.5.0"},"io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{},"url":{}},"roots":{},"extensions":{"io.modelcontextprotocol/events":{}}}}}}"#;

const TOOLS_LIST_PROBE: &str = r#"{"method":"tools/list","jsonrpc":"2.0","id":0,"params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"opencode","version":"2.5.0"},"io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{},"url":{}},"roots":{},"extensions":{"io.modelcontextprotocol/events":{}}}}}}"#;

const QUERY_DEFAULT: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_default.xml");
const QUERY_PERSONAL: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_personal.xml");

const PASSWORD: &str = "hunter2-canary";
const UID: &str = "add65fb2-ebdb-455b-b346-8c8673064b27";

/// The nine tool names, in the order the server lists them.
const TOOL_NAMES: [&str; 9] = [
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

#[test]
fn the_mcp_session_answers_the_opencode_transcript_and_every_tool() {
    let temp = common::Temp::new("mcp", "session");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    common::add_caldav(
        &temp,
        "example",
        &fake.base(),
        "kittens@example.com",
        PASSWORD,
    )
    .success();

    let mut mcp = common::Mcp::start(&temp.profile(), common::NOW);

    // The two lines OpenCode 2.5.0 sends, verbatim.
    let discover = mcp.ask(DISCOVER_PROBE);
    assert_eq!(discover["id"], "server-discover-probe-1");
    assert_eq!(
        discover["result"]["supportedVersions"],
        json!([PROTOCOL_VERSION])
    );
    assert!(
        discover["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("Event text is written by other people"),
        "{discover}"
    );

    let listed = mcp.ask(TOOLS_LIST_PROBE);
    assert_eq!(listed["id"], 0);
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, TOOL_NAMES.to_vec());

    // Before any sync the cache holds the account but no calendar and no event.
    let status = mcp.structured(json!(1), "status", json!({}));
    assert_eq!(
        status["accounts"],
        json!([{"name": "example", "kind": "caldav"}])
    );
    assert_eq!(status["calendars"], 0);
    assert_eq!(status["events"], 0);
    assert_eq!(status["sync"], json!([]));
    assert_eq!(status["profile"], temp.profile().display().to_string());
    let feed = status["feed"].as_str().unwrap();
    assert_eq!(feed.len(), 16, "{feed}");

    let accounts = mcp.structured(json!(2), "list_accounts", json!({}));
    assert_eq!(
        accounts["accounts"],
        json!([{
            "name": "example",
            "kind": "caldav",
            "url": fake.base(),
            "username": "kittens@example.com",
            "rights": {"remote_writes": false},
        }])
    );
    assert!(
        !accounts.to_string().contains(PASSWORD),
        "a secret reached the tool surface: {accounts}"
    );

    assert_eq!(
        mcp.structured(json!(3), "list_calendars", json!({}))["calendars"],
        json!([])
    );

    // sync fills the cache and reports what it did.
    let synced = mcp.structured(json!(4), "sync", json!({}));
    assert_eq!(synced["accounts"][0]["account"], "example");
    assert_eq!(synced["accounts"][0]["ok"], true);
    assert_eq!(synced["accounts"][0]["events"], 6);
    assert_eq!(synced["accounts"][0]["upserted"], 6);
    assert_eq!(synced["accounts"][0]["deleted"], 0);
    assert_eq!(synced["accounts"][0]["incomplete"], json!([]));
    assert!(synced["accounts"][0].get("error").is_none(), "{synced}");

    let status = mcp.structured(json!(5), "status", json!({}));
    assert_eq!(status["calendars"], 2);
    assert_eq!(status["events"], 6);
    assert_eq!(status["sync"][0]["account"], "example");
    assert_eq!(status["sync"][0]["ok"], true);
    assert_eq!(status["sync"][0]["at"], common::NOW);
    assert_eq!(status["sync"][0]["events"], 6);

    let calendars = mcp.structured(json!(6), "list_calendars", json!({}));
    assert_eq!(
        calendars["calendars"],
        json!([
            {"account": "example", "id": common::CALDAV_DEFAULT, "name": "Default"},
            {"account": "example", "id": common::CALDAV_PERSONAL, "name": "Personal"},
        ])
    );

    // list_events over the fixture week leaves the cancelled instance out.
    let listed = mcp.structured(
        json!(7),
        "list_events",
        json!({"from": "2026-12-14T00:00:00Z", "to": "2026-12-27T00:00:00Z"}),
    );
    let events = listed["events"].as_array().unwrap();
    assert_eq!(events.len(), 5, "{listed}");
    assert_eq!(listed["truncated"], false);
    for event in events {
        for identity in ["account", "calendar", "id", "start"] {
            assert!(
                event[identity].is_string(),
                "{identity} is not carried by {event}"
            );
        }
    }

    // upcoming pages by start instant, and chaining never repeats an event.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut after: Option<String> = None;
    let mut pages = 0;
    loop {
        let mut arguments = json!({"hours": 744, "limit": 2});
        if let Some(text) = &after {
            arguments["after"] = json!(text);
        }
        let page = mcp.structured(json!(10 + pages), "upcoming", arguments);
        for event in page["events"].as_array().unwrap() {
            let id = event["id"].as_str().unwrap().to_owned();
            assert!(seen.insert(id.clone()), "upcoming repeated {id}: {page}");
        }
        pages += 1;
        assert!(pages < 6, "upcoming never ran out: {seen:?}");
        if page["truncated"] == json!(false) {
            break;
        }
        after = Some(page["next_after"].as_str().unwrap().to_owned());
    }
    assert_eq!(seen.len(), 5, "{seen:?}");

    let one = mcp.structured(
        json!(20),
        "get_event",
        json!({"account": "example", "calendar": common::CALDAV_DEFAULT, "id": UID}),
    );
    assert_eq!(one["event"]["id"], UID);
    assert_eq!(one["event"]["title"], "Weekly sync");
    assert_eq!(one["event"]["start"], "2026-12-15T20:00:00Z");
    assert_eq!(one["event"]["calendar"], common::CALDAV_DEFAULT);

    let changes = mcp.structured(json!(21), "list_changes", json!({}));
    assert_eq!(changes["changes"].as_array().unwrap().len(), 6);
    assert_eq!(changes["has_more"], false);
    assert!(changes["cursor"].as_str().is_some(), "{changes}");

    let again = mcp.structured(json!(22), "sync", json!({"account": "example"}));
    assert_eq!(again["accounts"][0]["ok"], true);
    assert_eq!(again["accounts"][0]["upserted"], 0);

    assert_eq!(
        mcp.refused(
            json!(23),
            "get_event",
            json!({"account": "example", "calendar": common::CALDAV_DEFAULT, "id": "ghost"}),
        ),
        "No such event."
    );

    let (status, requests, stderr) = mcp.finish();
    assert!(status.success(), "stderr:\n{stderr}");
    assert_eq!(stderr, "", "the server wrote to stderr");
    // Two probes plus eleven tool calls plus one per upcoming page.
    assert_eq!(requests, 2 + 11 + pages);
}

#[test]
fn mcp_exits_zero_on_eof_and_answers_blank_lines_with_nothing() {
    let temp = common::Temp::new("mcp", "eof");
    let mut child = Command::new(common::binary())
        .arg("--profile")
        .arg(temp.profile())
        .args(["mcp"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(b"\n").unwrap();
        writeln!(stdin, "   ").unwrap();
        writeln!(
            stdin,
            r#"{{"jsonrpc":"2.0","id":1,"method":"ping","params":{{"_meta":{{}}}}}}"#
        )
        .unwrap();
    }
    let mut stdout = String::new();
    {
        use std::io::Read;
        child
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut stdout)
            .unwrap();
    }
    let status = child.wait().unwrap();
    assert!(status.success());
    let answers: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(answers.len(), 1, "stdout:\n{stdout}");
    assert_eq!(answers[0]["id"], 1);
    assert_eq!(answers[0]["error"]["code"], -32022);
}
