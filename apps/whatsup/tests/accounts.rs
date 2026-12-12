#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Account management: stored rows, locked-down secrets, and nothing secret on stdout.

mod common;

use std::os::unix::fs::PermissionsExt;

const PASSWORD: &str = "hunter2-canary";

#[test]
fn adding_a_fastmail_account_locks_down_the_secret_and_list_never_prints_it() {
    let temp = common::Temp::new("accounts", "fastmail");
    let add = common::run_with_stdin(
        &temp.profile(),
        None,
        &[
            "account",
            "add",
            "fastmail",
            "personal",
            "--user",
            "kittens@example.com",
        ],
        &format!("{PASSWORD}\n"),
    );
    add.success();
    assert_eq!(add.stdout, "account=personal added kind=fastmail\n");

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
        "name=personal kind=caldav username=kittens@example.com url=https://caldav.fastmail.com/\n"
    );
    assert!(!list.stdout.contains(PASSWORD), "{}", list.stdout);
    assert!(!list.stderr.contains(PASSWORD), "{}", list.stderr);

    // A second account is listed after the first, sorted by name.
    let other = common::run_with_stdin(
        &temp.profile(),
        None,
        &[
            "account",
            "add",
            "fastmail",
            "archive",
            "--user",
            "kittens@example.com",
            "--url",
            "http://127.0.0.1:9/dav/",
        ],
        "second-secret\n",
    );
    other.success();
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(
        list.stdout,
        "name=archive kind=caldav username=kittens@example.com url=http://127.0.0.1:9/dav/\n\
         name=personal kind=caldav username=kittens@example.com url=https://caldav.fastmail.com/\n"
    );
}

#[test]
fn removing_an_account_removes_its_secret_and_reports_an_unknown_name() {
    let temp = common::Temp::new("accounts", "remove");
    let add = common::run_with_stdin(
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
    add.success();
    let file = temp.profile().join("secrets").join("personal.json");
    assert!(file.is_file());

    let remove = common::run(&temp.profile(), None, &["account", "remove", "personal"]);
    remove.success();
    assert_eq!(remove.stdout, "account=personal removed\n");
    assert!(!file.exists());
    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(list.stdout, "");

    let again = common::run(&temp.profile(), None, &["account", "remove", "personal"]);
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
        let run = common::run_with_stdin(
            &temp.profile(),
            None,
            &[
                "account",
                "add",
                "fastmail",
                name,
                "--user",
                "me@example.com",
            ],
            "hunter2\n",
        );
        run.failed();
        assert!(
            run.stderr.contains("account name"),
            "{name:?}: {}",
            run.stderr
        );
    }
    let empty = common::run_with_stdin(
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
        "\n",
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
fn help_and_version_are_pure_data_on_stdout() {
    let temp = common::Temp::new("accounts", "help");
    let help = common::run(&temp.profile(), None, &["--help"]);
    help.success();
    assert!(help.stdout.starts_with("whatsup <command>"));
    assert!(
        help.stdout
            .contains("account add google NAME --client-file FILE")
    );
    assert!(help.stdout.contains("remind [--lead SPAN]"));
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
