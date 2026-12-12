//! Syncing every account into the cache and saying how it went.

use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use whatsup_core::event::{Fetched, Window};
use whatsup_core::feed::RETAIN_SECONDS;
use whatsup_core::google::{self, GoogleEndpoints, GoogleSync};
use whatsup_core::http::{self, HttpRequest, HttpResponse, SourceError};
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

/// The wall-clock limit on one account's fetch: its token refresh plus every request its
/// protocol machine makes. One request is capped at 30 s, but a hostile server can keep a
/// machine asking for up to 10,000 of them, so without this one account could hold the shell
/// for days.
const SYNC_LIMIT: Duration = Duration::from_secs(300);

/// The sentence a fetch stopped by [`SYNC_LIMIT`] fails with.
///
/// The minutes come from the limit itself, so the wording and the value cannot drift apart.
fn limit_sentence(limit: Duration) -> String {
    format!(
        "this account's sync was stopped after {} minutes; nothing in the cache was changed",
        limit.as_secs() / 60
    )
}

/// When one account's fetch must stop: the instant it started plus [`SYNC_LIMIT`].
struct Deadline {
    started: Instant,
    limit: Duration,
}

impl Deadline {
    /// A deadline `limit` after `started`.
    fn new(started: Instant, limit: Duration) -> Deadline {
        Deadline { started, limit }
    }

    /// `Ok` strictly before the limit, the limit sentence at or after it.
    fn check(&self, now: Instant) -> Result<(), SourceError> {
        if now.saturating_duration_since(self.started) < self.limit {
            Ok(())
        } else {
            Err(SourceError::Limit(limit_sentence(self.limit)))
        }
    }
}

/// `send`, refusing to hand a request over once `deadline` has passed according to `clock`.
///
/// Every request of one account's fetch goes through the sender this returns, so the check
/// happens before each one is sent, and a refused send is the error `http::drive` propagates
/// out of the whole fetch.
fn limited(
    deadline: Deadline,
    mut clock: impl FnMut() -> Instant,
    mut send: impl FnMut(HttpRequest) -> Result<HttpResponse, SourceError>,
) -> impl FnMut(HttpRequest) -> Result<HttpResponse, SourceError> {
    move |request| {
        deadline.check(clock())?;
        send(request)
    }
}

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
    let fetched = fetch(secrets, account, window);
    apply_fetch(store, account, window, now, fetched)
}

/// Reconciles and writes what [`fetch`] returned.
///
/// A fetch that failed — a stopped one included — reaches [`failure`] and its sentence only:
/// nothing it might have read part-way is applied, so no stored event is deleted.
fn apply_fetch(
    store: &mut Store,
    account: &Account,
    window: Window,
    now: i64,
    fetched: std::result::Result<Fetched, String>,
) -> Outcome {
    let fetched = match fetched {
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

/// The sentence a stored Google API base off this machine fails with.
const OFF_MACHINE_BASE: &str = "this account's API base is not on this machine, so whatsup \
will not send its sign-in there; add the account again without --api-base";

/// The three Google URLs for an account whose API base is `account_url`.
///
/// An empty base is Google's own. Any other base must name this machine, and the rule is
/// enforced again here so a value that reached the accounts file some other way — a
/// hand-edited file, an older build — is never sent the account's sign-in. This runs before
/// any secret is read and before any request is built.
pub fn google_endpoints(account_url: &str) -> std::result::Result<GoogleEndpoints, String> {
    if account_url.is_empty() {
        return Ok(GoogleEndpoints::default());
    }
    if net::api_base_refusal(account_url).is_some() {
        return Err(OFF_MACHINE_BASE.to_owned());
    }
    Ok(GoogleEndpoints {
        auth: format!("{account_url}/auth"),
        token: format!("{account_url}/token"),
        api: format!("{account_url}/calendar/v3"),
    })
}

/// A fresh Google access token for `account`, renewing and storing the refresh token.
///
/// The one token refresh the shell has: sync and event creation both use it.
pub fn google_access_token(
    secrets: &Secrets,
    account: &Account,
) -> std::result::Result<String, String> {
    renew_google_token(secrets, account, &mut |request| net::send(request))
}

/// The token refresh over `send`, which may already be `limited`: sync shares one deadline
/// between the refresh and every request of the machine, event creation has no deadline and
/// sends one request.
fn renew_google_token(
    secrets: &Secrets,
    account: &Account,
    send: &mut dyn FnMut(HttpRequest) -> Result<HttpResponse, SourceError>,
) -> std::result::Result<String, String> {
    let endpoints = google_endpoints(&account.url)?;
    let secret = secrets.google(&account.secret)?;
    let request = google::refresh_request(
        &endpoints,
        &secret.client_id,
        &secret.client_secret,
        &secret.refresh_token,
    );
    let response = send(request).map_err(|error| error.to_string())?;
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
    let endpoints = google_endpoints(&account.url)?;
    let mut send = limited(
        Deadline::new(Instant::now(), SYNC_LIMIT),
        Instant::now,
        net::send,
    );
    let access_token = renew_google_token(secrets, account, &mut send)?;
    let mut machine = GoogleSync::new(endpoints, &account.name, &access_token, window);
    http::drive(&mut machine, &mut send).map_err(|error| error.to_string())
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
    let mut send = limited(
        Deadline::new(Instant::now(), SYNC_LIMIT),
        Instant::now,
        net::send,
    );
    http::drive(&mut machine, &mut send).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::cell::Cell;
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use whatsup_core::event::{Calendar, Event, EventKey, Response, Status};
    use whatsup_core::http::{self, HttpRequest, HttpResponse, Machine, SourceError, Step};
    use whatsup_core::sync::SyncPlan;
    use whatsup_store::{Access, Account, AccountKind, Store};

    use super::{
        Deadline, OFF_MACHINE_BASE, SYNC_LIMIT, apply_fetch, google_endpoints, limit_sentence,
        limited, terminal_text, window,
    };

    /// The exact sentence a stopped fetch fails with, pinned so it cannot drift.
    const LIMIT_SENTENCE: &str =
        "this account's sync was stopped after 5 minutes; nothing in the cache was changed";

    /// A throwaway profile directory, removed when the test ends.
    struct TempProfile {
        base: PathBuf,
    }

    impl TempProfile {
        fn new(test: &str) -> TempProfile {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let base = std::env::temp_dir().join(format!(
                "whatsup-sync-{test}-{}-{nanos}",
                std::process::id()
            ));
            std::fs::create_dir_all(&base).unwrap();
            TempProfile { base }
        }

        fn path(&self) -> &Path {
            &self.base
        }
    }

    impl Drop for TempProfile {
        fn drop(&mut self) {
            drop(std::fs::remove_dir_all(&self.base));
        }
    }

    /// A read-only Google account named `me@example.com`.
    fn account() -> Account {
        Account {
            name: "me@example.com".to_owned(),
            kind: AccountKind::Google,
            url: String::new(),
            username: "me".to_owned(),
            access: Access::ReadOnly,
            secret: "file:me.json".to_owned(),
        }
    }

    /// A minimal confirmed event in calendar `work` of `account`.
    fn event(id: &str) -> Event {
        Event {
            key: EventKey {
                account: account().name,
                calendar: "work".to_owned(),
                id: id.to_owned(),
            },
            uid: format!("{id}@example.com"),
            title: format!("Event {id}"),
            location: String::new(),
            description: String::new(),
            start: 1_000,
            end: 2_000,
            all_day: false,
            status: Status::Confirmed,
            response: Response::Accepted,
            busy: true,
            url: String::new(),
        }
    }

    /// A plain `200` answer.
    fn response(status: u16) -> HttpResponse {
        HttpResponse {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// A machine that asks for one more request forever, like the core's `Greedy`.
    struct Greedy;

    impl Machine for Greedy {
        type Output = ();

        fn step(&mut self, _input: Option<HttpResponse>) -> Step<()> {
            Step::Send(HttpRequest {
                method: "GET".to_owned(),
                url: "https://example.test/".to_owned(),
                headers: Vec::new(),
                body: Vec::new(),
            })
        }
    }

    /// A clock that reports `started + 30 s * (calls so far)` and advances a request at a time.
    fn thirty_second_clock(started: Instant) -> impl FnMut() -> Instant {
        let elapsed = Cell::new(0u64);
        move || {
            let now = started + Duration::from_secs(elapsed.get());
            elapsed.set(elapsed.get() + 30);
            now
        }
    }

    #[test]
    fn the_limit_sentence_names_the_limit_in_minutes() {
        assert_eq!(limit_sentence(SYNC_LIMIT), LIMIT_SENTENCE);
        assert_eq!(SYNC_LIMIT.as_secs() / 60, 5, "{SYNC_LIMIT:?}");
    }

    #[test]
    fn the_deadline_holds_strictly_before_the_limit_and_fails_at_it() {
        let started = Instant::now();
        let deadline = Deadline::new(started, SYNC_LIMIT);
        assert_eq!(deadline.check(started), Ok(()));
        assert_eq!(
            deadline.check(started + SYNC_LIMIT - Duration::from_nanos(1)),
            Ok(())
        );
        assert_eq!(
            deadline.check(started + SYNC_LIMIT),
            Err(SourceError::Limit(LIMIT_SENTENCE.to_owned()))
        );
        assert_eq!(
            deadline.check(started + SYNC_LIMIT + Duration::from_secs(60)),
            Err(SourceError::Limit(LIMIT_SENTENCE.to_owned()))
        );
    }

    #[test]
    fn a_fetch_stops_after_five_minutes_however_many_requests_it_asks_for() {
        let started = Instant::now();
        let sent = Cell::new(0usize);
        let mut send = limited(
            Deadline::new(started, SYNC_LIMIT),
            thirty_second_clock(started),
            |_request| {
                sent.set(sent.get() + 1);
                Ok(response(200))
            },
        );
        let mut machine = Greedy;
        let out = http::drive(&mut machine, &mut send);
        assert_eq!(out, Err(SourceError::Limit(LIMIT_SENTENCE.to_owned())));
        // Sent at 0 s through 270 s; the request that would go at 300 s is refused.
        assert_eq!(sent.get(), 10);
    }

    #[test]
    fn a_request_before_the_limit_goes_through_unchanged() {
        let started = Instant::now();
        let request = HttpRequest {
            method: "POST".to_owned(),
            url: "https://example.test/calendars/work".to_owned(),
            headers: vec![("Content-Type".to_owned(), "application/json".to_owned())],
            body: b"{\"title\":\"Lunch\"}".to_vec(),
        };
        let answer = response(201);
        let mut seen = Vec::new();
        {
            let mut send = limited(
                Deadline::new(started, SYNC_LIMIT),
                || started,
                |sent_request| {
                    seen.push(sent_request);
                    Ok(answer.clone())
                },
            );
            assert_eq!(send(request.clone()), Ok(answer.clone()));
        }
        assert_eq!(seen, vec![request]);
    }

    #[test]
    fn a_stopped_sync_keeps_every_stored_event_and_records_the_sentence() {
        let tmp = TempProfile::new("limit-store");
        let mut store = Store::open(tmp.path()).unwrap();
        let me = account();
        let calendar = Calendar {
            id: "work".to_owned(),
            name: "Work".to_owned(),
        };
        let first = event("1");
        let second = event("2");
        store
            .apply_sync(
                &me.name,
                std::slice::from_ref(&calendar),
                &SyncPlan {
                    upsert: vec![first.clone(), second.clone()],
                    delete: Vec::new(),
                },
                &whatsup_store::SyncState {
                    account: me.name.clone(),
                    at: 1_000,
                    ok: true,
                    message: String::new(),
                    events: 2,
                },
            )
            .unwrap();

        // The failure a real fetch reaches: a machine asking forever, refused at the limit.
        let started = Instant::now();
        let mut send = limited(
            Deadline::new(started, SYNC_LIMIT),
            thirty_second_clock(started),
            |_request| Ok(response(200)),
        );
        let mut machine = Greedy;
        let Err(error) = http::drive(&mut machine, &mut send) else {
            panic!("the greedy machine must be stopped by the deadline");
        };
        let sentence = error.to_string();
        assert_eq!(sentence, format!("limit: {LIMIT_SENTENCE}"));

        let outcome = apply_fetch(
            &mut store,
            &me,
            window(2_000, 7),
            2_000,
            Err(sentence.clone()),
        );
        assert!(!outcome.ok);
        assert_eq!(outcome.error.as_deref(), Some(sentence.as_str()));
        assert_eq!(outcome.upserted, 0);
        assert_eq!(outcome.deleted, 0);
        assert_eq!(
            store.all_events().unwrap(),
            vec![first, second],
            "a stopped fetch deletes nothing it has stored"
        );
        assert_eq!(
            store.sync_states().unwrap(),
            vec![whatsup_store::SyncState {
                account: me.name.clone(),
                at: 2_000,
                ok: false,
                message: sentence,
                events: 0,
            }]
        );
    }

    #[test]
    fn google_endpoints_are_googles_own_when_the_base_is_empty() {
        assert_eq!(
            google_endpoints(""),
            Ok(whatsup_core::google::GoogleEndpoints::default())
        );
        assert_eq!(
            google_endpoints("http://127.0.0.1:8080/base"),
            Ok(whatsup_core::google::GoogleEndpoints {
                auth: "http://127.0.0.1:8080/base/auth".to_owned(),
                token: "http://127.0.0.1:8080/base/token".to_owned(),
                api: "http://127.0.0.1:8080/base/calendar/v3".to_owned(),
            })
        );
    }

    #[test]
    fn a_stored_base_off_this_machine_is_refused_without_naming_it() {
        for bad in [
            "https://evil.example/base",
            "https://www.googleapis.com",
            "http://example.com/base",
        ] {
            let error = google_endpoints(bad).unwrap_err();
            assert_eq!(error, OFF_MACHINE_BASE, "{bad}");
            for secret in ["evil.example", "googleapis.com", "example.com", "/base"] {
                assert!(!error.contains(secret), "{bad}: {error}");
            }
        }
    }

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
