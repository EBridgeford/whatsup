//! Syncing every account into the cache and saying how it went.

use std::path::Path;

use serde_json::{Value, json};
use whatsup_core::event::{Fetched, Window};
use whatsup_core::feed::RETAIN_SECONDS;
use whatsup_core::google::{self, GoogleEndpoints, GoogleSync};
use whatsup_core::http::{self, SourceError};
use whatsup_core::sync as core_sync;
use whatsup_store::{Account, AccountKind, Store, SyncState};

use crate::clock::Zones;
use crate::net;
use crate::secrets::Secrets;
use whatsup_store::load_accounts;

/// How much of the past every sync looks at.
const PAST: i64 = 86_400;

/// How far back `prune` forgets events.
const PRUNE_AFTER: i64 = 30 * 86_400;

/// What one account's sync did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub account: String,
    pub ok: bool,
    pub events: i64,
    pub upserted: i64,
    pub deleted: i64,
    /// Calendars whose event fetch was partial or failed; nothing was deleted from them.
    pub incomplete: Vec<String>,
    pub warnings: Vec<String>,
    pub error: Option<String>,
}

/// The window `sync` covers: [now - 1 day, now + days days).
pub fn window(now: i64, days: i64) -> Window {
    Window {
        start: now.saturating_sub(PAST),
        end: now.saturating_add(days.saturating_mul(86_400)),
    }
}

/// Syncs every account of `profile`, or only `only`, then prunes what is older than retention.
///
/// The accounts are read from the profile's accounts file on every call. A name that no
/// account has is an error: the caller asked for something that is not there.
pub fn sync_all(
    store: &mut Store,
    secrets: &Secrets,
    profile: &Path,
    now: i64,
    window: Window,
    only: Option<&str>,
) -> std::result::Result<Vec<Outcome>, Box<dyn std::error::Error>> {
    let accounts = load_accounts(profile)?;
    let selected: Vec<&Account> = match only {
        None => accounts.iter().collect(),
        Some(name) => {
            let matching: Vec<&Account> = accounts
                .iter()
                .filter(|account| account.name == name)
                .collect();
            if matching.is_empty() {
                return Err(format!("there is no account named {name}").into());
            }
            matching
        }
    };
    let mut outcomes = Vec::with_capacity(selected.len());
    for account in selected {
        outcomes.push(sync_account(store, secrets, account, window, now));
    }
    // Past events go without a feed row: aging out of the cache is not an upstream change.
    store.prune(
        now.saturating_sub(PRUNE_AFTER),
        now.saturating_sub(RETAIN_SECONDS),
    )?;
    Ok(outcomes)
}

/// One line per account on stdout, its warnings and failure on stderr.
pub fn print(outcomes: &[Outcome]) {
    for outcome in outcomes {
        println!("{}", summary_line(outcome));
        for warning in &outcome.warnings {
            eprintln!("whatsup: {}: {}", outcome.account, terminal_text(warning));
        }
        if let Some(error) = &outcome.error {
            eprintln!("whatsup: {}: {}", outcome.account, terminal_text(error));
        }
    }
}

/// Upstream text as one line that cannot drive a terminal.
///
/// Warnings carry event UIDs, hrefs and error descriptions written by other people: a
/// newline there would forge a second `whatsup:` line and an escape sequence
/// could repaint the screen. Newlines, carriage returns and tabs become one space
/// each; every other control character (C0, DEL and C1) and every bidirectional format
/// character is dropped.
fn terminal_text(text: &str) -> String {
    text.chars()
        .map(|c| match c {
            '\n' | '\r' | '\t' => ' ',
            other => other,
        })
        .filter(|c| !c.is_control() && !is_directional_format(*c))
        .collect()
}

/// Whether `c` is a Unicode bidirectional or line/paragraph format character
/// that can reorder what a terminal shows.
fn is_directional_format(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}'
    )
}

/// `account=NAME ok=true events=N upserted=A deleted=B incomplete=I warnings=W`.
pub fn summary_line(outcome: &Outcome) -> String {
    format!(
        "account={} ok={} events={} upserted={} deleted={} incomplete={} warnings={}",
        outcome.account,
        outcome.ok,
        outcome.events,
        outcome.upserted,
        outcome.deleted,
        outcome.incomplete.len(),
        outcome.warnings.len()
    )
}

/// The MCP `sync` tool's structured answer.
pub fn results_json(outcomes: &[Outcome]) -> Value {
    let accounts: Vec<Value> = outcomes
        .iter()
        .map(|outcome| {
            let mut entry = json!({
                "account": outcome.account,
                "ok": outcome.ok,
                "events": outcome.events,
                "upserted": outcome.upserted,
                "deleted": outcome.deleted,
                "incomplete": outcome.incomplete,
                "warnings": outcome.warnings,
            });
            if let Some(error) = &outcome.error
                && let Value::Object(fields) = &mut entry
            {
                fields.insert("error".to_owned(), Value::String(error.clone()));
            }
            entry
        })
        .collect();
    json!({"accounts": accounts})
}

/// One account: fetch, reconcile, write. A failure is recorded and reported, never fatal
/// to the accounts after it.
fn sync_account(
    store: &mut Store,
    secrets: &Secrets,
    account: &Account,
    window: Window,
    now: i64,
) -> Outcome {
    let fetched = match fetch(secrets, account, window) {
        Ok(fetched) => fetched,
        Err(sentence) => return failure(store, account, now, sentence),
    };
    let plan = match store.all_events() {
        Ok(stored) => core_sync::reconcile(&stored, &fetched, &account.name, window),
        Err(error) => {
            return failure(
                store,
                account,
                now,
                format!("the local cache is unreadable: {error}"),
            );
        }
    };
    let state = SyncState {
        account: account.name.clone(),
        at: now,
        ok: true,
        message: fetched.warnings.join("; "),
        events: fetched.events.len() as i64,
    };
    let outcome = Outcome {
        account: account.name.clone(),
        ok: true,
        events: state.events,
        upserted: plan.upsert.len() as i64,
        deleted: plan.delete.len() as i64,
        incomplete: fetched.incomplete.clone(),
        warnings: fetched.warnings.clone(),
        error: None,
    };
    match store.apply_sync(&account.name, &fetched.calendars, &plan, &state) {
        Ok(()) => outcome,
        Err(error) => failure(
            store,
            account,
            now,
            format!("the local cache could not be written: {error}"),
        ),
    }
}

/// Records a failed attempt so `status` can report it.
fn failure(store: &mut Store, account: &Account, now: i64, sentence: String) -> Outcome {
    let state = SyncState {
        account: account.name.clone(),
        at: now,
        ok: false,
        message: sentence.clone(),
        events: 0,
    };
    let error = match store.record_sync(&state) {
        Ok(()) => sentence,
        Err(record) => format!("{sentence}; and the failure could not be recorded: {record}"),
    };
    Outcome {
        account: account.name.clone(),
        ok: false,
        events: 0,
        upserted: 0,
        deleted: 0,
        incomplete: Vec::new(),
        warnings: Vec::new(),
        error: Some(error),
    }
}

/// Fetches one account over `window`, signing in first where that is needed.
fn fetch(
    secrets: &Secrets,
    account: &Account,
    window: Window,
) -> std::result::Result<Fetched, String> {
    match account.kind {
        AccountKind::Google => fetch_google(secrets, account, window),
        AccountKind::Caldav => fetch_caldav(secrets, account, window),
    }
}

/// The three Google URLs for a stored account.
pub fn google_endpoints(account: &Account) -> GoogleEndpoints {
    if account.url.is_empty() {
        GoogleEndpoints::default()
    } else {
        GoogleEndpoints {
            auth: format!("{}/auth", account.url),
            token: format!("{}/token", account.url),
            api: format!("{}/calendar/v3", account.url),
        }
    }
}

/// A fresh Google access token for `account`, renewing and storing the refresh token.
///
/// The one token refresh the shell has: sync and event creation both use it.
pub fn google_access_token(
    secrets: &Secrets,
    account: &Account,
) -> std::result::Result<String, String> {
    let secret = secrets.google(&account.secret)?;
    let endpoints = google_endpoints(account);
    let request = google::refresh_request(
        &endpoints,
        &secret.client_id,
        &secret.client_secret,
        &secret.refresh_token,
    );
    let response = net::send(request).map_err(|error| error.to_string())?;
    let token = google::parse_token_response(&response).map_err(|error| match error {
        SourceError::Auth(detail) => format!(
            "{detail}; run `whatsup account add google {} --client-file FILE` again",
            account.name
        ),
        other => other.to_string(),
    })?;
    if let Some(refresh_token) = token.refresh_token {
        secrets.update_google_refresh_token(&account.secret, &refresh_token)?;
    }
    Ok(token.access_token)
}

fn fetch_google(
    secrets: &Secrets,
    account: &Account,
    window: Window,
) -> std::result::Result<Fetched, String> {
    let access_token = google_access_token(secrets, account)?;
    let endpoints = google_endpoints(account);
    let mut machine = GoogleSync::new(endpoints, &account.name, &access_token, window);
    http::drive(&mut machine, &mut |request| net::send(request)).map_err(|error| error.to_string())
}

fn fetch_caldav(
    secrets: &Secrets,
    account: &Account,
    window: Window,
) -> std::result::Result<Fetched, String> {
    let password = secrets.password(&account.secret)?;
    let mut machine = whatsup_core::caldav::CaldavSync::new(
        &account.url,
        &account.name,
        &account.username,
        &password,
        window,
        Box::new(Zones),
    );
    http::drive(&mut machine, &mut |request| net::send(request)).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::terminal_text;

    #[test]
    fn newlines_and_tabs_become_one_space() {
        let warning = "skipped e1@example.com\nwhatsup: fake\raccount: x: y\ttabbed";
        let line = terminal_text(warning);
        assert_eq!(
            line,
            "skipped e1@example.com whatsup: fake account: x: y tabbed"
        );
        assert!(!line.contains('\n'));
        assert!(!line.contains('\r'));
        assert!(!line.contains('\t'));
    }

    #[test]
    fn escapes_and_controls_are_dropped() {
        assert_eq!(terminal_text("\u{1b}[31mred"), "[31mred");
        assert_eq!(terminal_text("a\u{9b}b"), "ab");
        assert_eq!(terminal_text("a\u{7f}b"), "ab");
        assert_eq!(terminal_text("a\u{202e}b"), "ab");
        assert_eq!(terminal_text("a\u{200e}b\u{2066}c"), "abc");
    }

    #[test]
    fn ordinary_text_is_unchanged() {
        assert_eq!(terminal_text("Café ✨ 日本"), "Café ✨ 日本");
    }
}
