#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Google Calendar end to end: the loopback OAuth flow against a fake server, then sync.

mod common;

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::Path;
use std::process::{Child, ChildStdout, Command, ExitStatus, Stdio};

use whatsup_core::google::{SCOPE_READ, SCOPE_WRITE};
use whatsup_core::http::percent_decode;
use whatsup_core::time::parse_rfc3339;
use whatsup_store::Reader;

const CALENDARS_PAGE1: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/google/calendar_list_page1.json");
const CALENDARS_PAGE2: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/google/calendar_list_page2.json");
const EVENTS_PAGE1: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/google/events_page1_timed.json");
const EVENTS_PAGE2: &str = include_str!(
    "../../../crates/whatsup-core/tests/fixtures/google/events_page2_allday_recurring_cancelled.json"
);

const JSON: &str = "application/json";
const TOKEN_ANSWER: &str =
    r#"{"access_token":"at-1","expires_in":3599,"token_type":"Bearer","refresh_token":"rt-1"}"#;

fn register_google(fake: &common::Fake) {
    fake.on(
        "GET",
        |target| target.contains("/calendarList?maxResults=250&pageToken="),
        200,
        JSON,
        CALENDARS_PAGE2,
    );
    fake.on(
        "GET",
        |target| target.contains("/calendarList?"),
        200,
        JSON,
        CALENDARS_PAGE1,
    );
    fake.on(
        "GET",
        |target| {
            target.contains("/events?")
                && target.contains("me%40example.com")
                && target.contains("pageToken=")
        },
        200,
        JSON,
        EVENTS_PAGE2,
    );
    fake.on(
        "GET",
        |target| target.contains("/events?") && target.contains("me%40example.com"),
        200,
        JSON,
        EVENTS_PAGE1,
    );
    fake.on("GET", |target| target.contains("/events?"), 200, JSON, "{}");
}

fn register_token(fake: &common::Fake, status: u16, body: &str) {
    fake.on(
        "POST",
        |target| target.ends_with("/token"),
        status,
        JSON,
        body,
    );
}

fn client_file(temp: &common::Temp) -> std::path::PathBuf {
    let path = temp.file("client.json");
    std::fs::write(
        &path,
        r#"{"installed":{"client_id":"id.apps.example.com","client_secret":"client-secret","auth_uri":"https://example.com/auth","token_uri":"https://example.com/token","redirect_uris":["http://127.0.0.1"]}}"#,
    )
    .unwrap();
    path
}

/// A sign-in in progress: the child is blocked waiting for its one loopback request.
struct SignIn {
    child: Child,
    stdout: BufReader<ChildStdout>,
    url: String,
}

fn start_sign_in(profile: &Path, client: &Path, base: &str) -> SignIn {
    start_sign_in_as(profile, client, base, "read-only")
}

fn start_sign_in_as(profile: &Path, client: &Path, base: &str, access: &str) -> SignIn {
    let mut child = Command::new(common::binary())
        .arg("--profile")
        .arg(profile)
        .args(["account", "add", "google", "work", "--client-file"])
        .arg(client)
        .arg("--api-base")
        .arg(base)
        .arg("--access")
        .arg(access)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    stdout.read_line(&mut line).unwrap();
    assert_eq!(line.trim_end(), "Open this URL in your browser to sign in:");
    line.clear();
    stdout.read_line(&mut line).unwrap();
    let url = line.trim_end().to_owned();
    assert!(url.starts_with("http://"), "unexpected authorize URL {url}");
    SignIn { child, stdout, url }
}

impl SignIn {
    fn finish(mut self) -> (ExitStatus, String, String) {
        let mut rest = String::new();
        self.stdout.read_to_string(&mut rest).unwrap();
        let status = self.child.wait().unwrap();
        let mut stderr = String::new();
        self.child
            .stderr
            .take()
            .unwrap()
            .read_to_string(&mut stderr)
            .unwrap();
        (status, rest, stderr)
    }
}

/// The decoded query of an authorize URL.
fn query(url: &str) -> Vec<(String, String)> {
    let query = url.split_once('?').expect("no query string").1;
    query
        .split('&')
        .map(|pair| {
            let (name, value) = pair.split_once('=').expect("a query parameter without =");
            (percent_decode(name), percent_decode(value))
        })
        .collect()
}

fn param<'a>(query: &'a [(String, String)], name: &str) -> &'a str {
    query
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
        .unwrap_or_else(|| panic!("no {name} parameter"))
}

/// Sends one GET to the loopback redirect URI and returns the page.
fn callback(redirect_uri: &str, parameters: &str) -> String {
    let port: u16 = redirect_uri
        .rsplit(':')
        .next()
        .expect("no port in the redirect URI")
        .parse()
        .expect("a non-numeric port");
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let request = format!(
        "GET /?{parameters} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).unwrap();
    response
}

#[test]
fn google_sign_in_then_sync_mirrors_the_calendar() {
    let temp = common::Temp::new("google", "sign-in");
    let fake = common::Fake::start();
    register_google(&fake);
    register_token(&fake, 200, TOKEN_ANSWER);
    let client = client_file(&temp);

    let sign_in = start_sign_in(&temp.profile(), &client, &format!("{}/base", fake.base()));
    let parameters = query(&sign_in.url);
    assert_eq!(param(&parameters, "client_id"), "id.apps.example.com");
    assert_eq!(param(&parameters, "response_type"), "code");
    assert_eq!(param(&parameters, "scope"), SCOPE_READ);
    assert_eq!(param(&parameters, "access_type"), "offline");
    assert_eq!(param(&parameters, "prompt"), "consent");
    assert_eq!(param(&parameters, "code_challenge_method"), "S256");
    let challenge = param(&parameters, "code_challenge").to_owned();
    assert_eq!(challenge.len(), 43, "{challenge}");
    assert!(
        challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
        "{challenge}"
    );
    let state = param(&parameters, "state").to_owned();
    assert_eq!(state.len(), 64);
    let redirect_uri = param(&parameters, "redirect_uri").to_owned();
    assert!(
        redirect_uri.starts_with("http://127.0.0.1:"),
        "{redirect_uri}"
    );
    assert!(
        sign_in
            .url
            .starts_with(&format!("{}/base/auth?", fake.base()))
    );

    let page = callback(&redirect_uri, &format!("state={state}&code=test-code"));
    assert!(page.starts_with("HTTP/1.1 200"), "{page}");
    assert!(
        page.contains("whatsup is signed in. You can close this tab."),
        "{page}"
    );

    let (status, stdout, stderr) = sign_in.finish();
    assert!(status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout, "account=work added kind=google access=read-only\n");
    assert_eq!(stderr, "");

    // The secret is locked down and holds the refresh token.
    use std::os::unix::fs::PermissionsExt;
    let dir = temp.profile().join("secrets");
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let file = dir.join("work.json");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let secret: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(secret["client_id"], "id.apps.example.com");
    assert_eq!(secret["client_secret"], "client-secret");
    assert_eq!(secret["refresh_token"], "rt-1");

    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(
        list.stdout,
        format!(
            "name=work kind=google access=read-only username= url={}/base\n",
            fake.base()
        )
    );

    // The exchange carried the authorization code and the PKCE verifier.
    let requests = fake.requests();
    let exchange = requests
        .iter()
        .find(|request| {
            request.method == "POST" && request.body.contains("grant_type=authorization_code")
        })
        .expect("no code exchange");
    assert!(
        exchange.body.contains("code=test-code"),
        "{}",
        exchange.body
    );
    assert!(
        exchange.body.contains("code_verifier="),
        "{}",
        exchange.body
    );

    // Sync refreshes the token, then fetches the calendar list and the events.
    let sync = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    sync.success();
    assert_eq!(
        sync.stdout,
        "account=work ok=true events=3 upserted=3 deleted=0 incomplete=0 warnings=0\n"
    );

    let requests = fake.requests();
    let refresh = requests
        .iter()
        .find(|request| {
            request.method == "POST" && request.body.contains("grant_type=refresh_token")
        })
        .expect("no refresh request");
    assert!(
        refresh.body.contains("refresh_token=rt-1"),
        "{}",
        refresh.body
    );
    let events = requests
        .iter()
        .filter(|request| request.method == "GET" && request.target.contains("/events?"))
        .collect::<Vec<_>>();
    // Four calendars, and the first one is fetched over two pages.
    assert_eq!(events.len(), 5);
    for request in &events {
        assert_eq!(
            request.header("authorization"),
            Some("Bearer at-1"),
            "{}",
            request.target
        );
        assert!(
            request.target.contains("singleEvents=true"),
            "{}",
            request.target
        );
    }

    let reader = Reader::open(&temp.profile()).unwrap();
    let stored = reader.all_events().unwrap();
    assert_eq!(stored.len(), 3);
    let seen: BTreeSet<(String, String)> = stored
        .iter()
        .map(|event| (event.key.calendar.clone(), event.key.id.clone()))
        .collect();
    let expected: BTreeSet<(String, String)> = [
        ("me@example.com", "6r8j2v1q3h9m4k5n7p0s2t4u6v"),
        ("me@example.com", "adac0ffe1234"),
        (
            "me@example.com",
            "6r8j2v1q3h9m4k5n7p0s2t4u6v_20261222T200000Z",
        ),
    ]
    .into_iter()
    .map(|(calendar, id)| (calendar.to_owned(), id.to_owned()))
    .collect();
    assert_eq!(seen, expected);

    let by_id = |id: &str| stored.iter().find(|event| event.key.id == id).unwrap();
    let one_to_one = by_id("6r8j2v1q3h9m4k5n7p0s2t4u6v");
    assert_eq!(one_to_one.title, "1:1 with Sam");
    assert_eq!(
        one_to_one.start,
        parse_rfc3339("2026-12-15T20:00:00Z").unwrap()
    );
    assert_eq!(
        one_to_one.end,
        parse_rfc3339("2026-12-15T20:30:00Z").unwrap()
    );
    let birthday = by_id("adac0ffe1234");
    assert!(birthday.all_day);
    assert_eq!(
        birthday.start,
        parse_rfc3339("2026-12-24T00:00:00Z").unwrap()
    );
    assert!(!birthday.busy);
    let weekly = by_id("6r8j2v1q3h9m4k5n7p0s2t4u6v_20261222T200000Z");
    assert_eq!(weekly.title, "Weekly sync");

    let calendars = reader.calendars().unwrap();
    assert_eq!(calendars.len(), 4);
    assert!(
        calendars
            .iter()
            .any(|(_, calendar)| calendar.name == "Team (read only)")
    );

    // A second sync of unchanged data changes nothing.
    let again = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    again.success();
    assert_eq!(
        again.stdout,
        "account=work ok=true events=3 upserted=0 deleted=0 incomplete=0 warnings=0\n"
    );
}

#[test]
fn a_failure_on_a_paged_events_request_stores_no_query_string() {
    let temp = common::Temp::new("google", "paged-failure");
    let fake = common::Fake::start();
    register_google(&fake);
    register_token(&fake, 200, TOKEN_ANSWER);
    let client = client_file(&temp);

    let sign_in = start_sign_in(&temp.profile(), &client, &format!("{}/base", fake.base()));
    let parameters = query(&sign_in.url);
    let redirect_uri = param(&parameters, "redirect_uri").to_owned();
    let state = param(&parameters, "state").to_owned();
    let page = callback(&redirect_uri, &format!("state={state}&code=test-code"));
    assert!(page.contains("whatsup is signed in"), "{page}");
    let (status, _stdout, stderr) = sign_in.finish();
    assert!(status.success(), "{stderr}");

    // The calendar list pages as usual; the first calendar's events page names a page token,
    // and the request carrying it is answered 500.
    fake.reset();
    register_token(&fake, 200, TOKEN_ANSWER);
    fake.on(
        "GET",
        |target| target.contains("/calendarList?maxResults=250&pageToken="),
        200,
        JSON,
        CALENDARS_PAGE2,
    );
    fake.on(
        "GET",
        |target| target.contains("/calendarList?"),
        200,
        JSON,
        CALENDARS_PAGE1,
    );
    fake.on(
        "GET",
        |target| target.contains("/events?") && target.contains("pageToken=SECRETPAGE"),
        500,
        "text/plain",
        "boom",
    );
    fake.on(
        "GET",
        |target| target.contains("/events?"),
        200,
        JSON,
        r#"{"items":[],"nextPageToken":"SECRETPAGE"}"#,
    );

    let sync = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    sync.failed();
    assert!(
        sync.stdout.starts_with("account=work ok=false"),
        "{}",
        sync.stdout
    );
    assert!(
        fake.requests()
            .iter()
            .any(|request| request.target.contains("pageToken=SECRETPAGE")),
        "the fake never saw the paged request"
    );

    let reader = Reader::open(&temp.profile()).unwrap();
    let states = reader.sync_states().unwrap();
    assert_eq!(states.len(), 1);
    assert!(!states[0].ok);
    assert!(
        states[0].message.contains("answered 500"),
        "{:?}",
        states[0].message
    );
    for text in [&sync.stderr, &states[0].message] {
        assert!(!text.contains("pageToken"), "{text}");
        assert!(!text.contains("SECRETPAGE"), "{text}");
        assert!(!text.contains('?'), "{text}");
    }
}

#[test]
fn a_callback_with_the_wrong_state_stores_nothing() {
    let temp = common::Temp::new("google", "wrong-state");
    let fake = common::Fake::start();
    register_google(&fake);
    register_token(&fake, 200, TOKEN_ANSWER);
    let client = client_file(&temp);

    let sign_in = start_sign_in(&temp.profile(), &client, &format!("{}/base", fake.base()));
    let parameters = query(&sign_in.url);
    let redirect_uri = param(&parameters, "redirect_uri").to_owned();
    let page = callback(&redirect_uri, "state=not-the-state&code=test-code");
    assert!(page.contains("whatsup refused the sign-in"), "{page}");
    assert!(page.contains("state does not match"), "{page}");

    let (status, stdout, stderr) = sign_in.finish();
    assert!(!status.success(), "stdout:\n{stdout}");
    assert!(stderr.contains("state does not match"), "{stderr}");
    assert!(stderr.starts_with("whatsup: "), "{stderr}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");

    assert!(!temp.profile().join("secrets").join("work.json").exists());
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(list.stdout, "");
    assert!(
        !fake
            .requests()
            .iter()
            .any(|request| request.method == "POST"),
        "a refused sign-in must not talk to the token endpoint"
    );
}

#[test]
fn a_dead_refresh_token_fails_the_sync_and_is_recorded() {
    let temp = common::Temp::new("google", "invalid-grant");
    let fake = common::Fake::start();
    register_google(&fake);
    register_token(&fake, 200, TOKEN_ANSWER);
    let client = client_file(&temp);

    let sign_in = start_sign_in(&temp.profile(), &client, &format!("{}/base", fake.base()));
    let parameters = query(&sign_in.url);
    let redirect_uri = param(&parameters, "redirect_uri").to_owned();
    let state = param(&parameters, "state").to_owned();
    let page = callback(&redirect_uri, &format!("state={state}&code=test-code"));
    assert!(page.contains("whatsup is signed in"), "{page}");
    let (status, _stdout, stderr) = sign_in.finish();
    assert!(status.success(), "{stderr}");

    fake.reset();
    register_token(
        &fake,
        400,
        r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#,
    );
    let sync = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    sync.failed();
    assert!(
        sync.stdout.starts_with("account=work ok=false events=0"),
        "{}",
        sync.stdout
    );
    assert!(sync.stderr.contains("invalid_grant"), "{}", sync.stderr);
    assert!(
        sync.stderr
            .contains("whatsup account add google work --client-file FILE"),
        "{}",
        sync.stderr
    );
    // The endpoint's own description is not repeated, in the terminal or in the database.
    assert!(
        !sync.stderr.contains("Token has been expired or revoked."),
        "{}",
        sync.stderr
    );

    let reader = Reader::open(&temp.profile()).unwrap();
    let states = reader.sync_states().unwrap();
    assert_eq!(states.len(), 1);
    assert_eq!(states[0].account, "work");
    assert!(!states[0].ok);
    assert!(
        states[0].message.contains("invalid_grant"),
        "{:?}",
        states[0].message
    );
    assert!(
        !states[0]
            .message
            .contains("Token has been expired or revoked."),
        "{:?}",
        states[0].message
    );
    assert_eq!(states[0].at, common::now_epoch());
}

#[test]
fn modify_access_asks_for_the_write_scope_and_stores_it() {
    let temp = common::Temp::new("google", "modify");
    let fake = common::Fake::start();
    register_google(&fake);
    register_token(
        &fake,
        200,
        &format!(
            r#"{{"access_token":"at-1","expires_in":3599,"refresh_token":"rt-1","scope":"{SCOPE_WRITE}"}}"#
        ),
    );
    let client = client_file(&temp);

    let sign_in = start_sign_in_as(
        &temp.profile(),
        &client,
        &format!("{}/base", fake.base()),
        "modify",
    );
    let parameters = query(&sign_in.url);
    assert_eq!(param(&parameters, "scope"), SCOPE_WRITE);
    let redirect_uri = param(&parameters, "redirect_uri").to_owned();
    let state = param(&parameters, "state").to_owned();
    let page = callback(&redirect_uri, &format!("state={state}&code=test-code"));
    assert!(page.contains("whatsup is signed in"), "{page}");

    let (status, stdout, stderr) = sign_in.finish();
    assert!(status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert_eq!(stdout, "account=work added kind=google access=modify\n");

    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(
        list.stdout,
        format!(
            "name=work kind=google access=modify username= url={}/base\n",
            fake.base()
        )
    );
    let accounts = std::fs::read_to_string(temp.profile().join("accounts.json")).unwrap();
    assert!(accounts.contains("\"access\": \"modify\""), "{accounts}");
}

#[test]
fn a_token_answer_granting_less_than_asked_stores_nothing() {
    let temp = common::Temp::new("google", "short-scope");
    let fake = common::Fake::start();
    register_google(&fake);
    register_token(
        &fake,
        200,
        &format!(
            r#"{{"access_token":"at-1","expires_in":3599,"refresh_token":"rt-1","scope":"{SCOPE_READ}"}}"#
        ),
    );
    let client = client_file(&temp);

    let sign_in = start_sign_in_as(
        &temp.profile(),
        &client,
        &format!("{}/base", fake.base()),
        "modify",
    );
    let parameters = query(&sign_in.url);
    assert_eq!(param(&parameters, "scope"), SCOPE_WRITE);
    let redirect_uri = param(&parameters, "redirect_uri").to_owned();
    let state = param(&parameters, "state").to_owned();
    let page = callback(&redirect_uri, &format!("state={state}&code=test-code"));
    assert!(page.contains("whatsup is signed in"), "{page}");

    let (status, stdout, stderr) = sign_in.finish();
    assert!(!status.success(), "stdout:\n{stdout}");
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("whatsup: "), "{stderr}");
    assert!(
        stderr.contains("https://www.googleapis.com/auth/calendar.events"),
        "the refusal names what was not granted: {stderr}"
    );
    assert!(stderr.contains("nothing was stored"), "{stderr}");

    assert!(!temp.profile().join("secrets").join("work.json").exists());
    assert!(!temp.profile().join("accounts.json").exists());
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(list.stdout, "");
}
