//! Shared test plumbing: a temp profile directory, a fake HTTP/1.1 server and the binary.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use whatsup_core::event::{Calendar, Event, EventKey, Response, Status};
use whatsup_core::sync::SyncPlan;
use whatsup_store::{Access, Account, AccountKind, Store, SyncState};

/// The binary under test.
pub fn binary() -> &'static str {
    env!("CARGO_BIN_EXE_whatsup")
}

/// A temporary directory, removed when the test ends.
pub struct Temp {
    base: PathBuf,
}

impl Temp {
    pub fn new(area: &str, test: &str) -> Temp {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base = std::env::temp_dir().join(format!(
            "whatsup-{area}-{test}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&base).unwrap();
        Temp { base }
    }

    pub fn path(&self) -> &Path {
        &self.base
    }

    pub fn profile(&self) -> PathBuf {
        self.base.join("profile")
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.base.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.base));
    }
}

/// One request the fake server saw.
#[derive(Clone, Debug)]
pub struct Recorded {
    pub method: String,
    pub target: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

type Matcher = Box<dyn Fn(&str) -> bool + Send + 'static>;

struct Route {
    method: String,
    matches: Matcher,
    status: u16,
    content_type: String,
    body: String,
}

/// A fake HTTP/1.1 server on 127.0.0.1:0: canned answers chosen by method and target,
/// every request recorded, every answer `Connection: close`.
pub struct Fake {
    addr: SocketAddr,
    routes: Arc<Mutex<Vec<Route>>>,
    seen: Arc<Mutex<Vec<Recorded>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Fake {
    pub fn start() -> Fake {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let routes: Arc<Mutex<Vec<Route>>> = Arc::new(Mutex::new(Vec::new()));
        let seen: Arc<Mutex<Vec<Recorded>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let routes = Arc::clone(&routes);
            let seen = Arc::clone(&seen);
            let stop = Arc::clone(&stop);
            thread::spawn(move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _address)) => serve(stream, &routes, &seen),
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            })
        };
        Fake {
            addr,
            routes,
            seen,
            stop,
            thread: Some(thread),
        }
    }

    /// The URL the server listens on, without a trailing slash.
    pub fn base(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Answers requests whose method matches and whose target satisfies `matches`.
    pub fn on<F>(&self, method: &str, matches: F, status: u16, content_type: &str, body: &str)
    where
        F: Fn(&str) -> bool + Send + 'static,
    {
        self.routes.lock().unwrap().push(Route {
            method: method.to_owned(),
            matches: Box::new(matches),
            status,
            content_type: content_type.to_owned(),
            body: body.to_owned(),
        });
    }

    /// Answers requests whose target is exactly `path`.
    pub fn on_path(&self, method: &str, path: &str, status: u16, content_type: &str, body: &str) {
        let path = path.to_owned();
        self.on(
            method,
            move |target| target == path,
            status,
            content_type,
            body,
        );
    }

    /// Forgets every answer, as a server whose data changed would.
    pub fn reset(&self) {
        self.routes.lock().unwrap().clear();
    }

    pub fn requests(&self) -> Vec<Recorded> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            drop(thread.join());
        }
    }
}

fn serve(mut stream: TcpStream, routes: &Mutex<Vec<Route>>, seen: &Mutex<Vec<Recorded>>) {
    drop(stream.set_read_timeout(Some(Duration::from_secs(5))));
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    seen.lock().unwrap().push(request.clone());
    let answer = {
        let routes = routes.lock().unwrap();
        routes
            .iter()
            .find(|route| route.method == request.method && (route.matches)(&request.target))
            .map(|route| (route.status, route.content_type.clone(), route.body.clone()))
    };
    let (status, content_type, body) = answer.unwrap_or((
        404,
        "text/plain".to_owned(),
        format!("the fake server has no answer for {}", request.target),
    ));
    let reason = match status {
        200 => "OK",
        207 => "Multi-Status",
        400 => "Bad Request",
        401 => "Unauthorized",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    drop(stream.write_all(head.as_bytes()));
    drop(stream.write_all(body.as_bytes()));
    drop(stream.flush());
}

fn read_request(stream: &mut TcpStream) -> Option<Recorded> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 4096];
    let split = loop {
        if let Some(position) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break position;
        }
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            return None;
        }
        buffer.extend_from_slice(&chunk[..read]);
    };
    let head = String::from_utf8_lossy(&buffer[..split]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split(' ');
    let method = parts.next()?.to_owned();
    let target = parts.next()?.to_owned();
    let mut headers = Vec::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    let length = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body = buffer[split + 4..].to_vec();
    while body.len() < length {
        let read = stream.read(&mut chunk).ok()?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    Some(Recorded {
        method,
        target,
        headers,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

/// The result of one run of the binary.
pub struct Run {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl Run {
    pub fn success(&self) -> &Run {
        assert!(
            self.status.success(),
            "whatsup failed\nstdout:\n{}\nstderr:\n{}",
            self.stdout,
            self.stderr
        );
        self
    }

    pub fn failed(&self) -> &Run {
        assert!(
            !self.status.success(),
            "whatsup unexpectedly succeeded\nstdout:\n{}\nstderr:\n{}",
            self.stdout,
            self.stderr
        );
        self
    }
}

/// Runs the binary against `profile` with no stdin.
pub fn run(profile: &Path, now: Option<&str>, args: &[&str]) -> Run {
    run_with_stdin(profile, now, args, "")
}

/// Runs the binary against `profile`, feeding `stdin` and closing it.
pub fn run_with_stdin(profile: &Path, now: Option<&str>, args: &[&str], stdin: &str) -> Run {
    let mut command = Command::new(binary());
    command.arg("--profile").arg(profile);
    if let Some(now) = now {
        command.arg("--now").arg(now);
    }
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();
    if let Some(mut handle) = child.stdin.take() {
        handle.write_all(stdin.as_bytes()).unwrap();
    }
    let output = child.wait_with_output().unwrap();
    Run {
        status: output.status,
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// Writes an executable shell script holding `body`.
pub fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

/// One timed event in the `example` account on the `work` calendar.
pub fn event(id: &str, title: &str, start: i64, end: i64) -> Event {
    Event {
        key: EventKey {
            account: "example".to_owned(),
            calendar: "work".to_owned(),
            id: id.to_owned(),
        },
        uid: format!("{id}@example.com"),
        title: title.to_owned(),
        location: "Room 1".to_owned(),
        description: String::new(),
        start,
        end,
        all_day: false,
        status: Status::Confirmed,
        response: Response::Accepted,
        busy: true,
        url: String::new(),
    }
}

/// Puts an account and its events straight into a profile, without any network.
pub fn seed(profile: &Path, name: &str, events: &[Event]) {
    let mut store = Store::open(profile).unwrap();
    let lock = whatsup_store::ProfileLock::acquire(profile).unwrap();
    whatsup_store::put_account(
        &lock,
        &Account {
            name: name.to_owned(),
            kind: AccountKind::Caldav,
            url: String::new(),
            username: name.to_owned(),
            access: Access::Modify,
            secret: format!("file:{name}.json"),
        },
    )
    .unwrap();
    let mut calendars: Vec<Calendar> = Vec::new();
    for event in events {
        let calendar = Calendar {
            id: event.key.calendar.clone(),
            name: event.key.calendar.clone(),
        };
        if !calendars.iter().any(|known| known.id == calendar.id) {
            calendars.push(calendar);
        }
    }
    let plan = SyncPlan {
        upsert: events.to_vec(),
        delete: Vec::new(),
    };
    let state = SyncState {
        account: name.to_owned(),
        at: 1_796_500_000,
        ok: true,
        message: String::new(),
        events: events.len() as i64,
    };
    store.apply_sync(name, &calendars, &plan, &state).unwrap();
}

/// `2026-12-12T12:00:00Z`, the instant most tests pretend it is.
pub const NOW: &str = "2026-12-12T12:00:00Z";

/// The epoch of [`NOW`].
pub fn now_epoch() -> i64 {
    whatsup_core::time::parse_rfc3339(NOW).unwrap()
}

/// The CalDAV fixtures the fake server answers during discovery.
const PRINCIPAL_XML: &str =
    include_str!("../../../../crates/whatsup-core/tests/fixtures/caldav/propfind_principal.xml");
const HOME_XML: &str =
    include_str!("../../../../crates/whatsup-core/tests/fixtures/caldav/propfind_home.xml");
const CALENDARS_XML: &str =
    include_str!("../../../../crates/whatsup-core/tests/fixtures/caldav/propfind_calendars.xml");

/// The XML content type the fixtures use.
pub const XML: &str = "application/xml; charset=utf-8";

/// The two calendars the CalDAV fixtures list, by the id the sync stores.
pub const CALDAV_DEFAULT: &str = "/dav/calendars/user/kittens@example.com/Default";
pub const CALDAV_PERSONAL: &str = "/dav/calendars/user/kittens@example.com/Personal";

/// Serves the three CalDAV discovery answers: principal, home set and calendar list.
pub fn register_caldav_discovery(fake: &Fake) {
    fake.on_path("PROPFIND", "/", 207, XML, PRINCIPAL_XML);
    fake.on_path(
        "PROPFIND",
        "/dav/principals/user/kittens@example.com/",
        207,
        XML,
        HOME_XML,
    );
    fake.on_path(
        "PROPFIND",
        "/dav/calendars/user/kittens@example.com/",
        207,
        XML,
        CALENDARS_XML,
    );
}

/// Serves one REPORT answer per fixture calendar.
pub fn register_caldav_reports(fake: &Fake, default_answer: &str, personal_answer: &str) {
    fake.on_path(
        "REPORT",
        &format!("{CALDAV_DEFAULT}/"),
        207,
        XML,
        default_answer,
    );
    fake.on_path(
        "REPORT",
        &format!("{CALDAV_PERSONAL}/"),
        207,
        XML,
        personal_answer,
    );
}

/// Answers a REPORT for the Default calendar with `status` instead of a body.
pub fn refuse_default_report(fake: &Fake, status: u16) {
    fake.on_path(
        "REPORT",
        &format!("{CALDAV_DEFAULT}/"),
        status,
        "text/plain",
        "refused",
    );
}

/// Serves the whole CalDAV conversation with one answer per fixture calendar.
pub fn register_caldav(fake: &Fake, default_answer: &str, personal_answer: &str) {
    register_caldav_discovery(fake);
    register_caldav_reports(fake, default_answer, personal_answer);
}

/// Adds a CalDAV account that points at `url`, with `password` on stdin.
pub fn add_caldav(temp: &Temp, name: &str, url: &str, user: &str, password: &str) -> Run {
    run_with_stdin(
        &temp.profile(),
        None,
        &[
            "account", "add", "caldav", name, "--url", url, "--user", user,
        ],
        &format!("{password}\n"),
    )
}

/// Adds a CalDAV account whose access is `access` (read-only or modify).
pub fn add_caldav_with_access(
    temp: &Temp,
    name: &str,
    url: &str,
    user: &str,
    password: &str,
    access: &str,
) -> Run {
    run_with_stdin(
        &temp.profile(),
        None,
        &[
            "account", "add", "caldav", name, "--url", url, "--user", user, "--access", access,
        ],
        &format!("{password}\n"),
    )
}

/// Writes the grants file straight, as `agents allow` would after a person confirmed.
pub fn write_grant(profile: &Path, client: &str, write: bool) {
    write_grants(profile, &[(client, write)]);
}

/// Writes the grants file with every entry of `grants`.
pub fn write_grants(profile: &Path, grants: &[(&str, bool)]) {
    std::fs::create_dir_all(profile).unwrap();
    let clients: serde_json::Map<String, serde_json::Value> = grants
        .iter()
        .map(|(client, write)| ((*client).to_owned(), serde_json::json!({"write": write})))
        .collect();
    let value = serde_json::json!({"clients": clients});
    std::fs::write(profile.join(GRANTS_FILE), value.to_string()).unwrap();
}

/// The grants file the binary reads and writes.
pub const GRANTS_FILE: &str = "agent-clients.json";

/// Removes the grants file, as a profile where nobody was ever allowed.
pub fn remove_grants(profile: &Path) {
    match std::fs::remove_file(profile.join(GRANTS_FILE)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => panic!("cannot remove the grants file: {error}"),
    }
}

/// `xml` with the `<D:response>` holding `needle` cut out, as a server that dropped a
/// resource answers.
pub fn without_resource(xml: &str, needle: &str) -> String {
    let marker = xml
        .find(needle)
        .unwrap_or_else(|| panic!("the fixture has no {needle:?}"));
    let start = xml[..marker].rfind("<D:response>").expect("no opening tag");
    let close = xml[marker..].find("</D:response>").expect("no closing tag")
        + marker
        + "</D:response>".len();
    format!("{}{}", &xml[..start], &xml[close..])
}

/// The `params._meta` block a real client sends: the one revision and the client identity.
pub fn meta() -> serde_json::Value {
    serde_json::json!({
        "io.modelcontextprotocol/protocolVersion": whatsup_core::mcp::PROTOCOL_VERSION,
        "io.modelcontextprotocol/clientInfo": {"name": "opencode", "version": "2.5.0"},
        "io.modelcontextprotocol/clientCapabilities": {},
    })
}

/// A running `whatsup mcp` child: one JSON line in, one JSON line out.
pub struct Mcp {
    child: Option<Child>,
    stdin: Option<std::process::ChildStdin>,
    stdout: BufReader<std::process::ChildStdout>,
    ids: Vec<serde_json::Value>,
}

impl Mcp {
    /// Starts `whatsup mcp` on `profile` with the clock fixed to `now`.
    pub fn start(profile: &Path, now: &str) -> Mcp {
        Mcp::spawn(profile, now, None)
    }

    /// Starts `whatsup mcp --client CLIENT`, the only form a grant can apply to.
    pub fn start_with_client(profile: &Path, now: &str, client: &str) -> Mcp {
        Mcp::spawn(profile, now, Some(client))
    }

    fn spawn(profile: &Path, now: &str, client: Option<&str>) -> Mcp {
        let mut command = Command::new(binary());
        command
            .arg("--profile")
            .arg(profile)
            .arg("--now")
            .arg(now)
            .arg("mcp");
        if let Some(client) = client {
            command.arg("--client").arg(client);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("cannot start whatsup mcp");
        let stdin = child.stdin.take().expect("no mcp stdin");
        let stdout = BufReader::new(child.stdout.take().expect("no mcp stdout"));
        Mcp {
            child: Some(child),
            stdin: Some(stdin),
            stdout,
            ids: Vec::new(),
        }
    }

    /// Writes one line and reads the one answer it produced.
    pub fn ask(&mut self, line: &str) -> serde_json::Value {
        {
            let stdin = self.stdin.as_mut().expect("the mcp stdin is open");
            writeln!(stdin, "{line}").expect("cannot write to the mcp server");
            stdin.flush().expect("cannot flush the mcp server");
        }
        let mut answer = String::new();
        self.stdout
            .read_line(&mut answer)
            .expect("cannot read the mcp answer");
        let value: serde_json::Value = match serde_json::from_str(answer.trim_end()) {
            Ok(value) => value,
            Err(error) => panic!("stdout is not one JSON line ({error}): {answer:?}"),
        };
        assert_eq!(value["jsonrpc"], "2.0", "not a JSON-RPC answer: {value}");
        self.ids
            .push(value.get("id").cloned().unwrap_or(serde_json::Value::Null));
        value
    }

    /// One request with its `_meta`, asserting the answer echoes the id.
    pub fn request(
        &mut self,
        id: serde_json::Value,
        method: &str,
        params: serde_json::Value,
    ) -> serde_json::Value {
        let message = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let answer = self.ask(&message.to_string());
        assert_eq!(answer["id"], id, "the answer lost the id: {answer}");
        answer
    }

    /// One `tools/call`, returning its result object.
    pub fn tool(
        &mut self,
        id: serde_json::Value,
        name: &str,
        arguments: serde_json::Value,
    ) -> serde_json::Value {
        let answer = self.request(
            id,
            "tools/call",
            serde_json::json!({"name": name, "arguments": arguments, "_meta": meta()}),
        );
        assert!(
            answer.get("error").is_none(),
            "the call was rejected: {answer}"
        );
        answer["result"].clone()
    }

    /// The structured content of a call that must succeed.
    pub fn structured(
        &mut self,
        id: serde_json::Value,
        name: &str,
        arguments: serde_json::Value,
    ) -> serde_json::Value {
        let result = self.tool(id, name, arguments);
        assert_eq!(result["isError"], false, "the call was refused: {result}");
        result["structuredContent"].clone()
    }

    /// The sentence of a call that must be refused with `isError: true`.
    pub fn refused(
        &mut self,
        id: serde_json::Value,
        name: &str,
        arguments: serde_json::Value,
    ) -> String {
        let result = self.tool(id, name, arguments);
        assert_eq!(
            result["isError"], true,
            "the call was not refused: {result}"
        );
        assert!(
            result.get("structuredContent").is_none(),
            "a refusal carries no structured content: {result}"
        );
        result["content"][0]["text"]
            .as_str()
            .expect("a refusal is one text")
            .to_owned()
    }

    /// Closes stdin, so the server ends, and reports what else it printed.
    pub fn finish(mut self) -> (ExitStatus, usize, String) {
        drop(self.stdin.take());
        let mut rest = String::new();
        self.stdout
            .read_to_string(&mut rest)
            .expect("cannot drain the mcp stdout");
        let mut child = self.child.take().expect("the mcp child is still here");
        let mut stderr = String::new();
        child
            .stderr
            .take()
            .expect("no mcp stderr")
            .read_to_string(&mut stderr)
            .expect("cannot read the mcp stderr");
        let status = child.wait().expect("cannot wait for the mcp server");
        assert!(
            rest.is_empty(),
            "stdout carried lines no request asked for: {rest:?}"
        );
        (status, self.ids.len(), stderr)
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            drop(child.kill());
            drop(child.wait());
        }
    }
}
