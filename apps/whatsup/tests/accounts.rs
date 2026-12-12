#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Account management: stored rows, locked-down secrets, and nothing secret on stdout.

mod common;

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::process::{Command, Stdio};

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
    assert_eq!(
        add.stdout,
        "account=personal added kind=caldav access=read-only\n"
    );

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
        "name=personal kind=caldav access=read-only username=kittens@example.com url=http://127.0.0.1:9/dav\n"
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
        "name=archive kind=caldav access=read-only username=kittens@example.com url=https://dav.example.com\n\
         name=personal kind=caldav access=read-only username=kittens@example.com url=http://127.0.0.1:9/dav\n"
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
    let rev = option_env!("WHATSUP_REV").unwrap_or("unknown");
    assert_eq!(
        version.stdout,
        format!(
            "whatsup {} rev={rev} schema={}\n",
            env!("CARGO_PKG_VERSION"),
            whatsup_store::SCHEMA
        )
    );
    assert_eq!(version.stderr, "");

    let unknown = common::run(&temp.profile(), None, &["calendar"]);
    unknown.failed();
    assert!(unknown.stdout.is_empty());
    assert!(
        unknown.stderr.contains("unknown command"),
        "{}",
        unknown.stderr
    );
}

const QUERY_DEFAULT: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_default.xml");
const QUERY_PERSONAL: &str =
    include_str!("../../../crates/whatsup-core/tests/fixtures/caldav/query_personal.xml");

#[test]
fn re_adding_an_account_replaces_it_and_its_access() {
    let temp = common::Temp::new("accounts", "replace");
    common::add_caldav(
        &temp,
        "personal",
        "https://dav.example.com/",
        "me@example.com",
        "first-secret",
    )
    .success();
    let accounts = std::fs::read_to_string(temp.profile().join("accounts.json")).unwrap();
    assert!(accounts.contains("\"access\": \"read-only\""), "{accounts}");

    let again = common::add_caldav_with_access(
        &temp,
        "personal",
        "https://dav.example.com/",
        "me@example.com",
        "second-secret",
        "modify",
    );
    again.success();
    assert_eq!(
        again.stdout,
        "account=personal added kind=caldav access=modify\n"
    );

    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(
        list.stdout,
        "name=personal kind=caldav access=modify username=me@example.com url=https://dav.example.com\n"
    );
    // One account, one secret, and the second password.
    let accounts: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(temp.profile().join("accounts.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(accounts["accounts"].as_array().unwrap().len(), 1);
    let secret =
        std::fs::read_to_string(temp.profile().join("secrets").join("personal.json")).unwrap();
    assert!(secret.contains("second-secret"), "{secret}");
    assert!(!secret.contains("first-secret"), "{secret}");
}

#[test]
fn the_accounts_file_holds_a_reference_and_never_a_secret() {
    let temp = common::Temp::new("accounts", "file");
    common::add_caldav(
        &temp,
        "personal",
        "https://dav.example.com/",
        "me@example.com",
        "hunter2-canary",
    )
    .success();
    let file = temp.profile().join("accounts.json");
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let accounts: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        accounts["accounts"][0]["secret"],
        serde_json::json!("file:personal.json")
    );
    for field in ["name", "kind", "url", "username", "access", "secret"] {
        assert!(
            accounts["accounts"][0].get(field).is_some(),
            "the account has no {field}: {accounts}"
        );
    }
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(!text.contains("hunter2-canary"), "{text}");
}

#[test]
fn a_replaced_reference_takes_its_old_secret_with_it() {
    let temp = common::Temp::new("accounts", "old-secret");
    std::fs::create_dir_all(temp.profile().join("secrets")).unwrap();
    let old_secret = temp.profile().join("secrets").join("old-secret.json");
    std::fs::write(&old_secret, "{\"password\": \"old\"}\n").unwrap();
    std::fs::write(
        temp.profile().join("accounts.json"),
        r#"{"accounts":[{"name":"personal","kind":"caldav","url":"https://dav.example.com","username":"me@example.com","access":"read-only","secret":"file:old-secret.json"}]}"#,
    )
    .unwrap();

    common::add_caldav(
        &temp,
        "personal",
        "https://dav.example.com/",
        "me@example.com",
        "new-secret",
    )
    .success();
    assert!(!old_secret.exists(), "the replaced secret is still there");
    assert!(
        temp.profile()
            .join("secrets")
            .join("personal.json")
            .is_file()
    );
}

#[test]
fn a_broken_accounts_file_is_one_sentence_naming_the_file() {
    let temp = common::Temp::new("accounts", "broken");
    std::fs::create_dir_all(temp.profile()).unwrap();
    for (text, needle) in [
        ("not json", "not valid JSON"),
        (r#"{"accounts": [{"name": "a"}]}"#, "kind"),
        (
            r#"{"accounts":[{"name":"a","kind":"fastmail","url":"","username":"","access":"read-only","secret":"file:a.json"}]}"#,
            "unknown kind",
        ),
        (
            r#"{"accounts":[{"name":"a","kind":"caldav","url":"","username":"","access":"write","secret":"file:a.json"}]}"#,
            "unknown access",
        ),
        (
            r#"{"accounts":[{"name":"a","kind":"caldav","url":"","username":"","access":"read-only","secret":"file:a.json"},{"name":"a","kind":"caldav","url":"","username":"","access":"read-only","secret":"file:a.json"}]}"#,
            "two accounts",
        ),
    ] {
        std::fs::write(temp.profile().join("accounts.json"), text).unwrap();
        let list = common::run(&temp.profile(), None, &["account", "list"]);
        list.failed();
        assert!(list.stdout.is_empty(), "{}", list.stdout);
        assert_eq!(list.stderr.lines().count(), 1, "{}", list.stderr);
        assert!(list.stderr.contains("accounts.json"), "{}", list.stderr);
        assert!(list.stderr.contains(needle), "{}: {}", needle, list.stderr);
    }
}

#[test]
fn deleting_the_database_keeps_accounts_access_and_secrets_and_sync_refills_the_cache() {
    let temp = common::Temp::new("accounts", "recreated-db");
    let fake = common::Fake::start();
    common::register_caldav(&fake, QUERY_DEFAULT, QUERY_PERSONAL);
    common::add_caldav_with_access(
        &temp,
        "example",
        &fake.base(),
        "kittens@example.com",
        "hunter2",
        "modify",
    )
    .success();

    let first = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    first.success();
    assert!(first.stdout.contains("events=6"), "{}", first.stdout);
    let database = temp.profile().join("whatsup.sqlite");
    assert!(database.is_file());
    std::fs::remove_file(&database).unwrap();
    for suffix in ["-wal", "-shm"] {
        let companion = temp.profile().join(format!("whatsup.sqlite{suffix}"));
        match std::fs::remove_file(&companion) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("cannot remove {}: {error}", companion.display()),
        }
    }

    let list = common::run(&temp.profile(), None, &["account", "list"]);
    list.success();
    assert_eq!(
        list.stdout,
        format!(
            "name=example kind=caldav access=modify username=kittens@example.com url={}\n",
            fake.base()
        )
    );
    assert!(
        temp.profile()
            .join("secrets")
            .join("example.json")
            .is_file()
    );

    let again = common::run(&temp.profile(), Some(common::NOW), &["sync"]);
    again.success();
    assert!(again.stdout.contains("upserted=6"), "{}", again.stdout);
}

/// The audit's reproduction: twelve processes adding at once used to leave one account in
/// `accounts.json` and twelve secret files, eleven of them orphaned. Each add now holds the
/// profile lock for its read-modify-write, so every account and exactly its own secret survive;
/// twelve parallel removes then leave no account and no secret behind.
#[test]
fn parallel_adds_and_removes_keep_every_account_and_secret() {
    const COUNT: usize = 12;

    let temp = common::Temp::new("accounts", "parallel");
    let profile = temp.profile();
    // Sorted as strings, the way the accounts file lists them.
    let mut expected = (1..=COUNT)
        .map(|index| format!("a{index}"))
        .collect::<Vec<_>>();
    expected.sort();

    let mut children = Vec::new();
    for name in &expected {
        let mut child = Command::new(common::binary())
            .arg("--profile")
            .arg(&profile)
            .args([
                "account",
                "add",
                "caldav",
                name,
                "--url",
                "https://dav.example.test/",
                "--user",
                "u",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(b"hunter2\n").unwrap();
        children.push((name.clone(), child));
    }
    for (name, child) in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "adding {name} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    let mut names = whatsup_store::load_accounts(&profile)
        .unwrap()
        .into_iter()
        .map(|account| account.name)
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names, expected,
        "an account was lost between concurrent adds"
    );

    let secrets = secret_files(&profile);
    assert_eq!(
        secrets.len(),
        COUNT,
        "the secrets directory holds {secrets:?}"
    );
    for name in &expected {
        assert!(
            secrets.contains(&format!("{name}.json")),
            "no secret for {name}: {secrets:?}"
        );
    }
    assert!(
        !secrets.iter().any(|name| name.ends_with(".new")),
        "a secret staging file was left: {secrets:?}"
    );
    assert!(
        !profile.join("accounts.json.new").exists(),
        "the accounts staging file was left behind"
    );

    // The other half: every remove at once.
    let mut children = Vec::new();
    for name in &expected {
        let child = Command::new(common::binary())
            .arg("--profile")
            .arg(&profile)
            .arg("--now")
            .arg(common::NOW)
            .args(["account", "remove", name])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        children.push((name.clone(), child));
    }
    for (name, child) in children {
        let output = child.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "removing {name} failed\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    assert_eq!(
        whatsup_store::load_accounts(&profile).unwrap(),
        Vec::new(),
        "an account survived its removal"
    );
    let secrets = secret_files(&profile);
    assert!(
        secrets.is_empty(),
        "a secret survived its account's removal: {secrets:?}"
    );
}

/// The file names directly inside the profile's secrets directory.
fn secret_files(profile: &std::path::Path) -> Vec<String> {
    let mut names = std::fs::read_dir(profile.join("secrets"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect::<Vec<_>>();
    names.sort();
    names
}
