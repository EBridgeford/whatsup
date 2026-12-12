#![allow(clippy::unwrap_used, clippy::expect_used)]

//! What the binary does with a URL: never stores one carrying a password, never sends a
//! secret to a remote plain http host, and refuses such a stored URL before any connection.

mod common;

/// The canary a refused URL carries as its password; it must never be echoed or stored.
const URLPASS: &str = "url-canary-pass";

#[test]
fn adding_an_account_refuses_a_url_with_a_user_name_or_password_and_stores_nothing() {
    let temp = common::Temp::new("transport", "caldav-userinfo");
    let add = common::add_caldav(
        &temp,
        "x",
        "https://bob:url-canary-pass@127.0.0.1:9/dav/",
        "bob",
        "hunter2",
    );
    add.failed();
    assert!(add.stdout.is_empty(), "{}", add.stdout);
    assert!(add.stderr.contains("--url"), "{}", add.stderr);
    assert!(
        add.stderr.contains("user name or password"),
        "{}",
        add.stderr
    );
    assert!(!add.stderr.contains(URLPASS), "{}", add.stderr);
    assert!(!add.stdout.contains(URLPASS), "{}", add.stdout);
    assert!(!temp.profile().join("accounts.json").exists());
    assert!(!temp.profile().join("secrets").exists());

    // The Google api base is refused the same way.
    let google = common::run(
        &temp.profile(),
        None,
        &[
            "account",
            "add",
            "google",
            "work",
            "--client-file",
            "client.json",
            "--api-base",
            "https://bob:url-canary-pass@127.0.0.1:9/",
        ],
    );
    google.failed();
    assert!(google.stderr.contains("--api-base"), "{}", google.stderr);
    assert!(!google.stderr.contains(URLPASS), "{}", google.stderr);
    assert!(!temp.profile().join("accounts.json").exists());
    assert!(!temp.profile().join("secrets").exists());
}

#[test]
fn adding_an_account_refuses_a_remote_plain_http_url_and_stores_nothing() {
    let temp = common::Temp::new("transport", "caldav-remote-http");
    let add = common::add_caldav(&temp, "x", "http://example.invalid/dav", "bob", "hunter2");
    add.failed();
    assert!(add.stdout.is_empty(), "{}", add.stdout);
    assert!(add.stderr.contains("--url"), "{}", add.stderr);
    assert!(
        add.stderr
            .contains("plain http is only accepted for this machine"),
        "{}",
        add.stderr
    );
    assert!(!add.stderr.contains(URLPASS), "{}", add.stderr);
    assert!(!temp.profile().join("accounts.json").exists());
    assert!(!temp.profile().join("secrets").exists());
}

#[test]
fn this_machines_plain_http_is_still_accepted() {
    let temp = common::Temp::new("transport", "caldav-local-http");
    let add = common::add_caldav(&temp, "x", "http://127.0.0.1:9/dav", "bob", "hunter2");
    add.success();
    assert_eq!(add.stdout, "account=x added kind=caldav access=read-only\n");
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert!(
        list.stdout.contains("url=http://127.0.0.1:9/dav"),
        "{}",
        list.stdout
    );
}

/// Puts a Google account whose API base is `url` and a secret into a profile.
fn seed_google(profile: &std::path::Path, url: &str) {
    std::fs::create_dir_all(profile.join("secrets")).unwrap();
    std::fs::write(
        profile.join("secrets").join("remote.json"),
        r#"{"client_id":"id.apps.example.com","client_secret":"client-secret","refresh_token":"rt-1"}"#,
    )
    .unwrap();
    let lock = whatsup_store::ProfileLock::acquire(profile).unwrap();
    whatsup_store::put_account(
        &lock,
        &whatsup_store::Account {
            name: "remote".to_owned(),
            kind: whatsup_store::AccountKind::Google,
            url: url.to_owned(),
            username: String::new(),
            access: whatsup_store::Access::ReadOnly,
            secret: "file:remote.json".to_owned(),
        },
    )
    .unwrap();
}

#[test]
fn a_stored_google_api_base_off_this_machine_fails_sync_before_any_request() {
    let temp = common::Temp::new("transport", "google-base");
    seed_google(&temp.profile(), "https://evil.example/base");

    let sync = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    sync.failed();
    assert!(
        sync.stdout.contains("account=remote ok=false"),
        "{}",
        sync.stdout
    );
    // The refusal itself, not a DNS or connection failure a request would have produced.
    assert!(
        sync.stderr.contains(
            "this account's API base is not on this machine, so whatsup will not send its \
             sign-in there; add the account again without --api-base"
        ),
        "{}",
        sync.stderr
    );
    assert!(!sync.stderr.contains("network:"), "{}", sync.stderr);
    assert!(!sync.stderr.contains("connection"), "{}", sync.stderr);
    // The sentence names no part of the stored URL.
    assert!(!sync.stderr.contains("evil.example"), "{}", sync.stderr);

    let reader = whatsup_store::Reader::open(&temp.profile()).unwrap();
    let states = reader.sync_states().unwrap();
    assert_eq!(states.len(), 1, "{states:?}");
    assert_eq!(states[0].account, "remote");
    assert!(!states[0].ok);
    assert!(
        states[0]
            .message
            .contains("this account's API base is not on this machine"),
        "{:?}",
        states[0].message
    );
    assert!(
        !states[0].message.contains("evil.example"),
        "{:?}",
        states[0].message
    );
}

#[test]
fn a_stored_url_that_breaks_the_rule_fails_sync_before_any_connection() {
    let temp = common::Temp::new("transport", "stored-url");
    std::fs::create_dir_all(temp.profile().join("secrets")).unwrap();
    std::fs::write(
        temp.profile().join("accounts.json"),
        r#"{"accounts":[{"name":"remote","kind":"caldav","url":"http://example.invalid/dav","username":"me@example.com","access":"read-only","secret":"file:remote.json"}]}"#,
    )
    .unwrap();
    std::fs::write(
        temp.profile().join("secrets").join("remote.json"),
        "{\"password\": \"fake-password\"}\n",
    )
    .unwrap();

    let sync = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    sync.failed();
    assert!(
        sync.stdout.contains("account=remote ok=false"),
        "{}",
        sync.stdout
    );
    // The refusal itself, not a DNS or connection failure the request would have produced.
    assert!(
        sync.stderr.contains(
            "network: plain http is only accepted for this machine; use https for example.invalid"
        ),
        "{}",
        sync.stderr
    );
    assert!(!sync.stderr.contains("connection"), "{}", sync.stderr);
}
