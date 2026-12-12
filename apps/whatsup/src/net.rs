//! The one HTTP sender: ureq without redirects, proxies or a status-code policy.

use std::net::Ipv4Addr;
use std::sync::LazyLock;
use std::time::Duration;

use whatsup_core::http::{HttpRequest, HttpResponse, SourceError, without_query};

/// How long a connection attempt may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);

/// How long one exchange may take, body included.
const TOTAL_TIMEOUT: Duration = Duration::from_secs(30);

/// How much of a response body is read, as a guard against a runaway server.
const MAX_BODY: u64 = 64 * 1024 * 1024;

fn agent() -> &'static ureq::Agent {
    static AGENT: LazyLock<ureq::Agent> = LazyLock::new(|| {
        let config = ureq::Agent::config_builder()
            // Non-2xx statuses are data here, not errors.
            .http_status_as_error(false)
            // A calendar protocol follows redirects by itself or not at all.
            .max_redirects(0)
            // Never route calendar traffic through a proxy the environment mentions.
            .proxy(None)
            // PROPFIND and REPORT are not in ureq's short list of HTTP/1.1 methods.
            .allow_non_standard_methods(true)
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_global(Some(TOTAL_TIMEOUT))
            .user_agent(format!("whatsup/{}", env!("CARGO_PKG_VERSION")))
            .build();
        config.into()
    });
    &AGENT
}

/// The sentence refusing `url`, or [`None`] when it may be sent to.
///
/// This is the one rule every outgoing URL follows, wherever it came from: a flag a person
/// typed, the accounts file, or a URL a server handed back. A URL that carries a user name
/// or password is refused because whatsup signs in with the account's own secret, and the
/// value would otherwise sit in the accounts file and be printed. Plain http is refused for
/// any host but this machine because everything it carries, secret included, would travel
/// in clear text.
pub fn url_refusal(url: &str) -> Option<String> {
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return Some("a URL must be an absolute http or https URL naming a host".to_owned());
    };
    let scheme = uri.scheme_str();
    let host = uri.host().unwrap_or_default();
    if !matches!(scheme, Some("http" | "https")) || host.is_empty() {
        return Some("a URL must start with http:// or https:// and name a host".to_owned());
    }
    if uri
        .authority()
        .is_some_and(|authority| authority.as_str().contains('@'))
    {
        return Some(
            "a URL must not carry a user name or password; whatsup sends the account's \
             sign-in itself"
                .to_owned(),
        );
    }
    if scheme == Some("http") && !is_this_machine(host) {
        return Some(format!(
            "plain http is only accepted for this machine; use https for {host}"
        ));
    }
    None
}

/// The sentence refusing `url` as a Google API base, or [`None`] when it may be used.
///
/// The base exists only so tests can point a sign-in at a local stand-in, so it is held to
/// [`url_refusal`]'s rule and then to this machine: a value that names any other host would
/// decide where the client secret, the refresh token and the access token are sent.
pub fn api_base_refusal(url: &str) -> Option<String> {
    if let Some(refusal) = url_refusal(url) {
        return Some(refusal);
    }
    let Ok(uri) = url.parse::<ureq::http::Uri>() else {
        return Some("a URL must be an absolute http or https URL naming a host".to_owned());
    };
    let host = uri.host().unwrap_or_default();
    if !is_this_machine(host) {
        return Some(
            "an API base other than Google's own is only accepted on this machine \
             (localhost, 127.0.0.0/8 or [::1]); it exists for testing against a local stand-in"
                .to_owned(),
        );
    }
    None
}

/// Whether `host` addresses this machine: `localhost`, 127.0.0.0/8 or `[::1]`.
fn is_this_machine(host: &str) -> bool {
    if host.eq_ignore_ascii_case("localhost") || host == "[::1]" {
        return true;
    }
    host.parse::<Ipv4Addr>()
        .is_ok_and(|address| address.is_loopback())
}

/// Performs one request. Any transport problem is [`SourceError::Transport`]; an
/// HTTP status outside 2xx is returned as an ordinary response.
pub fn send(request: HttpRequest) -> Result<HttpResponse, SourceError> {
    if let Some(refusal) = url_refusal(&request.url) {
        return Err(SourceError::Transport(refusal));
    }
    let uri = request.url.parse::<ureq::http::Uri>().map_err(|error| {
        SourceError::Transport(format!(
            "not a usable URL {:?}: {error}",
            without_query(&request.url)
        ))
    })?;
    let mut builder = ureq::http::Request::builder()
        .method(request.method.as_str())
        .uri(uri);
    for (name, value) in &request.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let outgoing = builder.body(request.body).map_err(|error| {
        SourceError::Transport(format!(
            "cannot build the {} request: {error}",
            request.method
        ))
    })?;
    let mut response = agent().run(outgoing).map_err(|error| {
        SourceError::Transport(format!("{}: {error}", without_query(&request.url)))
    })?;
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_owned(),
                String::from_utf8_lossy(value.as_bytes()).into_owned(),
            )
        })
        .collect();
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_vec()
        .map_err(|error| {
            SourceError::Transport(format!("{}: {error}", without_query(&request.url)))
        })?;
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::{api_base_refusal, send, url_refusal};
    use whatsup_core::http::HttpRequest;

    #[test]
    fn a_transport_error_names_the_url_without_its_query() {
        // A listener that is dropped again leaves a port this machine refuses at once.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let request = HttpRequest {
            method: "GET".to_owned(),
            url: format!("http://127.0.0.1:{port}/dav?SECRETQUERY=1#SECRETFRAGMENT"),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let error = send(request).unwrap_err();
        let text = error.to_string();
        assert!(
            text.contains(&format!("http://127.0.0.1:{port}/dav")),
            "{text}"
        );
        assert!(!text.contains("SECRETQUERY"), "{text}");
        assert!(!text.contains("SECRETFRAGMENT"), "{text}");
        assert!(!text.contains('?'), "{text}");
    }

    #[test]
    fn https_and_this_machines_plain_http_are_accepted() {
        for good in [
            "https://dav.example.com/x",
            "HTTPS://Example.com",
            "http://127.0.0.1:9/dav",
            "http://127.8.9.1/",
            "http://localhost:8080/base",
            "http://[::1]:1/",
        ] {
            assert_eq!(url_refusal(good), None, "{good} should be accepted");
        }
    }

    #[test]
    fn a_remote_plain_http_url_is_refused_and_names_the_host() {
        for bad in [
            "http://example.com/",
            "http://127.0.0.1.example.com/",
            "http://localhost.example.com/",
        ] {
            let sentence = url_refusal(bad).expect(bad);
            assert!(
                sentence.contains("plain http is only accepted for this machine"),
                "{bad}: {sentence}"
            );
            assert!(sentence.contains("https"), "{bad}: {sentence}");
        }
        assert!(
            url_refusal("http://example.com/")
                .unwrap()
                .contains("example.com")
        );
    }

    #[test]
    fn a_url_with_a_user_name_or_password_is_refused_without_repeating_it() {
        for bad in [
            "https://bob:secretpw@example.com/",
            "https://bob@example.com/",
            "http://bob:secretpw@127.0.0.1/",
        ] {
            let sentence = url_refusal(bad).expect(bad);
            assert!(
                sentence.contains("must not carry a user name or password"),
                "{bad}: {sentence}"
            );
            assert!(!sentence.contains("secretpw"), "{bad}: {sentence}");
            assert!(!sentence.contains("bob"), "{bad}: {sentence}");
        }
    }

    #[test]
    fn an_api_base_is_accepted_only_on_this_machine() {
        for good in [
            "http://127.0.0.1:8080/base",
            "https://localhost/x",
            "http://[::1]:9",
            "https://127.8.9.1/",
        ] {
            assert_eq!(api_base_refusal(good), None, "{good} should be accepted");
        }
        for bad in [
            "https://www.googleapis.com",
            "https://evil.example/",
            "https://127.0.0.1.evil.example/",
            "https://localhost.evil.example/",
        ] {
            let sentence = api_base_refusal(bad).expect(bad);
            assert!(
                sentence.contains(
                    "an API base other than Google's own is only accepted on this machine"
                ),
                "{bad}: {sentence}"
            );
            assert!(sentence.contains("local stand-in"), "{bad}: {sentence}");
            assert!(!sentence.contains("evil.example"), "{bad}: {sentence}");
        }
    }

    #[test]
    fn an_api_base_keeps_the_url_rules_it_shares() {
        let userinfo =
            api_base_refusal("https://bob:hunter2@127.0.0.1/base").expect("userinfo is refused");
        assert!(
            userinfo.contains("must not carry a user name or password"),
            "{userinfo}"
        );
        assert!(!userinfo.contains("hunter2"), "{userinfo}");
        assert!(!userinfo.contains("bob"), "{userinfo}");

        let remote = api_base_refusal("http://evil.example/base").expect("remote http is refused");
        assert!(
            remote.contains("plain http is only accepted for this machine"),
            "{remote}"
        );
        assert!(remote.contains("https"), "{remote}");

        let malformed = api_base_refusal("evil.example").expect("a bare host is refused");
        assert!(malformed.contains("http"), "{malformed}");
    }

    #[test]
    fn the_api_base_sentence_never_repeats_the_url() {
        for bad in [
            "https://evil.example/base/path",
            "https://bob:hunter2@evil.example/base",
        ] {
            let sentence = api_base_refusal(bad).expect(bad);
            for secret in ["evil.example", "/base", "path", "hunter2", "bob"] {
                assert!(!sentence.contains(secret), "{bad}: {secret} in {sentence}");
            }
        }
    }

    #[test]
    fn anything_that_is_not_an_http_url_is_refused() {
        for bad in ["ftp://example.com/", "example.com", ""] {
            let sentence = url_refusal(bad).expect(bad);
            assert!(sentence.contains("http"), "{bad}: {sentence}");
        }
    }
}
