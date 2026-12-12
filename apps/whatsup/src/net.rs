//! The one HTTP sender: ureq without redirects, proxies or a status-code policy.

use std::sync::LazyLock;
use std::time::Duration;

use whatsup_core::http::{HttpRequest, HttpResponse, SourceError};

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

/// Performs one request. Any transport problem is [\`SourceError::Transport\`]; an
/// HTTP status outside 2xx is returned as an ordinary response.
pub fn send(request: HttpRequest) -> Result<HttpResponse, SourceError> {
    let uri = request.url.parse::<ureq::http::Uri>().map_err(|error| {
        SourceError::Transport(format!("not a usable URL {:?}: {error}", request.url))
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
    let mut response = agent()
        .run(outgoing)
        .map_err(|error| SourceError::Transport(format!("{}: {error}", request.url)))?;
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
        .map_err(|error| SourceError::Transport(format!("{}: {error}", request.url)))?;
    Ok(HttpResponse {
        status,
        headers,
        body,
    })
}
