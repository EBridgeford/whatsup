//! `account add`, `account list` and `account remove`, plus the Google sign-in dance.

use std::io::{BufRead, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::time::{Duration, Instant};

use base64::prelude::{BASE64_URL_SAFE_NO_PAD, Engine as _};
use sha2::{Digest, Sha256};
use whatsup_core::google::{self, GoogleEndpoints};
use whatsup_core::http::SourceError;
use whatsup_store::{Access, Account, AccountKind, ProfileLock, Store};

use crate::net;
use crate::secrets::{GoogleSecret, Secrets};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// How long the loopback listener waits for the browser.
const CALLBACK_TIMEOUT: Duration = Duration::from_secs(300);

/// How long one read of the callback request may take.
const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// How much of the callback request is read: its request line only, up to this much.
const MAX_REQUEST: usize = 8 * 1024;

/// The PKCE verifier is this many characters of the RFC 7636 unreserved set.
const VERIFIER_LEN: usize = 64;

/// The characters a PKCE verifier may use.
const VERIFIER_CHARS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";

/// What the browser is told after a successful sign-in.
pub const SIGNED_IN_PAGE: &str = "whatsup is signed in. You can close this tab.";

/// Stores a CalDAV account; the password comes from stdin, one line.
pub fn add_caldav(profile: &Path, name: &str, user: &str, url: &str, access: Access) -> Result<()> {
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    let password = line.trim_end_matches(['\n', '\r']).to_owned();
    if password.is_empty() {
        return Err("the password on stdin is empty; nothing was stored".into());
    }
    let secret = Secrets::reference_for(name);
    // Everything slow happened without the lock; the read-modify-write is what holds it.
    let lock = ProfileLock::acquire(profile)?;
    let previous = previous_account(&lock, name)?;
    let secrets = Secrets::new(profile);
    secrets.write_password(&lock, &secret, &password)?;
    whatsup_store::put_account(
        &lock,
        &Account {
            name: name.to_owned(),
            kind: AccountKind::Caldav,
            url: url.to_owned(),
            username: user.to_owned(),
            access,
            secret: secret.clone(),
        },
    )?;
    drop_replaced_secret(&lock, &secrets, previous.as_ref(), &secret)?;
    println!(
        "account={name} added kind=caldav access={}",
        access.as_str()
    );
    Ok(())
}

/// Prints every account in the profile's accounts file, without ever printing a secret.
///
/// Reading never creates or replaces a profile: a profile with no accounts file simply
/// has no accounts yet.
pub fn list(profile: &Path) -> Result<()> {
    let mut accounts = whatsup_store::load_accounts(profile)?;
    accounts.sort_by(|left, right| left.name.cmp(&right.name));
    for account in accounts {
        println!(
            "name={} kind={} access={} username={} url={}",
            account.name,
            account.kind.as_str(),
            account.access.as_str(),
            account.username,
            account.url
        );
    }
    Ok(())
}

/// Forgets an account: its definition, its secret and its cached events.
pub fn remove(profile: &Path, name: &str, now: i64) -> Result<()> {
    let lock = ProfileLock::acquire(profile)?;
    let Some(account) = whatsup_store::drop_account(&lock, name)? else {
        return Err(format!("there is no account named {name}").into());
    };
    Secrets::new(profile).remove(&lock, &account.secret)?;
    // The cache cleanup runs under the same hold, so a remove cannot interleave with an add
    // opening the same database.
    Store::open(profile)?.remove_account(name, now)?;
    println!("account={name} removed");
    Ok(())
}

/// The account the file holds under `name`, if any: what a re-add replaces.
///
/// Re-read under the caller's lock, so a concurrent add cannot slip between the read and the
/// write that replaces it.
fn previous_account(lock: &ProfileLock, name: &str) -> Result<Option<Account>> {
    Ok(whatsup_store::load_accounts(lock.profile())?
        .into_iter()
        .find(|account| account.name == name))
}

/// Removes the secret of a replaced account that used a different reference.
fn drop_replaced_secret(
    lock: &ProfileLock,
    secrets: &Secrets,
    previous: Option<&Account>,
    secret: &str,
) -> Result<()> {
    if let Some(previous) = previous
        && previous.secret != secret
    {
        secrets.remove(lock, &previous.secret)?;
    }
    Ok(())
}

/// Runs the installed-app OAuth loopback flow and stores the resulting account.
pub fn add_google(
    profile: &Path,
    name: &str,
    client_file: &Path,
    api_base: Option<String>,
    access: Access,
) -> Result<()> {
    let text = std::fs::read_to_string(client_file)
        .map_err(|error| format!("cannot read {}: {error}", client_file.display()))?;
    let (client_id, client_secret) = google::parse_client_file(&text)?;
    let endpoints = endpoints(api_base.as_deref());
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}");
    let verifier = random_verifier()?;
    let state = random_state()?;
    let wanted = google::scope(access == Access::Modify);
    let url = google::authorize_url(
        &endpoints,
        &client_id,
        &redirect_uri,
        &state,
        &code_challenge(&verifier),
        wanted,
    );
    println!("Open this URL in your browser to sign in:");
    println!("{url}");
    std::io::stdout().flush()?;
    let code = sign_in(&listener, &state)?;
    drop(listener);
    let exchange = google::exchange_request(
        &endpoints,
        &client_id,
        &client_secret,
        &code,
        &redirect_uri,
        &verifier,
    );
    let response = net::send(exchange).map_err(|error| error.to_string())?;
    let token = google::parse_token_response(&response).map_err(|error| error.to_string())?;
    // A token answer that names its scopes must cover what was asked for; one that names
    // none granted exactly the request.
    if let Some(granted) = &token.scope {
        let missing: Vec<&str> = wanted
            .split_whitespace()
            .filter(|scope| !granted.split_whitespace().any(|have| have == *scope))
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "the sign-in did not grant {}; nothing was stored",
                missing.join(" and ")
            )
            .into());
        }
    }
    let Some(refresh_token) = token.refresh_token else {
        return Err(
            "Google handed back no refresh token; remove whatsup's access in your Google account              and run this again"
                .into(),
        );
    };
    let secret = Secrets::reference_for(name);
    // The browser dance and the token exchange are done; only the read-modify-write holds the
    // lock.
    let lock = ProfileLock::acquire(profile)?;
    let previous = previous_account(&lock, name)?;
    let secrets = Secrets::new(profile);
    secrets.write_google(
        &lock,
        &secret,
        &GoogleSecret {
            client_id,
            client_secret,
            refresh_token,
        },
    )?;
    whatsup_store::put_account(
        &lock,
        &Account {
            name: name.to_owned(),
            kind: AccountKind::Google,
            url: api_base.unwrap_or_default(),
            username: String::new(),
            access,
            secret: secret.clone(),
        },
    )?;
    drop_replaced_secret(&lock, &secrets, previous.as_ref(), &secret)?;
    println!(
        "account={name} added kind=google access={}",
        access.as_str()
    );
    Ok(())
}

/// The endpoints for a `--api-base` override, or Google's own.
pub fn endpoints(api_base: Option<&str>) -> GoogleEndpoints {
    match api_base {
        None => GoogleEndpoints::default(),
        Some(base) => GoogleEndpoints {
            auth: format!("{base}/auth"),
            token: format!("{base}/token"),
            api: format!("{base}/calendar/v3"),
        },
    }
}

/// Waits for one HTTP GET on the loopback listener, answers it and returns the code.
fn sign_in(listener: &TcpListener, state: &str) -> Result<String> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + CALLBACK_TIMEOUT;
    loop {
        if Instant::now() >= deadline {
            return Err("the sign-in timed out after 300 seconds; nothing was stored".into());
        }
        match listener.accept() {
            Ok((stream, _address)) => {
                let line = read_request_line(&stream);
                let target = match line {
                    Some((method, target)) if method == "GET" => target,
                    Some(_) => {
                        answer(
                            &stream,
                            "405 Method Not Allowed",
                            "whatsup only answers the sign-in redirect on this port.",
                        );
                        continue;
                    }
                    None => continue,
                };
                let code = google::parse_callback(&target, state);
                answer(&stream, "200 OK", &callback_page(&code));
                return Ok(code?);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                return Err(format!("cannot accept the sign-in redirect: {error}").into());
            }
        }
    }
}

/// The method and target of one request line, read no further.
fn read_request_line(stream: &TcpStream) -> Option<(String, String)> {
    drop(stream.set_read_timeout(Some(READ_TIMEOUT)));
    let mut stream = stream;
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 512];
    while buffer.len() < MAX_REQUEST {
        let read = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(_) => break,
        };
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.contains(&b'\n') {
            break;
        }
    }
    let line = buffer.split(|byte| *byte == b'\n').next()?;
    std::str::from_utf8(line).ok().and_then(parse_request_line)
}

/// Splits `GET /?state=.. HTTP/1.1` into its method and target.
pub fn parse_request_line(line: &str) -> Option<(String, String)> {
    let mut parts = line.trim_end().split(' ');
    let method = parts.next()?;
    let target = parts.next()?;
    if method.is_empty() || target.is_empty() {
        return None;
    }
    Some((method.to_owned(), target.to_owned()))
}

/// Writes one small plain-text page and hangs up.
fn answer(mut stream: &TcpStream, status: &str, body: &str) {
    drop(stream.set_write_timeout(Some(READ_TIMEOUT)));
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    drop(stream.write_all(response.as_bytes()));
    drop(stream.flush());
}

/// What the browser shows: the success sentence, or the refusal.
pub fn callback_page(result: &std::result::Result<String, SourceError>) -> String {
    match result {
        Ok(_) => SIGNED_IN_PAGE.to_owned(),
        Err(SourceError::Auth(detail)) => format!("whatsup refused the sign-in: {detail}"),
        Err(other) => format!("whatsup refused the sign-in: {other}"),
    }
}

/// A PKCE code verifier: 64 characters from the RFC 7636 unreserved set.
fn random_verifier() -> Result<String> {
    let limit = 256 - (256 % VERIFIER_CHARS.len());
    let mut out = String::with_capacity(VERIFIER_LEN);
    let mut buffer = [0u8; 256];
    while out.len() < VERIFIER_LEN {
        random_bytes(&mut buffer)?;
        for byte in buffer {
            let value = usize::from(byte);
            if value >= limit {
                continue;
            }
            out.push(char::from(VERIFIER_CHARS[value % VERIFIER_CHARS.len()]));
            if out.len() == VERIFIER_LEN {
                break;
            }
        }
    }
    Ok(out)
}

/// The S256 code challenge of `verifier`, base64url without padding.
pub fn code_challenge(verifier: &str) -> String {
    BASE64_URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// A random OAuth state value, as lower-case hex.
fn random_state() -> Result<String> {
    let mut bytes = [0u8; 32];
    random_bytes(&mut bytes)?;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    Ok(out)
}

fn random_bytes(buffer: &mut [u8]) -> Result<()> {
    getrandom::fill(buffer)
        .map_err(|error| format!("cannot read the system random source: {error}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn verifiers_are_64_unreserved_characters() {
        for _round in 0..8 {
            let verifier = random_verifier().unwrap();
            assert_eq!(verifier.len(), 64);
            assert!(
                verifier.bytes().all(|byte| VERIFIER_CHARS.contains(&byte)),
                "unexpected character in {verifier}"
            );
        }
        assert_ne!(random_verifier().unwrap(), random_verifier().unwrap());
    }

    #[test]
    fn the_challenge_matches_the_rfc_7636_example() {
        // RFC 7636 appendix B.
        assert_eq!(
            code_challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn states_are_64_lowercase_hex_characters() {
        let state = random_state().unwrap();
        assert_eq!(state.len(), 64);
        assert!(
            state
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        );
        assert_ne!(random_state().unwrap(), random_state().unwrap());
    }

    #[test]
    fn request_lines_split_into_method_and_target() {
        assert_eq!(
            parse_request_line("GET /?state=abc&code=xyz HTTP/1.1\r"),
            Some(("GET".to_owned(), "/?state=abc&code=xyz".to_owned()))
        );
        assert_eq!(
            parse_request_line("GET / HTTP/1.0"),
            Some(("GET".to_owned(), "/".to_owned()))
        );
        assert_eq!(parse_request_line("GET"), None);
        assert_eq!(parse_request_line(""), None);
    }

    #[test]
    fn pages_say_signed_in_or_why_not() {
        assert_eq!(
            callback_page(&Ok("code".to_owned())),
            "whatsup is signed in. You can close this tab."
        );
        let refused = callback_page(&Err(SourceError::Auth(
            "the sign-in redirect state does not match; refusing it".to_owned(),
        )));
        assert!(refused.contains("refused"), "{refused}");
        assert!(refused.contains("state does not match"), "{refused}");
    }

    #[test]
    fn endpoints_follow_the_api_base_override() {
        assert_eq!(endpoints(None), GoogleEndpoints::default());
        assert_eq!(
            endpoints(Some("http://127.0.0.1:8080/base")),
            GoogleEndpoints {
                auth: "http://127.0.0.1:8080/base/auth".to_owned(),
                token: "http://127.0.0.1:8080/base/token".to_owned(),
                api: "http://127.0.0.1:8080/base/calendar/v3".to_owned(),
            }
        );
    }
}
