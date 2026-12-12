//! An RFC 4791 CalDAV client (Cyrus and other caldav servers), sans-IO.
//!
//! The machine discovers the principal and the calendar home, lists the calendars and
//! runs one `calendar-query` REPORT per calendar, asking the server to expand recurrence
//! sets into single instances. A calendar whose events could not be read in full (a
//! `calendar-data` propstat failure such as Cyrus's 422 "too many instances", or a 403/404
//! on its REPORT) is still listed but reported as incomplete. It never touches the network
//! itself.

use std::mem;

use base64::prelude::{BASE64_STANDARD, Engine as _};

use crate::event::{Calendar, Fetched, Window};
use crate::http::{
    HttpRequest, HttpResponse, Machine, SourceError, Step, percent_decode, without_query,
};
use crate::ical::{self, ZoneResolver};
use crate::time::format_ical_utc;

/// The DAV: namespace.
const DAV: &str = "DAV:";
/// The CalDAV namespace.
const CALDAV: &str = "urn:ietf:params:xml:ns:caldav";

/// The `Authorization` header value for HTTP Basic authentication.
pub fn basic_auth(username: &str, password: &str) -> String {
    format!(
        "Basic {}",
        BASE64_STANDARD.encode(format!("{username}:{password}"))
    )
}

/// The PROPFIND body that asks for `current-user-principal`.
pub fn propfind_principal_body() -> String {
    concat!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n",
        "<D:propfind xmlns:D=\"DAV:\">\n",
        "  <D:prop>\n",
        "    <D:current-user-principal/>\n",
        "  </D:prop>\n",
        "</D:propfind>\n",
    )
    .to_owned()
}

/// The PROPFIND body that asks the principal for `calendar-home-set`.
pub fn propfind_home_body() -> String {
    concat!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n",
        "<D:propfind xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">\n",
        "  <D:prop>\n",
        "    <C:calendar-home-set/>\n",
        "    <D:displayname/>\n",
        "  </D:prop>\n",
        "</D:propfind>\n",
    )
    .to_owned()
}

/// The PROPFIND body that lists the members of the calendar home.
pub fn propfind_calendars_body() -> String {
    concat!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n",
        "<D:propfind xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\"",
        " xmlns:CS=\"http://calendarserver.org/ns/\">\n",
        "  <D:prop>\n",
        "    <D:resourcetype/>\n",
        "    <D:displayname/>\n",
        "    <D:sync-token/>\n",
        "    <C:supported-calendar-component-set/>\n",
        "    <C:max-resource-size/>\n",
        "    <CS:getctag/>\n",
        "  </D:prop>\n",
        "</D:propfind>\n",
    )
    .to_owned()
}

/// The `calendar-query` REPORT body for `window`, with server-side expansion.
pub fn calendar_query_body(window: Window) -> String {
    let start = format_ical_utc(window.start);
    let end = format_ical_utc(window.end);
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n\
         <C:calendar-query xmlns:D=\"DAV:\" xmlns:C=\"urn:ietf:params:xml:ns:caldav\">\n\
         \x20 <D:prop>\n\
         \x20   <D:getetag/>\n\
         \x20   <C:calendar-data>\n\
         \x20     <C:expand start=\"{start}\" end=\"{end}\"/>\n\
         \x20   </C:calendar-data>\n\
         \x20 </D:prop>\n\
         \x20 <C:filter>\n\
         \x20   <C:comp-filter name=\"VCALENDAR\">\n\
         \x20     <C:comp-filter name=\"VEVENT\">\n\
         \x20       <C:time-range start=\"{start}\" end=\"{end}\"/>\n\
         \x20     </C:comp-filter>\n\
         \x20   </C:comp-filter>\n\
         \x20 </C:filter>\n\
         </C:calendar-query>\n"
    )
}

/// One `<D:response>` of a multistatus answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DavResponse {
    pub href: String,
    /// Whether the answer carried usable properties: no non-2xx response status and no
    /// non-2xx propstat that mattered (see [`parse_multistatus`]).
    pub status_ok: bool,
    pub props: Vec<DavProp>,
}

/// A property the client cares about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DavProp {
    Principal(String),
    HomeSet(String),
    DisplayName(String),
    IsCalendar,
    SupportsEvents(bool),
    CalendarData(String),
    Etag(String),
}

type Node<'a, 'input> = roxmltree::Node<'a, 'input>;

fn is_element(node: &Node<'_, '_>, namespace: &str, name: &str) -> bool {
    node.is_element()
        && node.tag_name().name() == name
        && node.tag_name().namespace() == Some(namespace)
}

fn direct_child<'a, 'input>(
    parent: &Node<'a, 'input>,
    namespace: &str,
    name: &str,
) -> Option<Node<'a, 'input>> {
    parent
        .children()
        .find(|node| is_element(node, namespace, name))
}

fn status_code(line: &str) -> Option<u16> {
    line.split_whitespace().find_map(|token| {
        if token.len() == 3 && token.bytes().all(|b| b.is_ascii_digit()) {
            token.parse().ok()
        } else {
            None
        }
    })
}

fn is_success(status: u16) -> bool {
    (200..300).contains(&status)
}

/// Reads the multistatus of a PROPFIND or REPORT answer.
///
/// Elements are matched by namespace and local name, so any prefix works. A propstat
/// with a non-2xx status makes the response `status_ok = false` when it is the
/// `calendar-data` propstat or when no propstat succeeded at all; its properties are
/// still reported so the caller can say what happened.
pub fn parse_multistatus(body: &[u8]) -> Result<Vec<DavResponse>, SourceError> {
    let text = std::str::from_utf8(body)
        .map_err(|err| SourceError::Malformed(format!("the CalDAV answer is not UTF-8: {err}")))?;
    let document = roxmltree::Document::parse(text)
        .map_err(|err| SourceError::Malformed(format!("the CalDAV answer is not XML: {err}")))?;
    let root = document.root_element();
    if !is_element(&root, DAV, "multistatus") {
        return Err(SourceError::Malformed(
            "the CalDAV answer is not a DAV multistatus".to_owned(),
        ));
    }
    let mut out = Vec::new();
    for response in root
        .children()
        .filter(|node| is_element(node, DAV, "response"))
    {
        out.push(parse_response(&response));
    }
    Ok(out)
}

fn parse_response(response: &Node<'_, '_>) -> DavResponse {
    let href = direct_child(response, DAV, "href")
        .and_then(|node| node.text())
        .unwrap_or("")
        .trim()
        .to_owned();
    let mut props = Vec::new();
    let mut status_ok = direct_child(response, DAV, "status")
        .and_then(|node| node.text())
        .and_then(status_code)
        .map(is_success)
        .unwrap_or(true);
    let mut propstats = 0usize;
    let mut any_ok = false;
    for propstat in response
        .children()
        .filter(|node| is_element(node, DAV, "propstat"))
    {
        propstats += 1;
        let ok = direct_child(&propstat, DAV, "status")
            .and_then(|node| node.text())
            .and_then(status_code)
            .map(is_success)
            .unwrap_or(true);
        any_ok |= ok;
        for prop in propstat
            .children()
            .filter(|node| is_element(node, DAV, "prop"))
        {
            for node in prop.children().filter(|child| child.is_element()) {
                if !ok && is_element(&node, CALDAV, "calendar-data") {
                    status_ok = false;
                }
                push_prop(&node, &mut props);
            }
        }
    }
    if propstats > 0 && !any_ok {
        status_ok = false;
    }
    DavResponse {
        href,
        status_ok,
        props,
    }
}

fn push_prop(node: &Node<'_, '_>, out: &mut Vec<DavProp>) {
    let namespace = node.tag_name().namespace().unwrap_or("");
    match (namespace, node.tag_name().name()) {
        (DAV, "current-user-principal") => {
            if let Some(href) = href_inside(node) {
                out.push(DavProp::Principal(href));
            }
        }
        (DAV, "displayname") => {
            out.push(DavProp::DisplayName(node.text().unwrap_or("").to_owned()))
        }
        (DAV, "resourcetype") => {
            if node
                .descendants()
                .any(|child| is_element(&child, CALDAV, "calendar"))
            {
                out.push(DavProp::IsCalendar);
            }
        }
        (DAV, "getetag") => out.push(DavProp::Etag(node.text().unwrap_or("").to_owned())),
        (CALDAV, "calendar-home-set") => {
            if let Some(href) = href_inside(node) {
                out.push(DavProp::HomeSet(href));
            }
        }
        (CALDAV, "supported-calendar-component-set") => {
            let events = node.descendants().any(|child| {
                is_element(&child, CALDAV, "comp")
                    && child
                        .attribute("name")
                        .is_some_and(|name| name.eq_ignore_ascii_case("VEVENT"))
            });
            out.push(DavProp::SupportsEvents(events));
        }
        (CALDAV, "calendar-data") => {
            out.push(DavProp::CalendarData(node.text().unwrap_or("").to_owned()))
        }
        _ => {}
    }
}

fn href_inside(node: &Node<'_, '_>) -> Option<String> {
    node.descendants()
        .find(|child| is_element(child, DAV, "href"))
        .map(|child| child.text().unwrap_or("").trim().to_owned())
}

/// The scheme of `url` (`"https"` for `"https://…"`), if it has one.
fn scheme_of(url: &str) -> Option<&str> {
    let bytes = url.as_bytes();
    if !bytes.first()?.is_ascii_alphabetic() {
        return None;
    }
    for (i, &b) in bytes.iter().enumerate().skip(1) {
        if b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.') {
            continue;
        }
        if b == b':' {
            return url.get(..i);
        }
        return None;
    }
    None
}

/// Splits a URL into its origin (`scheme://authority`) and the rest.
fn split_origin(url: &str) -> Option<(String, &str)> {
    let scheme = scheme_of(url)?;
    let rest = url.get(scheme.len() + 1..)?;
    let rest = rest.strip_prefix("//").unwrap_or(rest);
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    Some((format!("{scheme}://{authority}"), path))
}

/// The origin of `url`: lower-cased scheme, lower-cased host and effective port.
///
/// The effective port is the explicit one, else 443 for `https` and 80 for `http`. A URL
/// whose authority carries user information (`@`), or that has no scheme or host, has no
/// origin.
pub fn origin(url: &str) -> Option<(String, String, u16)> {
    let url = url.trim();
    let scheme = scheme_of(url)?;
    let rest = url.get(scheme.len() + 1..)?;
    let rest = rest.strip_prefix("//")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = rest.get(..end)?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = match authority.strip_prefix('[') {
        Some(literal) => {
            let close = literal.find(']')?;
            let host = literal.get(..close)?;
            match literal.get(close + 1..)? {
                "" => (host, None),
                tail => (host, Some(tail.strip_prefix(':')?)),
            }
        }
        None => match authority.rsplit_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        },
    };
    if host.is_empty() {
        return None;
    }
    let default_port = match scheme.to_ascii_lowercase().as_str() {
        "https" => Some(443),
        "http" => Some(80),
        _ => None,
    };
    let port = match port {
        Some(text) if !text.is_empty() => text.parse().ok()?,
        _ => default_port?,
    };
    Some((scheme.to_ascii_lowercase(), host.to_ascii_lowercase(), port))
}

/// Whether `a` and `b` name the same origin.
pub fn same_origin(a: &str, b: &str) -> bool {
    match (origin(a), origin(b)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

/// `url`'s origin as text, or that it has none.
fn origin_text(url: &str) -> String {
    match origin(url) {
        Some((scheme, host, port)) => format!("{scheme}://{host}:{port}"),
        None => "an address with no origin".to_owned(),
    }
}

/// The sentence for a URL that is not on the account URL's origin: whatsup refuses to send
/// the account's sign-in anywhere else.
pub(crate) fn off_origin_sentence(account: &str, url: &str, base_url: &str) -> String {
    format!(
        "the CalDAV server for {account} pointed at another server ({}); whatsup only sends this account's sign-in to {}",
        origin_text(url),
        origin_text(base_url),
    )
}

/// Turns an absolute-path or absolute-URL `href` into an absolute URL against `base_url`.
///
/// `%XX` escapes are preserved as they are.
pub fn resolve_href(base_url: &str, href: &str) -> String {
    let href = href.trim();
    if href.is_empty() {
        return base_url.trim().to_owned();
    }
    if scheme_of(href).is_some() {
        return href.to_owned();
    }
    let base_url = base_url.trim();
    let Some((origin, path)) = split_origin(base_url) else {
        return href.to_owned();
    };
    if href.starts_with("//") {
        let scheme = scheme_of(base_url).unwrap_or("");
        let rest = href.strip_prefix("//").unwrap_or(href);
        return format!("{scheme}://{rest}");
    }
    if href.starts_with('/') {
        return format!("{origin}{href}");
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let directory = match path.rfind('/') {
        Some(at) => path.get(..=at).unwrap_or("/"),
        None => "/",
    };
    format!("{origin}{directory}{href}")
}

/// The percent-decoded path of a URL or absolute path, without a trailing slash.
fn path_of(url: &str) -> String {
    let url = url.trim();
    let path = match split_origin(url) {
        Some((_, rest)) => rest,
        None => url,
    };
    let path = path.split(['?', '#']).next().unwrap_or("");
    let path = percent_decode(path);
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        "/".to_owned()
    } else {
        trimmed.to_owned()
    }
}

/// One calendar collection the sync will query.
struct Collection {
    id: String,
    url: String,
}

/// Where the sync is: it always sits waiting for the answer to the request it just sent.
#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Start,
    Principal,
    Home,
    Calendars,
    Report,
}

/// The CalDAV protocol machine: discovery plus one `calendar-query` per calendar.
pub struct CaldavSync {
    base_url: String,
    account: String,
    auth: String,
    window: Window,
    zones: Box<dyn ZoneResolver>,
    state: State,
    principal_url: String,
    home_url: String,
    collections: Vec<Collection>,
    next: usize,
    /// The URL of the request whose answer is being handled now.
    awaiting: String,
    fetched: Fetched,
}

/// Records `id` as incomplete once, with a warning saying why.
fn note_incomplete(fetched: &mut Fetched, id: &str, reason: String) {
    fetched.warnings.push(reason);
    if !fetched.incomplete.iter().any(|known| known == id) {
        fetched.incomplete.push(id.to_owned());
    }
}

impl CaldavSync {
    pub fn new(
        base_url: &str,
        account: &str,
        username: &str,
        password: &str,
        window: Window,
        zones: Box<dyn ZoneResolver>,
    ) -> Self {
        CaldavSync {
            base_url: base_url.trim().to_owned(),
            account: account.to_owned(),
            auth: basic_auth(username, password),
            window,
            zones,
            state: State::Start,
            principal_url: String::new(),
            home_url: String::new(),
            collections: Vec::new(),
            next: 0,
            awaiting: String::new(),
            fetched: Fetched::default(),
        }
    }

    fn send(
        &mut self,
        method: &str,
        url: String,
        depth: &str,
        body: String,
        state: State,
    ) -> Step<Fetched> {
        if url != self.base_url && !same_origin(&url, &self.base_url) {
            return Step::Done(Err(SourceError::Refused(off_origin_sentence(
                &self.account,
                &url,
                &self.base_url,
            ))));
        }
        self.state = state;
        self.awaiting = url.clone();
        Step::Send(HttpRequest {
            method: method.to_owned(),
            url,
            headers: vec![
                ("Authorization".to_owned(), self.auth.clone()),
                ("Depth".to_owned(), depth.to_owned()),
                (
                    "Content-Type".to_owned(),
                    "application/xml; charset=utf-8".to_owned(),
                ),
            ],
            body: body.into_bytes(),
        })
    }

    fn on_principal(&mut self, response: &HttpResponse) -> Step<Fetched> {
        let responses = match parse_multistatus(&response.body) {
            Ok(responses) => responses,
            Err(err) => return Step::Done(Err(err)),
        };
        let principal = responses
            .iter()
            .flat_map(|response| response.props.iter())
            .find_map(|prop| match prop {
                DavProp::Principal(href) => Some(href.clone()),
                _ => None,
            });
        match principal {
            Some(href) if !href.is_empty() => {
                let url = resolve_href(&self.base_url, &href);
                self.principal_url = url.clone();
                self.send("PROPFIND", url, "0", propfind_home_body(), State::Home)
            }
            _ => Step::Done(Err(SourceError::Malformed(format!(
                "no current-user-principal in the PROPFIND answer from {}",
                without_query(&self.base_url)
            )))),
        }
    }

    fn on_home(&mut self, response: &HttpResponse) -> Step<Fetched> {
        let responses = match parse_multistatus(&response.body) {
            Ok(responses) => responses,
            Err(err) => return Step::Done(Err(err)),
        };
        let home = responses
            .iter()
            .flat_map(|response| response.props.iter())
            .find_map(|prop| match prop {
                DavProp::HomeSet(href) => Some(href.clone()),
                _ => None,
            });
        match home {
            Some(href) if !href.is_empty() => {
                let url = resolve_href(&self.principal_url, &href);
                self.home_url = url.clone();
                self.send(
                    "PROPFIND",
                    url,
                    "1",
                    propfind_calendars_body(),
                    State::Calendars,
                )
            }
            _ => Step::Done(Err(SourceError::Malformed(format!(
                "no calendar-home-set in the PROPFIND answer from {}",
                without_query(&self.principal_url)
            )))),
        }
    }

    fn on_calendars(&mut self, response: &HttpResponse) -> Step<Fetched> {
        let responses = match parse_multistatus(&response.body) {
            Ok(responses) => responses,
            Err(err) => return Step::Done(Err(err)),
        };
        let home = path_of(&self.home_url);
        let mut collections = Vec::new();
        for response in &responses {
            let url = resolve_href(&self.home_url, &response.href);
            let id = path_of(&url);
            if id == home {
                continue;
            }
            let mut display_name: Option<String> = None;
            let mut is_calendar = false;
            let mut supports_events: Option<bool> = None;
            for prop in &response.props {
                match prop {
                    DavProp::DisplayName(name) if display_name.is_none() => {
                        display_name = Some(name.trim().to_owned());
                    }
                    DavProp::IsCalendar => is_calendar = true,
                    DavProp::SupportsEvents(events) => supports_events = Some(*events),
                    _ => {}
                }
            }
            if !is_calendar || supports_events == Some(false) {
                continue;
            }
            let name = match display_name {
                Some(name) if !name.is_empty() => name,
                _ => id.rsplit('/').next().unwrap_or("").to_owned(),
            };
            self.fetched.calendars.push(Calendar {
                id: id.clone(),
                name,
            });
            collections.push(Collection { id, url });
        }
        self.collections = collections;
        self.next = 0;
        self.start_next_report()
    }

    fn start_next_report(&mut self) -> Step<Fetched> {
        let Some(collection) = self.collections.get(self.next) else {
            return Step::Done(Ok(mem::take(&mut self.fetched)));
        };
        let url = collection.url.clone();
        self.send(
            "REPORT",
            url,
            "1",
            calendar_query_body(self.window),
            State::Report,
        )
    }

    fn on_report(&mut self, response: &HttpResponse) -> Step<Fetched> {
        let Some(id) = self.collections.get(self.next).map(|c| c.id.clone()) else {
            return Step::Done(Ok(mem::take(&mut self.fetched)));
        };
        let responses = match parse_multistatus(&response.body) {
            Ok(responses) => responses,
            Err(err) => return Step::Done(Err(err)),
        };
        for dav_response in responses {
            if !dav_response.status_ok {
                // The resource's calendar-data propstat failed (Cyrus answers 422 for "too many
                // instances"): this calendar's events are partial, so nothing in it may be
                // deleted on the strength of this fetch.
                note_incomplete(
                    &mut self.fetched,
                    &id,
                    format!(
                        "{}: the server could not expand this resource (too many instances?); skipped",
                        without_query(&dav_response.href)
                    ),
                );
                continue;
            }
            let mut data: Option<&str> = None;
            for prop in &dav_response.props {
                if let DavProp::CalendarData(text) = prop {
                    data = Some(text.as_str());
                }
            }
            let Some(data) = data else {
                continue;
            };
            let (events, warnings) =
                ical::parse_events(&self.account, &id, data, self.zones.as_ref());
            self.fetched.warnings.extend(warnings);
            for event in events {
                if self.window.overlaps(&event) {
                    self.fetched.events.push(event);
                }
            }
        }
        self.next += 1;
        self.start_next_report()
    }
}

impl Machine for CaldavSync {
    type Output = Fetched;

    fn step(&mut self, input: Option<HttpResponse>) -> Step<Fetched> {
        let Some(response) = input else {
            return self.send(
                "PROPFIND",
                self.base_url.clone(),
                "0",
                propfind_principal_body(),
                State::Principal,
            );
        };
        let url = without_query(&self.awaiting).to_owned();
        if response.status == 401 {
            return Step::Done(Err(SourceError::Auth(format!(
                "{url} rejected the sign-in for {}",
                self.account
            ))));
        }
        if !is_success(response.status) {
            if self.state == State::Report && matches!(response.status, 403 | 404) {
                // One calendar's REPORT was refused: keep the calendar listed, remember that its
                // slice is incomplete, say so, and go on with the other calendars.
                if let Some(id) = self.collections.get(self.next).map(|c| c.id.clone()) {
                    note_incomplete(
                        &mut self.fetched,
                        &id,
                        format!("calendar {id}: answered {}", response.status),
                    );
                }
                self.next += 1;
                return self.start_next_report();
            }
            return Step::Done(Err(SourceError::Http {
                status: response.status,
                url,
            }));
        }
        match self.state {
            State::Start => Step::Done(Err(SourceError::Malformed(
                "the CalDAV sync was stepped before it sent a request".to_owned(),
            ))),
            State::Principal => self.on_principal(&response),
            State::Home => self.on_home(&response),
            State::Calendars => self.on_calendars(&response),
            State::Report => self.on_report(&response),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn basic_auth_encodes_the_credentials() {
        let header = basic_auth("kittens@example.com", "hunter2");
        let encoded = header.strip_prefix("Basic ").unwrap();
        let decoded = BASE64_STANDARD.decode(encoded).unwrap();
        assert_eq!(decoded, b"kittens@example.com:hunter2");
    }

    #[test]
    fn hrefs_resolve_against_the_base() {
        let base = "https://caldav.example.com/";
        assert_eq!(
            resolve_href(base, "/dav/principals/user/a@example.com/"),
            "https://caldav.example.com/dav/principals/user/a@example.com/"
        );
        assert_eq!(
            resolve_href(base, "https://other.example.com/x/"),
            "https://other.example.com/x/"
        );
        assert_eq!(
            resolve_href(
                "https://caldav.example.com/dav/calendars/user/a/",
                "Default/"
            ),
            "https://caldav.example.com/dav/calendars/user/a/Default/"
        );
        assert_eq!(
            resolve_href(base, "/dav/calendars/u/My%20Calendar/"),
            "https://caldav.example.com/dav/calendars/u/My%20Calendar/"
        );
        assert_eq!(
            path_of("https://caldav.example.com/dav/calendars/u/My%20Calendar/"),
            "/dav/calendars/u/My Calendar"
        );
    }

    #[test]
    fn origins_are_scheme_host_and_effective_port() {
        assert_eq!(
            origin("https://caldav.example.com/"),
            Some(("https".to_owned(), "caldav.example.com".to_owned(), 443))
        );
        assert_eq!(
            origin("https://CalDav.Example.COM:8443/x"),
            Some(("https".to_owned(), "caldav.example.com".to_owned(), 8443))
        );
        assert_eq!(
            origin("http://caldav.example.com"),
            Some(("http".to_owned(), "caldav.example.com".to_owned(), 80))
        );
        assert_eq!(origin("https://user:pw@caldav.example.com/"), None);
        assert_eq!(origin("//caldav.example.com/x"), None);
        assert_eq!(origin("/dav/calendars/"), None);
        assert!(same_origin(
            "https://CALDAV.example.com:443/a",
            "https://caldav.example.com/b"
        ));
        assert!(!same_origin(
            "https://caldav.example.com/",
            "http://caldav.example.com/"
        ));
        assert!(!same_origin(
            "https://caldav.example.com/",
            "https://other.example.com/"
        ));
        assert!(!same_origin(
            "https://caldav.example.com:444/",
            "https://caldav.example.com/"
        ));
    }

    #[test]
    fn bodies_are_well_formed() {
        for body in [
            propfind_principal_body(),
            propfind_home_body(),
            propfind_calendars_body(),
            calendar_query_body(Window {
                start: 0,
                end: 86_400,
            }),
        ] {
            let document = roxmltree::Document::parse(&body).unwrap();
            assert!(document.root_element().is_element());
        }
        let query = calendar_query_body(Window {
            start: 0,
            end: 1_798_761_600,
        });
        assert!(query.contains("20270101T000000Z"), "{query}");
        assert!(
            query.contains("<C:expand start=\"19700101T000000Z\""),
            "{query}"
        );
    }

    #[test]
    fn multistatus_reads_namespaced_properties() {
        let body = br#"<?xml version="1.0" encoding="utf-8"?>
<d:multistatus xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">
  <d:response>
    <d:href>/dav/calendars/user/a/Default/</d:href>
    <d:propstat>
      <d:prop>
        <d:resourcetype><d:collection/><c:calendar/></d:resourcetype>
        <d:displayname>Default</d:displayname>
        <c:supported-calendar-component-set><c:comp name="vevent"/></c:supported-calendar-component-set>
        <d:getetag>"abc"</d:getetag>
      </d:prop>
      <d:status>HTTP/1.1 200 OK</d:status>
    </d:propstat>
    <d:propstat>
      <d:prop><d:sync-token/></d:prop>
      <d:status>HTTP/1.1 404 Not Found</d:status>
    </d:propstat>
  </d:response>
</d:multistatus>"#;
        let responses = parse_multistatus(body).unwrap();
        assert_eq!(responses.len(), 1);
        let response = &responses[0];
        assert!(response.status_ok);
        assert_eq!(response.href, "/dav/calendars/user/a/Default/");
        assert!(response.props.contains(&DavProp::IsCalendar));
        assert!(response.props.contains(&DavProp::SupportsEvents(true)));
        assert!(
            response
                .props
                .contains(&DavProp::DisplayName("Default".to_owned()))
        );
        assert!(
            response
                .props
                .contains(&DavProp::Etag("\"abc\"".to_owned()))
        );
    }

    #[test]
    fn multistatus_rejects_other_documents() {
        assert!(parse_multistatus(b"not xml").is_err());
        assert!(parse_multistatus(br#"<html xmlns="http://www.w3.org/1999/xhtml"/>"#).is_err());
        assert!(matches!(
            parse_multistatus(&[0xff, 0xfe]),
            Err(SourceError::Malformed(_))
        ));
    }
}
