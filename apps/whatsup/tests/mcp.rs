#![allow(clippy::unwrap_used, clippy::expect_used)]

//! The mcp command: the two lines OpenCode really sends, then the tools it calls.

mod common;

use std::io::{Read, Write};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use whatsup_core::mcp::PROTOCOL_VERSION;
use whatsup_core::time::parse_rfc3339;

const DISCOVER_PROBE: &str = r#"{"jsonrpc":"2.0","id":"server-discover-probe-1","method":"server/discover","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"opencode","version":"2.5.0"},"io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{},"url":{}},"roots":{},"extensions":{"io.modelcontextprotocol/events":{}}}}}}"#;

const TOOLS_LIST_PROBE: &str = r#"{"method":"tools/list","jsonrpc":"2.0","id":0,"params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientInfo":{"name":"opencode","version":"2.5.0"},"io.modelcontextprotocol/clientCapabilities":{"elicitation":{"form":{},"url":{}},"roots":{},"extensions":{"io.modelcontextprotocol/events":{}}}}}}"#;

fn meta() -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion": PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientInfo": {"name": "opencode", "version": "2.5.0"},
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

fn call(id: i64, name: &str, arguments: Value) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments, "_meta": meta()},
    })
    .to_string()
}

#[test]
fn the_mcp_server_answers_the_opencode_transcript_and_marks_what_it_notifies() {
    let temp = common::Temp::new("mcp", "transcript");
    let log = temp.file("calls.txt");
    let notifier = common::script(
        temp.path(),
        "notify.sh",
        &format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >> '{}'\n", log.display()),
    );
    let start = parse_rfc3339("2026-12-12T12:30:00Z").unwrap();
    let later = parse_rfc3339("2026-12-13T09:00:00Z").unwrap();
    common::seed(
        &temp.profile(),
        "example",
        &[
            common::event("evt", "Standup", start, start + 1_800),
            common::event("brunch", "Brunch", later, later + 3_600),
        ],
    );

    let notify_arguments = json!({
        "title": "Standup at noon",
        "body": "Room 1",
        "events": [{
            "account": "example",
            "calendar": "work",
            "id": "evt",
            "start": "2026-12-12T12:30:00Z",
        }],
    });
    let lines = [
        DISCOVER_PROBE.to_owned(),
        TOOLS_LIST_PROBE.to_owned(),
        call(1, "upcoming", json!({"hours": 24})),
        call(2, "pending_reminders", json!({})),
        call(3, "notify", notify_arguments),
        call(4, "pending_reminders", json!({})),
    ];

    let mut child = Command::new(common::binary())
        .arg("--profile")
        .arg(temp.profile())
        .arg("--now")
        .arg(common::NOW)
        .args(["mcp", "--notifier"])
        .arg(&notifier)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    {
        let mut stdin = child.stdin.take().unwrap();
        for line in &lines {
            writeln!(stdin, "{line}").unwrap();
        }
    }
    let mut stdout = String::new();
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
    let mut stderr = String::new();
    child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr)
        .unwrap();
    let status = child.wait().unwrap();
    assert!(status.success(), "stderr:\n{stderr}");

    // stdout holds exactly one JSON line per request, and nothing else.
    let answers: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("stdout is not pure JSON lines"))
        .collect();
    assert_eq!(answers.len(), lines.len(), "stdout:\n{stdout}");
    assert_eq!(answers.len(), 6);
    assert_eq!(answers[0]["id"], "server-discover-probe-1");
    assert_eq!(
        answers[0]["result"]["supportedVersions"],
        json!([PROTOCOL_VERSION])
    );
    assert_eq!(answers[1]["id"], 0);
    assert_eq!(answers[1]["result"]["tools"].as_array().unwrap().len(), 6);
    for (index, id) in [1, 2, 3, 4].into_iter().enumerate() {
        assert_eq!(answers[index + 2]["id"], id);
        assert_eq!(answers[index + 2]["result"]["isError"], false);
    }

    // upcoming sees both events within a day.
    let upcoming = &answers[2]["result"]["structuredContent"]["events"];
    assert_eq!(upcoming.as_array().unwrap().len(), 2, "{upcoming}");
    assert_eq!(upcoming[0]["id"], "evt");
    assert_eq!(upcoming[1]["id"], "brunch");

    // pending sees only the event inside the lead window.
    let pending = &answers[3]["result"]["structuredContent"]["events"];
    assert_eq!(pending.as_array().unwrap().len(), 1, "{pending}");
    assert_eq!(pending[0]["id"], "evt");

    // notify ran the notifier and marked the event.
    assert_eq!(
        answers[4]["result"]["structuredContent"],
        json!({"notified": 1})
    );
    let logged: Vec<String> = std::fs::read_to_string(&log)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(logged[0], "--app-name=whatsup");
    assert_eq!(logged[1], "Standup at noon");
    assert_eq!(logged[2], "Room 1");

    // ... so a second pending_reminders is empty.
    let after = &answers[5]["result"]["structuredContent"]["events"];
    assert_eq!(after.as_array().unwrap().len(), 0, "{after}");
}

#[test]
fn mcp_exits_zero_on_eof_and_answers_blank_lines_with_nothing() {
    let temp = common::Temp::new("mcp", "eof");
    common::seed(&temp.profile(), "example", &[]);
    let mut child = Command::new(common::binary())
        .arg("--profile")
        .arg(temp.profile())
        .args(["mcp", "--notifier", "/bin/true"])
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
    child
        .stdout
        .take()
        .unwrap()
        .read_to_string(&mut stdout)
        .unwrap();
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
