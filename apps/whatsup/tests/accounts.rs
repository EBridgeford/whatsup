#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Account management: stored rows, locked-down secrets, and nothing secret on stdout.

mod common;

use std::os::unix::fs::PermissionsExt;

const PASSWORD: &str = "hunter2-canary";

#[test]
fn adding_a_caldav_account_locks_down_the_secret_and_list_never_prints_it() {
    let temp = common::Temp::new("accounts", "caldav");
    let add = common::add_caldav(
        &temp,
        "personal",
        "http://127.0.0.1:9/dav/",
        "kittens@example.com",
        PASSWORD,
    );
    add.success();
    assert_eq!(add.stdout, "account=personal added kind=caldav\n");

    let dir = temp.profile().join("secrets");
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    let file = dir.join("personal.json");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let secret: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(secret["password"], PASSWORD);

    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(
        list.stdout,
        "name=personal kind=caldav username=kittens@example.com url=http://127.0.0.1:9/dav\n"
    );
    assert!(!list.stdout.contains(PASSWORD), "{}", list.stdout);
    assert!(!list.stderr.contains(PASSWORD), "{}", list.stderr);

    // A second account is listed after the first, sorted by name.
    let other = common::add_caldav(
        &temp,
        "archive",
        "https://dav.example.com/",
        "kittens@example.com",
        "second-secret",
    );
    other.success();
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(
        list.stdout,
        "name=archive kind=caldav username=kittens@example.com url=https://dav.example.com\n\
         name=personal kind=caldav username=kittens@example.com url=http://127.0.0.1:9/dav\n"
    );
    assert!(!list.stdout.contains("second-secret"), "{}", list.stdout);
}

#[test]
fn removing_an_account_removes_its_secret_and_reports_an_unknown_name() {
    let temp = common::Temp::new("accounts", "remove");
    let add = common::add_caldav(
        &temp,
        "personal",
        "https://dav.example.com/",
        "me@example.com",
        "hunter2",
    );
    add.success();
    let file = temp.profile().join("secrets").join("personal.json");
    assert!(file.is_file());

    let remove = common::run(
        &temp.profile(),
        Some(common::NOW),
        &["account", "remove", "personal"],
    );
    remove.success();
    assert_eq!(remove.stdout, "account=personal removed\n");
    assert!(!file.exists());
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(list.stdout, "");

    let again = common::run(
        &temp.profile(),
        Some(common::NOW),
        &["account", "remove", "personal"],
    );
    again.failed();
    assert!(
        again.stderr.contains("there is no account named personal"),
        "{}",
        again.stderr
    );
    assert!(again.stderr.starts_with("whatsup: "), "{}", again.stderr);
    assert_eq!(again.stderr.lines().count(), 1);
}

#[test]
fn account_names_and_an_empty_password_are_refused_before_anything_is_stored() {
    let temp = common::Temp::new("accounts", "bad-names");
    for name in ["Personal", "work_1", "work 1", "", &"a".repeat(33)] {
        let run = common::add_caldav(
            &temp,
            name,
            "https://dav.example.com/",
            "me@example.com",
            "hunter2",
        );
        run.failed();
        assert!(
            run.stderr.contains("account name"),
            "{name:?}: {}",
            run.stderr
        );
    }
    let empty = common::add_caldav(
        &temp,
        "personal",
        "https://dav.example.com/",
        "me@example.com",
        "",
    );
    empty.failed();
    assert!(empty.stderr.contains("empty"), "{}", empty.stderr);
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(list.stdout, "");
    assert!(
        !temp
            .profile()
            .join("secrets")
            .join("personal.json")
            .exists()
    );
}

#[test]
fn a_caldav_account_needs_an_explicit_url_and_a_brand_is_not_a_kind() {
    let temp = common::Temp::new("accounts", "kinds");

    // No default URL: --url is required.
    let missing_url = common::run_with_stdin(
        &temp.profile(),
        None,
        &[
            "account",
            "add",
            "caldav",
            "personal",
            "--user",
            "me@example.com",
        ],
        "hunter2\n",
    );
    missing_url.failed();
    assert!(missing_url.stdout.is_empty(), "{}", missing_url.stdout);
    assert!(
        missing_url.stderr.contains("--url"),
        "{}",
        missing_url.stderr
    );
    assert_eq!(missing_url.stderr.lines().count(), 1);

    // A brand is not a backend kind.
    let brand = common::run_with_stdin(
        &temp.profile(),
        None,
        &[
            "account",
            "add",
            "fastmail",
            "personal",
            "--user",
            "me@example.com",
        ],
        "hunter2\n",
    );
    brand.failed();
    assert!(
        brand.stderr.contains("unknown account kind"),
        "{}",
        brand.stderr
    );
    assert!(
        brand.stderr.contains("google or caldav"),
        "{}",
        brand.stderr
    );

    // Nothing was stored by either refusal.
    assert!(
        !temp
            .profile()
            .join("secrets")
            .join("personal.json")
            .exists()
    );
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(list.stdout, "");
}

#[test]
fn help_and_version_are_pure_data_on_stdout() {
    let temp = common::Temp::new("accounts", "help");
    let help = common::run(&temp.profile(), None, &["--help"]);
    help.success();
    assert!(help.stdout.starts_with("whatsup <command>"));
    assert!(
        help.stdout
            .contains("Calendar events from upstream accounts (kinds: google, caldav)")
    );
    assert!(
        help.stdout
            .contains("account add google NAME --client-file FILE")
    );
    assert!(
        help.stdout
            .contains("account add caldav NAME --url URL --user USER")
    );
    assert!(help.stdout.contains("sync [--days N] [--account NAME]"));
    assert_eq!(help.stderr, "");

    let version = common::run(&temp.profile(), None, &["--version"]);
    version.success();
    assert_eq!(
        version.stdout,
        format!("whatsup {}\n", env!("CARGO_PKG_VERSION"))
    );

    let unknown = common::run(&temp.profile(), None, &["calendar"]);
    unknown.failed();
    assert!(unknown.stdout.is_empty());
    assert!(
        unknown.stderr.contains("unknown command"),
        "{}",
        unknown.stderr
    );
}
