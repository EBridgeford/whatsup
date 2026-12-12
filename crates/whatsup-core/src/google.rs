//! Google Calendar REST v3 and the installed-app OAuth loopback flow (all pure).
//!
//! Everything here is sans-IO: request builders return `http::HttpRequest` values, response
//! parsers take bytes, and `GoogleSync` is a protocol machine that emits one request per step.

use serde_json::{Map, Value};

use crate::event::{Calendar, Event, EventKey, Fetched, Response, Status, Window};
use crate::http::{
    HttpRequest, HttpResponse, Machine, SourceError, Step, percent_decode, percent_encode,
    without_query,
};
use crate::time::{format_rfc3339_utc, parse_date, parse_rfc3339};

/// The OAuth scope for reading calendars, which every account needs.
pub const SCOPE_READ: &str = "https://www.googleapis.com/auth/calendar.readonly";

/// The OAuth scope for reading calendars and creating events in them.
///
/// `calendar.events` alone covers `events.list` and `events.insert` but not
/// `calendarList.list`, which listing calendars needs; `calendar.calendarlist.readonly`
/// covers that. Neither includes plain `calendar.readonly`.
pub const SCOPE_WRITE: &str = "https://www.googleapis.com/auth/calendar.calendarlist.readonly https://www.googleapis.com/auth/calendar.events";

/// The scope to ask for: [`SCOPE_WRITE`] when the account may be written to, else [`SCOPE_READ`].
pub fn scope(writable: bool) -> &'static str {
    if writable { SCOPE_WRITE } else { SCOPE_READ }
}

/// The three Google URLs a sync talks to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoogleEndpoints {
    pub auth: String,
    pub token: String,
    pub api: String,
}

impl Default for GoogleEndpoints {
    fn default() -> Self {
        Self {
            auth: "https://accounts.google.com/o/oauth2/v2/auth".to_owned(),
            token: "https://oauth2.googleapis.com/token".to_owned(),
            api: "https://www.googleapis.com/calendar/v3".to_owned(),
        }
    }
}

/// An OAuth answer from the token endpoint.
#[derive(Clone, PartialEq, Eq)]
pub struct Token {
    pub access_token: String,
    pub expires_in: i64,
    pub refresh_token: Option<String>,
    /// The scopes the answer says were granted, when the endpoint names them.
    pub scope: Option<String>,
}

/// Prints as `<redacted>`, for the fields that carry credentials.
struct Redacted;

impl std::fmt::Debug for Redacted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Prints the token answer without its credentials.
impl std::fmt::Debug for Token {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Token")
            .field("access_token", &Redacted)
            .field("expires_in", &self.expires_in)
            .field(
                "refresh_token",
                &self.refresh_token.as_ref().map(|_| Redacted),
            )
            .field("scope", &self.scope)
            .finish()
    }
}

/// Whether `token_scope` covers every space-separated scope in `wanted`.
///
/// An empty `wanted` is trivially covered; a token answer that names no scope covers nothing.
pub fn granted(token_scope: &str, wanted: &str) -> bool {
    let available: Vec<&str> = token_scope.split_whitespace().collect();
    wanted
        .split_whitespace()
        .all(|scope| available.contains(&scope))
}

/// Reads Google's downloaded client JSON; only the `installed` kind is usable here.
pub fn parse_client_file(json: &str) -> Result<(String, String), SourceError> {
    let value: Value = serde_json::from_str(json)
        .map_err(|error| SourceError::Malformed(format!("client file is not JSON: {error}")))?;
    let Some(installed) = value.get("installed") else {
        let hint = if value.get("web").is_some() {
            "it describes a web client; download a desktop-app client instead"
        } else {
            "it has no installed client section"
        };
        return Err(SourceError::Malformed(format!(
            "client file cannot be used: {hint}"
        )));
    };
    let field = |name: &str| -> Result<String, SourceError> {
        installed
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| SourceError::Malformed(format!("client file has no usable {name}")))
    };
    Ok((field("client_id")?, field("client_secret")?))
}

/// The consent-page URL a browser is sent to, asking for `scope`.
pub fn authorize_url(
    ep: &GoogleEndpoints,
    client_id: &str,
    redirect_uri: &str,
    state: &str,
    code_challenge: &str,
    scope: &str,
) -> String {
    let params = [
        ("client_id", client_id),
        ("redirect_uri", redirect_uri),
        ("response_type", "code"),
        ("scope", scope),
        ("access_type", "offline"),
        ("prompt", "consent"),
        ("state", state),
        ("code_challenge", code_challenge),
        ("code_challenge_method", "S256"),
    ];
    let query: Vec<String> = params
        .iter()
        .map(|(name, value)| format!("{name}={}", percent_encode(value)))
        .collect();
    format!("{}?{}", ep.auth, query.join("&"))
}

/// The `error` codes an OAuth 2.0 sign-in redirect may carry, from RFC 6749 section 4.1.2.1.
const CALLBACK_ERRORS: [&str; 7] = [
    "invalid_request",
    "unauthorized_client",
    "access_denied",
    "unsupported_response_type",
    "invalid_scope",
    "server_error",
    "temporarily_unavailable",
];

/// Reads the loopback redirect target (`/?state=..&code=..`) and returns the code.
///
/// An `error=` parameter or a state mismatch is reported as `SourceError::Auth`. Only a
/// code from RFC 6749 section 4.1.2.1 is echoed; the redirect's own `error_description` is
/// never read, because the page that sends it controls the words.
pub fn parse_callback(target: &str, expected_state: &str) -> Result<String, SourceError> {
    let Some((_path, query)) = target.split_once('?') else {
        return Err(SourceError::Auth(
            "the sign-in redirect carried no query string".to_owned(),
        ));
    };
    let mut state: Option<String> = None;
    let mut code: Option<String> = None;
    let mut error: Option<String> = None;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (name, raw) = match pair.split_once('=') {
            Some((name, value)) => (percent_decode(name), value),
            None => (percent_decode(pair), ""),
        };
        let value = percent_decode(raw);
        match name.as_str() {
            "state" if state.is_none() => state = Some(value),
            "code" if code.is_none() => code = Some(value),
            "error" if error.is_none() => error = Some(value),
            _ => {}
        }
    }
    if let Some(error) = error {
        let sentence = match CALLBACK_ERRORS.iter().find(|code| **code == error) {
            Some(code) => format!("the browser reported {code}"),
            None => "the browser reported an unknown error".to_owned(),
        };
        return Err(SourceError::Auth(sentence));
    }
    let Some(state) = state else {
        return Err(SourceError::Auth(
            "the sign-in redirect carried no state".to_owned(),
        ));
    };
    if state != expected_state {
        return Err(SourceError::Auth(
            "the sign-in redirect state does not match; refusing it".to_owned(),
        ));
    }
    let Some(code) = code else {
        return Err(SourceError::Auth(
            "the sign-in redirect carried no code".to_owned(),
        ));
    };
    Ok(code)
}

fn form_request(url: &str, fields: &[(&str, &str)]) -> HttpRequest {
    let body = fields
        .iter()
        .map(|(name, value)| format!("{name}={}", percent_encode(value)))
        .collect::<Vec<String>>()
        .join("&");
    HttpRequest {
        method: "POST".to_owned(),
        url: url.to_owned(),
        headers: vec![(
            "Content-Type".to_owned(),
            "application/x-www-form-urlencoded".to_owned(),
        )],
        body: body.into_bytes(),
    }
}

/// The token request that trades the authorization code for tokens.
pub fn exchange_request(
    ep: &GoogleEndpoints,
    client_id: &str,
    client_secret: &str,
    code: &str,
    redirect_uri: &str,
    code_verifier: &str,
) -> HttpRequest {
    form_request(
        &ep.token,
        &[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ],
    )
}

/// The token request that renews an access token.
pub fn refresh_request(
    ep: &GoogleEndpoints,
    client_id: &str,
    client_secret: &str,
    refresh_token: &str,
) -> HttpRequest {
    form_request(
        &ep.token,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("refresh_token", refresh_token),
        ],
    )
}

fn expires_in(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|seconds| seconds as i64))
            .unwrap_or(0),
        Some(Value::String(text)) => text.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

/// The `error` codes an OAuth 2.0 token endpoint may return, from RFC 6749 section 5.2.
const TOKEN_ERRORS: [&str; 5] = [
    "invalid_request",
    "invalid_client",
    "unauthorized_client",
    "unsupported_grant_type",
    "invalid_scope",
];

/// Reads the token endpoint's answer. A non-2xx answer whose `error` is `invalid_grant` means
/// the refresh token is dead (`SourceError::Auth`); any other non-2xx answer is malformed.
///
/// The endpoint's own words, `error_description` above all, never reach the sentence: a
/// person is told the status and one of the fixed RFC 6749 codes, nothing upstream wrote.
pub fn parse_token_response(resp: &HttpResponse) -> Result<Token, SourceError> {
    let value: Value = match serde_json::from_slice(&resp.body) {
        Ok(value) => value,
        Err(_) => {
            return Err(SourceError::Malformed(format!(
                "the token endpoint answered {} with unreadable JSON",
                resp.status
            )));
        }
    };
    if !(200..300).contains(&resp.status) {
        let error = value.get("error").and_then(Value::as_str).unwrap_or("");
        if error == "invalid_grant" {
            return Err(SourceError::Auth(
                "Google no longer accepts this account's sign-in (invalid_grant)".to_owned(),
            ));
        }
        let detail = match TOKEN_ERRORS.iter().find(|code| **code == error) {
            Some(code) => format!("the token endpoint answered {}: {code}", resp.status),
            None => format!("the token endpoint answered {}", resp.status),
        };
        return Err(SourceError::Malformed(detail));
    }
    let Some(access_token) = value
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
    else {
        return Err(SourceError::Malformed(
            "the token answer has no access_token".to_owned(),
        ));
    };
    let refresh_token = value
        .get("refresh_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned);
    let scope = value
        .get("scope")
        .and_then(Value::as_str)
        .map(str::to_owned);
    Ok(Token {
        access_token: access_token.to_owned(),
        expires_in: expires_in(value.get("expires_in")),
        refresh_token,
        scope,
    })
}

fn json_object(body: &[u8]) -> Result<Map<String, Value>, SourceError> {
    match serde_json::from_slice::<Value>(body) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(SourceError::Malformed(
            "expected a JSON object body".to_owned(),
        )),
        Err(error) => Err(SourceError::Malformed(format!(
            "not readable JSON: {error}"
        ))),
    }
}

fn next_page_token(map: &Map<String, Value>) -> Option<String> {
    map.get("nextPageToken")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
}

/// The `items` array of a list response: missing or null means "no items".
fn list_items(map: &Map<String, Value>) -> Result<Option<&Vec<Value>>, SourceError> {
    match map.get("items") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => Ok(Some(items)),
        Some(_) => Err(SourceError::Malformed(
            "the items field is not a list".to_owned(),
        )),
    }
}

fn text_field(item: &Value, name: &str) -> String {
    item.get(name)
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

/// Parses one `calendarList.list` page. Deleted list entries are skipped; the display name is
/// `summaryOverride`, else `summary`, else the calendar id.
pub fn parse_calendar_list(body: &[u8]) -> Result<(Vec<Calendar>, Option<String>), SourceError> {
    let map = json_object(body)?;
    let mut calendars = Vec::new();
    if let Some(items) = list_items(&map)? {
        for item in items {
            if item.get("deleted").and_then(Value::as_bool) == Some(true) {
                continue;
            }
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            let name = item
                .get("summaryOverride")
                .and_then(Value::as_str)
                .or_else(|| item.get("summary").and_then(Value::as_str))
                .unwrap_or(id);
            calendars.push(Calendar {
                id: id.to_owned(),
                name: name.to_owned(),
            });
        }
    }
    Ok((calendars, next_page_token(&map)))
}

/// Reads `start`/`end` as `(epoch, all_day)`. `dateTime` wins over `date`; both must parse.
fn parse_when(value: Option<&Value>) -> Option<(i64, bool)> {
    let value = value?;
    if let Some(text) = value.get("dateTime").and_then(Value::as_str)
        && let Ok(epoch) = parse_rfc3339(text)
    {
        return Some((epoch, false));
    }
    let text = value.get("date").and_then(Value::as_str)?;
    parse_date(text).ok().map(|epoch| (epoch, true))
}

fn google_response(text: &str) -> Option<Response> {
    let normalized: String = text
        .chars()
        .filter(|c| *c != '_' && *c != '-')
        .flat_map(char::to_lowercase)
        .collect();
    match normalized.as_str() {
        "none" => Some(Response::None),
        "needsaction" => Some(Response::NeedsAction),
        "accepted" => Some(Response::Accepted),
        "tentative" => Some(Response::Tentative),
        "declined" => Some(Response::Declined),
        _ => None,
    }
}

/// The account owner's RSVP: the `attendees[]` entry with `self: true`.
fn own_response(item: &Value) -> Response {
    let Some(attendees) = item.get("attendees").and_then(Value::as_array) else {
        return Response::None;
    };
    for attendee in attendees {
        if attendee.get("self").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        return attendee
            .get("responseStatus")
            .and_then(Value::as_str)
            .and_then(google_response)
            .unwrap_or(Response::None);
    }
    Response::None
}

fn parse_item(account: &str, calendar: &str, item: &Value) -> Option<Event> {
    let id = item.get("id").and_then(Value::as_str)?;
    let (start, all_day) = parse_when(item.get("start"))?;
    let end = match parse_when(item.get("end")) {
        Some((end, _)) if end >= start => end,
        _ => start,
    };
    let status = item
        .get("status")
        .and_then(Value::as_str)
        .and_then(Status::parse)
        .unwrap_or(Status::Confirmed);
    let busy = !item
        .get("transparency")
        .and_then(Value::as_str)
        .is_some_and(|text| text.eq_ignore_ascii_case("transparent"));
    Some(Event {
        key: EventKey {
            account: account.to_owned(),
            calendar: calendar.to_owned(),
            id: id.to_owned(),
        },
        uid: text_field(item, "iCalUID"),
        title: text_field(item, "summary"),
        location: text_field(item, "location"),
        description: text_field(item, "description"),
        start,
        end,
        all_day,
        status,
        response: own_response(item),
        busy,
        url: text_field(item, "htmlLink"),
    })
}

/// Parses one `events.list` page. Items without a parsable start are skipped; a missing or
/// unparsable end becomes a zero-length event at the start; `end < start` is clamped.
pub fn parse_events(
    account: &str,
    calendar: &str,
    body: &[u8],
) -> Result<(Vec<Event>, Option<String>), SourceError> {
    let map = json_object(body)?;
    let mut events = Vec::new();
    if let Some(items) = list_items(&map)? {
        for item in items {
            if let Some(event) = parse_item(account, calendar, item) {
                events.push(event);
            }
        }
    }
    Ok((events, next_page_token(&map)))
}

/// Parses one event resource, as `events.insert` answers it, through the item parser above.
///
/// `Ok(None)` means the body was a JSON object but not a usable event (no id, or no parsable
/// start); a body that is not a JSON object is [`SourceError::Malformed`].
pub fn parse_event(
    account: &str,
    calendar: &str,
    body: &[u8],
) -> Result<Option<Event>, SourceError> {
    let map = json_object(body)?;
    Ok(parse_item(account, calendar, &Value::Object(map)))
}

/// What the next incoming response answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Wait {
    Calendars,
    Events,
}

/// The sans-IO Google sync: calendar list pages first, then every calendar's event pages.
pub struct GoogleSync {
    ep: GoogleEndpoints,
    account: String,
    access_token: String,
    window: Window,
    expect: Option<Wait>,
    last_url: String,
    list_token: Option<String>,
    calendars: Vec<Calendar>,
    fetched_calendars: Vec<Calendar>,
    incomplete: Vec<String>,
    events: Vec<Event>,
    pending: Vec<Event>,
    warnings: Vec<String>,
    index: usize,
    page_token: Option<String>,
}

impl GoogleSync {
    pub fn new(ep: GoogleEndpoints, account: &str, access_token: &str, window: Window) -> Self {
        Self {
            ep,
            account: account.to_owned(),
            access_token: access_token.to_owned(),
            window,
            expect: None,
            last_url: String::new(),
            list_token: None,
            calendars: Vec::new(),
            fetched_calendars: Vec::new(),
            incomplete: Vec::new(),
            events: Vec::new(),
            pending: Vec::new(),
            warnings: Vec::new(),
            index: 0,
            page_token: None,
        }
    }

    fn get(&mut self, wait: Wait, url: String) -> Step<Fetched> {
        self.expect = Some(wait);
        self.last_url = url.clone();
        Step::Send(HttpRequest {
            method: "GET".to_owned(),
            url,
            headers: vec![(
                "Authorization".to_owned(),
                format!("Bearer {}", self.access_token),
            )],
            body: Vec::new(),
        })
    }

    fn calendar_list_url(&self) -> String {
        let mut url = format!("{}/users/me/calendarList?maxResults=250", self.ep.api);
        if let Some(token) = &self.list_token {
            url.push_str("&pageToken=");
            url.push_str(&percent_encode(token));
        }
        url
    }

    fn events_url(&self) -> Option<String> {
        let calendar = self.calendars.get(self.index)?;
        let mut url = format!(
            "{}/calendars/{}/events?singleEvents=true&showDeleted=false&maxResults=2500&timeMin={}&timeMax={}",
            self.ep.api,
            percent_encode(&calendar.id),
            percent_encode(&format_rfc3339_utc(self.window.start)),
            percent_encode(&format_rfc3339_utc(self.window.end)),
        );
        if let Some(token) = &self.page_token {
            url.push_str("&pageToken=");
            url.push_str(&percent_encode(token));
        }
        Some(url)
    }

    fn send_events(&mut self) -> Step<Fetched> {
        match self.events_url() {
            Some(url) => self.get(Wait::Events, url),
            None => Step::Done(Ok(self.finish())),
        }
    }

    fn finish(&mut self) -> Fetched {
        Fetched {
            calendars: std::mem::take(&mut self.fetched_calendars),
            incomplete: std::mem::take(&mut self.incomplete),
            events: std::mem::take(&mut self.events),
            warnings: std::mem::take(&mut self.warnings),
        }
    }

    fn start_events(&mut self) -> Step<Fetched> {
        self.index = 0;
        self.page_token = None;
        self.pending.clear();
        self.send_events()
    }

    fn next_calendar(&mut self) -> Step<Fetched> {
        self.index = self.index.saturating_add(1);
        self.page_token = None;
        self.pending.clear();
        self.send_events()
    }

    fn unauthorized(&self) -> Step<Fetched> {
        Step::Done(Err(SourceError::Auth(format!(
            "Google rejected the access token (401 on {})",
            without_query(&self.last_url)
        ))))
    }

    fn http_error(&self, status: u16) -> Step<Fetched> {
        Step::Done(Err(SourceError::Http {
            status,
            url: without_query(&self.last_url).to_owned(),
        }))
    }

    fn on_calendars(&mut self, response: HttpResponse) -> Step<Fetched> {
        if response.status == 401 {
            return self.unauthorized();
        }
        if !(200..300).contains(&response.status) {
            return self.http_error(response.status);
        }
        let (calendars, next) = match parse_calendar_list(&response.body) {
            Ok(parsed) => parsed,
            Err(error) => return Step::Done(Err(error)),
        };
        self.calendars.extend(calendars);
        match next {
            Some(token) => {
                self.list_token = Some(token);
                let url = self.calendar_list_url();
                self.get(Wait::Calendars, url)
            }
            None => self.start_events(),
        }
    }

    fn on_events(&mut self, response: HttpResponse) -> Step<Fetched> {
        if response.status == 401 {
            return self.unauthorized();
        }
        if matches!(response.status, 403 | 404) {
            // The calendar is still listed but its events could not be read: it is kept in
            // `calendars` and reported as incomplete so nothing in it gets deleted.
            let calendar = self.calendars.get(self.index).cloned();
            let id = calendar
                .as_ref()
                .map(|calendar| calendar.id.as_str())
                .unwrap_or("");
            self.warnings.push(format!(
                "skipped calendar {id}: answered {}",
                response.status
            ));
            if let Some(calendar) = calendar {
                self.fetched_calendars.push(calendar.clone());
                self.incomplete.push(calendar.id);
            }
            return self.next_calendar();
        }
        if !(200..300).contains(&response.status) {
            return self.http_error(response.status);
        }
        let id = match self.calendars.get(self.index) {
            Some(calendar) => calendar.id.clone(),
            None => String::new(),
        };
        let (events, next) = match parse_events(&self.account, &id, &response.body) {
            Ok(parsed) => parsed,
            Err(error) => return Step::Done(Err(error)),
        };
        self.pending.extend(events);
        match next {
            Some(token) => {
                self.page_token = Some(token);
                self.send_events()
            }
            None => {
                self.events.append(&mut self.pending);
                if let Some(calendar) = self.calendars.get(self.index) {
                    self.fetched_calendars.push(calendar.clone());
                }
                self.next_calendar()
            }
        }
    }
}

impl Machine for GoogleSync {
    type Output = Fetched;

    fn step(&mut self, input: Option<HttpResponse>) -> Step<Fetched> {
        let Some(response) = input else {
            if self.expect.is_some() {
                return Step::Done(Err(SourceError::Malformed(
                    "Google sync was restarted in the middle of a request".to_owned(),
                )));
            }
            let url = self.calendar_list_url();
            return self.get(Wait::Calendars, url);
        };
        match self.expect.take() {
            Some(Wait::Calendars) => self.on_calendars(response),
            Some(Wait::Events) => self.on_events(response),
            None => Step::Done(Err(SourceError::Malformed(
                "Google sync got an answer it never asked for".to_owned(),
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn response(status: u16, body: &str) -> HttpResponse {
        HttpResponse {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    #[test]
    fn client_file_only_accepts_installed_clients() {
        let json = r#"{"installed":{"client_id":"id.apps.googleusercontent.com","client_secret":"secret","auth_uri":"https://example.com"}}"#;
        assert_eq!(
            parse_client_file(json),
            Ok((
                "id.apps.googleusercontent.com".to_owned(),
                "secret".to_owned()
            ))
        );
        for bad in [
            r#"{"web":{"client_id":"id","client_secret":"secret"}}"#,
            r#"{"installed":{"client_secret":"secret"}}"#,
            r#"{"installed":{"client_id":"id"}}"#,
            r#"{"installed":{"client_id":"","client_secret":"secret"}}"#,
            r#"[]"#,
            "not json",
            "",
        ] {
            assert!(
                matches!(parse_client_file(bad), Err(SourceError::Malformed(_))),
                "{bad} should be rejected"
            );
        }
    }

    #[test]
    fn authorize_url_lists_the_documented_parameters() {
        let ep = GoogleEndpoints::default();
        let url = authorize_url(
            &ep,
            "id.apps.googleusercontent.com",
            "http://127.0.0.1:8123/",
            "state value",
            "challenge",
            SCOPE_READ,
        );
        let expected = "https://accounts.google.com/o/oauth2/v2/auth\
             ?client_id=id.apps.googleusercontent.com\
             &redirect_uri=http%3A%2F%2F127.0.0.1%3A8123%2F\
             &response_type=code\
             &scope=https%3A%2F%2Fwww.googleapis.com%2Fauth%2Fcalendar.readonly\
             &access_type=offline\
             &prompt=consent\
             &state=state%20value\
             &code_challenge=challenge\
             &code_challenge_method=S256";
        assert_eq!(url, expected);
    }

    #[test]
    fn scopes_cover_reading_always_and_writing_only_when_asked() {
        assert_eq!(scope(false), SCOPE_READ);
        assert_eq!(scope(true), SCOPE_WRITE);
        assert_ne!(SCOPE_READ, SCOPE_WRITE);
        assert!(granted(SCOPE_READ, SCOPE_READ));
        assert!(granted(SCOPE_WRITE, SCOPE_WRITE));
        assert!(!granted(SCOPE_WRITE, SCOPE_READ));
        assert!(!granted(SCOPE_READ, SCOPE_WRITE));
        assert!(granted("", ""));
        assert!(!granted("", SCOPE_READ));
        assert!(granted(
            " openid https://www.googleapis.com/auth/calendar.calendarlist.readonly  https://www.googleapis.com/auth/calendar.events ",
            SCOPE_WRITE
        ));
    }

    #[test]
    fn callbacks_yield_the_code_or_an_auth_error() {
        assert_eq!(
            parse_callback("/?state=abc&code=4%2F0Axyz", "abc"),
            Ok("4/0Axyz".to_owned())
        );
        assert_eq!(
            parse_callback("http://127.0.0.1:8123/?code=abc&state=s", "s"),
            Ok("abc".to_owned())
        );
        assert!(matches!(
            parse_callback("/?state=abc&code=xyz", "wrong"),
            Err(SourceError::Auth(_))
        ));
        for target in ["/?state=abc", "/?code=xyz", "/", ""] {
            assert!(
                matches!(parse_callback(target, "abc"), Err(SourceError::Auth(_))),
                "{target:?} should be an auth problem"
            );
        }
        assert_eq!(
            parse_callback(
                "/?error=access_denied&error_description=Denied%20by%20user",
                "s"
            ),
            Err(SourceError::Auth(
                "the browser reported access_denied".to_owned()
            ))
        );
        assert_eq!(
            parse_callback("/?error=invalid_scope", "s"),
            Err(SourceError::Auth(
                "the browser reported invalid_scope".to_owned()
            ))
        );
        // A code outside RFC 6749's set, and its description, are not echoed.
        let error = parse_callback(
            "/?error=MARKER-CODE&error_description=MARKER-DESCRIPTION",
            "s",
        )
        .unwrap_err();
        assert_eq!(
            error,
            SourceError::Auth("the browser reported an unknown error".to_owned())
        );
        assert!(!error.to_string().contains("MARKER"), "{error}");
        // A description on its own is never echoed either.
        let error = parse_callback("/?error_description=MARKER-DESCRIPTION", "s").unwrap_err();
        assert!(!error.to_string().contains("MARKER"), "{error}");
    }

    #[test]
    fn form_requests_are_percent_encoded() {
        let ep = GoogleEndpoints::default();
        let exchange = exchange_request(
            &ep,
            "id",
            "secret",
            "4/0 A",
            "http://127.0.0.1:1/",
            "verifier",
        );
        assert_eq!(exchange.method, "POST");
        assert_eq!(exchange.url, ep.token);
        assert_eq!(
            exchange.headers,
            vec![(
                "Content-Type".to_owned(),
                "application/x-www-form-urlencoded".to_owned()
            )]
        );
        assert_eq!(
            String::from_utf8(exchange.body).unwrap(),
            "grant_type=authorization_code&code=4%2F0%20A&client_id=id&client_secret=secret&redirect_uri=http%3A%2F%2F127.0.0.1%3A1%2F&code_verifier=verifier"
        );
        let refresh = refresh_request(&ep, "id", "secret", "rt");
        assert_eq!(
            String::from_utf8(refresh.body).unwrap(),
            "grant_type=refresh_token&client_id=id&client_secret=secret&refresh_token=rt"
        );
    }

    #[test]
    fn token_answers_parse_numbers_strings_and_dead_refresh_tokens() {
        let ok = response(
            200,
            r#"{"access_token":"at","expires_in":3599,"token_type":"Bearer","refresh_token":"rt"}"#,
        );
        assert_eq!(
            parse_token_response(&ok),
            Ok(Token {
                access_token: "at".to_owned(),
                expires_in: 3599,
                refresh_token: Some("rt".to_owned()),
                scope: None,
            })
        );
        let digits = response(200, r#"{"access_token":"at","expires_in":"1200"}"#);
        assert_eq!(
            parse_token_response(&digits),
            Ok(Token {
                access_token: "at".to_owned(),
                expires_in: 1200,
                refresh_token: None,
                scope: None,
            })
        );
        let scoped = response(
            200,
            r#"{"access_token":"at","scope":"https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/calendar.events"}"#,
        );
        assert_eq!(
            parse_token_response(&scoped),
            Ok(Token {
                access_token: "at".to_owned(),
                expires_in: 0,
                refresh_token: None,
                scope: Some(
                    "https://www.googleapis.com/auth/calendar.readonly https://www.googleapis.com/auth/calendar.events"
                        .to_owned()
                ),
            })
        );
        let dead = response(
            400,
            r#"{"error":"invalid_grant","error_description":"Token has been expired or revoked."}"#,
        );
        assert_eq!(
            parse_token_response(&dead),
            Err(SourceError::Auth(
                "Google no longer accepts this account's sign-in (invalid_grant)".to_owned()
            ))
        );
        let broken = response(400, r#"{"error":"invalid_client"}"#);
        assert_eq!(
            parse_token_response(&broken),
            Err(SourceError::Malformed(
                "the token endpoint answered 400: invalid_client".to_owned()
            ))
        );
        let unknown = response(
            400,
            r#"{"error":"MARKER-CODE","error_description":"MARKER-DESCRIPTION"}"#,
        );
        assert_eq!(
            parse_token_response(&unknown),
            Err(SourceError::Malformed(
                "the token endpoint answered 400".to_owned()
            ))
        );
        let unnamed = response(400, r#"{"error_description":"MARKER-DESCRIPTION"}"#);
        assert_eq!(
            parse_token_response(&unnamed),
            Err(SourceError::Malformed(
                "the token endpoint answered 400".to_owned()
            ))
        );
        let no_token = response(200, r#"{"expires_in":10}"#);
        assert!(matches!(
            parse_token_response(&no_token),
            Err(SourceError::Malformed(_))
        ));
        let not_json = response(502, "<html>bad gateway</html>");
        assert_eq!(
            parse_token_response(&not_json),
            Err(SourceError::Malformed(
                "the token endpoint answered 502 with unreadable JSON".to_owned()
            ))
        );
    }

    #[test]
    fn token_failures_never_repeat_upstream_text() {
        let dead = response(
            400,
            r#"{"error":"invalid_grant","error_description":"echoed MARKER-1"}"#,
        );
        let error = parse_token_response(&dead).unwrap_err();
        assert_eq!(
            error,
            SourceError::Auth(
                "Google no longer accepts this account's sign-in (invalid_grant)".to_owned()
            )
        );
        assert!(!error.to_string().contains("MARKER"), "{error}");

        let other = response(
            400,
            r#"{"error":"MARKER-2 run this command","error_description":"MARKER-3"}"#,
        );
        let error = parse_token_response(&other).unwrap_err();
        assert!(matches!(error, SourceError::Malformed(_)), "{error:?}");
        let text = error.to_string();
        assert!(!text.contains("MARKER"), "{text}");
        assert!(text.contains("400"), "{text}");
    }

    #[test]
    fn debug_prints_a_token_without_its_secrets() {
        let token = Token {
            access_token: "SECRET-MARK-access".to_owned(),
            expires_in: 3599,
            refresh_token: Some("SECRET-MARK-refresh".to_owned()),
            scope: Some("https://www.googleapis.com/auth/calendar.readonly".to_owned()),
        };
        let compact = format!("{token:?}");
        assert!(compact.contains("access_token: <redacted>"), "{compact}");
        assert!(
            compact.contains("refresh_token: Some(<redacted>)"),
            "{compact}"
        );
        for text in [compact, format!("{token:#?}")] {
            assert!(!text.contains("SECRET-MARK"), "{text}");
            assert!(text.contains("3599"), "{text}");
            assert!(text.contains("calendar.readonly"), "{text}");
            assert!(text.contains("<redacted>"), "{text}");
        }
        let without_refresh = Token {
            refresh_token: None,
            ..token
        };
        for text in [
            format!("{without_refresh:?}"),
            format!("{without_refresh:#?}"),
        ] {
            assert!(!text.contains("SECRET-MARK"), "{text}");
            assert!(text.contains("None"), "{text}");
        }
    }

    #[test]
    fn list_parsers_tolerate_missing_and_wrong_shapes() {
        assert_eq!(parse_calendar_list(b"{}"), Ok((Vec::new(), None)));
        assert_eq!(parse_events("a", "c", b"{}"), Ok((Vec::new(), None)));
        for body in [b"[]".as_slice(), b"null", b"\"text\"", b"{", b"not json"] {
            assert!(matches!(
                parse_calendar_list(body),
                Err(SourceError::Malformed(_))
            ));
            assert!(matches!(
                parse_events("a", "c", body),
                Err(SourceError::Malformed(_))
            ));
        }
        assert!(matches!(
            parse_calendar_list(br#"{"items": 3}"#),
            Err(SourceError::Malformed(_))
        ));
        // Items that are not objects are skipped rather than fatal.
        let (calendars, _) = parse_calendar_list(br#"{"items": [null, 4, {"id": "c"}]}"#).unwrap();
        assert_eq!(
            calendars,
            vec![Calendar {
                id: "c".to_owned(),
                name: "c".to_owned()
            }]
        );
    }
}
