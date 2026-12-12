//! Sans-IO HTTP: protocol machines emit requests, the shell performs them.

use std::fmt;

/// An outgoing HTTP request.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpRequest {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// An incoming HTTP response.
#[derive(Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// Whether a header carries a credential, so its value must never be printed.
fn is_secret_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
    )
}

/// The headers with every secret value replaced, so `Debug` can print them.
fn redacted(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(name, value)| {
            let value = if is_secret_header(name) {
                "<redacted>".to_owned()
            } else {
                value.clone()
            };
            (name.clone(), value)
        })
        .collect()
}

/// A body's length, printed instead of the bytes themselves.
struct BodyLen(usize);

impl fmt::Debug for BodyLen {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{} bytes>", self.0)
    }
}

/// Prints the request without its credentials: secret header values are replaced and the
/// body appears only as its length.
impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("url", &self.url)
            .field("headers", &redacted(&self.headers))
            .field("body", &BodyLen(self.body.len()))
            .finish()
    }
}

/// Prints the response without its credentials: secret header values are replaced and the
/// body appears only as its length.
impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("headers", &redacted(&self.headers))
            .field("body", &BodyLen(self.body.len()))
            .finish()
    }
}

/// Everything that can go wrong while talking to a calendar source.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    #[error("sign-in is needed again: {0}")]
    Auth(String),
    /// The server understood the request and refused it; the sentence is what to tell a person.
    #[error("{0}")]
    Refused(String),
    #[error("{url} answered {status}")]
    Http { status: u16, url: String },
    #[error("unreadable answer: {0}")]
    Malformed(String),
    #[error("network: {0}")]
    Transport(String),
    #[error("limit: {0}")]
    Limit(String),
}

/// One turn of a protocol machine.
pub enum Step<T> {
    Send(HttpRequest),
    Done(Result<T, SourceError>),
}

/// A sans-IO protocol machine: it asks for requests and receives their responses.
pub trait Machine {
    type Output;
    fn step(&mut self, input: Option<HttpResponse>) -> Step<Self::Output>;
}

/// The request budget of `drive`.
const MAX_REQUESTS: usize = 10_000;

/// Runs `machine` against `send`: the first step sees `None`, every later step sees the
/// response to the previous request. Stops with `SourceError::Limit` after 10_000 requests.
pub fn drive<M: Machine>(
    machine: &mut M,
    send: &mut dyn FnMut(HttpRequest) -> Result<HttpResponse, SourceError>,
) -> Result<M::Output, SourceError> {
    let mut input = None;
    let mut sent = 0usize;
    loop {
        match machine.step(input) {
            Step::Done(out) => return out,
            Step::Send(request) => {
                if sent >= MAX_REQUESTS {
                    return Err(SourceError::Limit(format!(
                        "gave up after {MAX_REQUESTS} requests"
                    )));
                }
                sent += 1;
                input = Some(send(request)?);
            }
        }
    }
}

/// `url` up to, not including, its first `?` or `#`.
///
/// Error sentences keep the path, which is what identifies the request, and drop the query
/// and fragment, which can carry page tokens and other upstream values.
pub fn without_query(url: &str) -> &str {
    match url.find(['?', '#']) {
        Some(at) => url.get(..at).unwrap_or(url),
        None => url,
    }
}

fn is_unreserved(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
}

/// RFC 3986 percent encoding: unreserved bytes stay, everything else becomes `%XX`
/// (uppercase hex).
pub fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if is_unreserved(b) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(
                char::from_digit((b >> 4) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
            out.push(
                char::from_digit((b & 0x0f) as u32, 16)
                    .unwrap_or('0')
                    .to_ascii_uppercase(),
            );
        }
    }
    out
}

fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Decodes `%XX` escapes; invalid escapes and invalid UTF-8 are passed through lossily.
pub fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        if b == b'%'
            && let (Some(&hi), Some(&lo)) = (bytes.get(i + 1), bytes.get(i + 2))
            && let (Some(hi), Some(lo)) = (hex_value(hi), hex_value(lo))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(b);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn request(url: &str) -> HttpRequest {
        HttpRequest {
            method: "GET".to_owned(),
            url: url.to_owned(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn response(status: u16) -> HttpResponse {
        HttpResponse {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// Two steps: ask for one URL, then finish with the status it got back.
    struct TwoStep {
        asked: bool,
    }

    impl Machine for TwoStep {
        type Output = u16;

        fn step(&mut self, input: Option<HttpResponse>) -> Step<Self::Output> {
            match input {
                None if !self.asked => {
                    self.asked = true;
                    Step::Send(request("https://example.test/calendar"))
                }
                other => Step::Done(Ok(other.map(|r| r.status).unwrap_or(0))),
            }
        }
    }

    #[test]
    fn drive_runs_a_two_step_machine() {
        let mut machine = TwoStep { asked: false };
        let mut urls = Vec::new();
        let out = drive(&mut machine, &mut |req| {
            urls.push(req.url);
            Ok(response(204))
        });
        assert_eq!(out, Ok(204));
        assert_eq!(urls, vec!["https://example.test/calendar".to_owned()]);
    }

    #[test]
    fn drive_propagates_transport_errors() {
        let mut machine = TwoStep { asked: false };
        let out = drive(&mut machine, &mut |_req| {
            Err(SourceError::Transport("connection refused".to_owned()))
        });
        assert_eq!(
            out,
            Err(SourceError::Transport("connection refused".to_owned()))
        );
    }

    #[test]
    fn drive_stops_after_the_budget() {
        struct Greedy;
        impl Machine for Greedy {
            type Output = ();
            fn step(&mut self, _input: Option<HttpResponse>) -> Step<()> {
                Step::Send(request("https://example.test/"))
            }
        }
        let mut machine = Greedy;
        let mut calls = 0usize;
        let out = drive(&mut machine, &mut |_req| {
            calls += 1;
            Ok(response(200))
        });
        assert!(matches!(out, Err(SourceError::Limit(_))));
        assert_eq!(calls, MAX_REQUESTS);
    }

    #[test]
    fn debug_prints_a_request_without_its_secrets() {
        let request = HttpRequest {
            method: "POST".to_owned(),
            url: "https://token.example.test/token".to_owned(),
            headers: vec![
                ("Authorization".to_owned(), "Bearer SECRET-MARK".to_owned()),
                (
                    "Content-Type".to_owned(),
                    "application/x-www-form-urlencoded".to_owned(),
                ),
            ],
            body: b"client_secret=SECRET-MARK".to_vec(),
        };
        for text in [format!("{request:?}"), format!("{request:#?}")] {
            assert!(!text.contains("SECRET-MARK"), "{text}");
            assert!(text.contains("POST"), "{text}");
            assert!(text.contains("https://token.example.test/token"), "{text}");
            assert!(text.contains("application/x-www-form-urlencoded"), "{text}");
            assert!(text.contains("<redacted>"), "{text}");
            assert!(
                text.contains(&format!("<{} bytes>", request.body.len())),
                "{text}"
            );
        }
    }

    #[test]
    fn debug_redacts_every_secret_header_whatever_its_case() {
        let request = HttpRequest {
            method: "GET".to_owned(),
            url: "https://calendar.example.test/".to_owned(),
            headers: vec![
                ("Authorization".to_owned(), "SECRET-MARK 1".to_owned()),
                ("PROXY-AUTHORIZATION".to_owned(), "SECRET-MARK 2".to_owned()),
                ("Cookie".to_owned(), "SECRET-MARK 3".to_owned()),
                ("set-cookie".to_owned(), "SECRET-MARK 4".to_owned()),
                ("X-Trace".to_owned(), "visible".to_owned()),
            ],
            body: Vec::new(),
        };
        for text in [format!("{request:?}"), format!("{request:#?}")] {
            assert!(!text.contains("SECRET-MARK"), "{text}");
            assert!(text.contains("visible"), "{text}");
            assert!(text.contains("0 bytes"), "{text}");
        }
    }

    #[test]
    fn debug_prints_a_response_without_its_secrets() {
        let response = HttpResponse {
            status: 200,
            headers: vec![
                ("Set-Cookie".to_owned(), "SECRET-MARK".to_owned()),
                ("Content-Type".to_owned(), "application/json".to_owned()),
            ],
            body: br#"{"refresh_token":"SECRET-MARK"}"#.to_vec(),
        };
        for text in [format!("{response:?}"), format!("{response:#?}")] {
            assert!(!text.contains("SECRET-MARK"), "{text}");
            assert!(text.contains("200"), "{text}");
            assert!(text.contains("application/json"), "{text}");
            assert!(text.contains("<redacted>"), "{text}");
            assert!(
                text.contains(&format!("<{} bytes>", response.body.len())),
                "{text}"
            );
        }
    }

    #[test]
    fn without_query_keeps_the_path_and_drops_the_rest() {
        assert_eq!(
            without_query("https://example.test/a/b"),
            "https://example.test/a/b"
        );
        assert_eq!(
            without_query("https://example.test/a/b?pageToken=SECRET"),
            "https://example.test/a/b"
        );
        assert_eq!(
            without_query("https://example.test/a/b#fragment"),
            "https://example.test/a/b"
        );
        assert_eq!(
            without_query("https://example.test/a/b?query=1#fragment"),
            "https://example.test/a/b"
        );
        assert_eq!(without_query(""), "");
        assert_eq!(without_query("?query"), "");
        assert_eq!(without_query("#fragment"), "");
    }

    #[test]
    fn percent_encoding_keeps_unreserved_bytes() {
        assert_eq!(percent_encode("AZaz09-._~"), "AZaz09-._~");
        assert_eq!(percent_encode("a b/c?d=e&f"), "a%20b%2Fc%3Fd%3De%26f");
        assert_eq!(percent_encode("café"), "caf%C3%A9");
        assert_eq!(percent_encode(""), "");
    }

    #[test]
    fn percent_decoding_recovers_text() {
        assert_eq!(percent_decode("a%20b%2Fc"), "a b/c");
        assert_eq!(percent_decode("caf%C3%A9"), "café");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("%zz"), "%zz");
        assert_eq!(percent_decode("%FF"), "\u{fffd}");
    }
}
