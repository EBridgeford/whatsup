//! The accounts file: parsing, rendering, atomic insert/replace/remove and its independence
//! from the database.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use common::{TempProfile, account, caldav_account, calendar, event, state};
use rusqlite::Connection;
use whatsup_core::sync::SyncPlan;
use whatsup_store::{
    Access, Account, AccountKind, Error, ProfileLock, Store, drop_account, load_accounts,
    parse_accounts, put_account, render_accounts,
};

const ME: &str = "me@example.com";
const WORK: &str = "work@example.com";

/// One account object as the file spells it.
fn entry(name: &str) -> String {
    format!(
        "{{\"name\": \"{name}\", \"kind\": \"google\", \"url\": \"\", \"username\": \"{name}\", \
         \"access\": \"read-only\", \"secret\": \"file:{name}.json\"}}"
    )
}

/// Write `text` as the profile's accounts file, creating the profile if needed.
fn write_file(tmp: &TempProfile, text: &str) {
    fs::create_dir_all(tmp.path()).unwrap();
    fs::write(tmp.accounts(), text).unwrap();
}

/// Hold the profile and insert `account`, as one command would.
fn put(tmp: &TempProfile, account: &Account) {
    let lock = ProfileLock::acquire(tmp.path()).unwrap();
    put_account(&lock, account).unwrap();
}

/// Hold the profile and remove the account named `name`, as one command would.
fn drop_one(tmp: &TempProfile, name: &str) -> Option<Account> {
    let lock = ProfileLock::acquire(tmp.path()).unwrap();
    drop_account(&lock, name).unwrap()
}

#[test]
fn kind_and_access_text_round_trip_and_nothing_else_parses() {
    for (kind, text) in [
        (AccountKind::Google, "google"),
        (AccountKind::Caldav, "caldav"),
    ] {
        assert_eq!(kind.as_str(), text);
        assert_eq!(AccountKind::parse(text), Some(kind));
    }
    for text in ["", "Google", "imap", "caldav ", "GOOGLE"] {
        assert_eq!(AccountKind::parse(text), None, "{text:?} must not parse");
    }
    for (access, text) in [(Access::ReadOnly, "read-only"), (Access::Modify, "modify")] {
        assert_eq!(access.as_str(), text);
        assert_eq!(Access::parse(text), Some(access));
    }
    for text in ["", "ReadOnly", "readonly", "write", "read_only", "MODIFY"] {
        assert_eq!(Access::parse(text), None, "{text:?} must not parse");
    }
}

#[test]
fn a_hand_written_file_parses() {
    let tmp = TempProfile::new("accounts-hand-written");
    write_file(&tmp, &format!("{{\"accounts\": [{}]}}", entry(ME)));
    assert_eq!(load_accounts(tmp.path()).unwrap(), vec![account(ME)]);
}

#[test]
fn a_missing_file_is_no_accounts_and_nothing_is_created() {
    let tmp = TempProfile::new("accounts-missing-dir");
    assert_eq!(load_accounts(tmp.path()).unwrap(), Vec::new());
    assert!(!tmp.path().exists(), "load_accounts created the profile");
    assert!(tmp.entries().is_empty(), "{:?}", tmp.entries());

    // An existing profile without the file is empty too, and stays that way, its mode
    // included: reading never tightens.
    let tmp = TempProfile::new("accounts-missing-file");
    fs::create_dir_all(tmp.path()).unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(load_accounts(tmp.path()).unwrap(), Vec::new());
    assert!(
        tmp.profile_entries().is_empty(),
        "{:?}",
        tmp.profile_entries()
    );
    let mode = fs::metadata(tmp.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o755, "reading changed the profile directory mode");
}

/// A profile a first writer left `0755` is tightened by the next accounts write.
#[test]
fn put_account_tightens_a_wider_profile_directory() {
    let tmp = TempProfile::new("accounts-put-tighten");
    fs::create_dir_all(tmp.path()).unwrap();
    fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o755)).unwrap();

    put(&tmp, &account(ME));
    let dir = fs::metadata(tmp.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir, 0o700, "profile directory mode is {dir:o}");
}

#[test]
fn put_account_creates_a_private_file_and_leaves_no_temporary_behind() {
    let tmp = TempProfile::new("accounts-put");
    put(&tmp, &account(ME));

    let dir = fs::metadata(tmp.path()).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir, 0o700, "profile directory mode is {dir:o}");
    let file = fs::metadata(tmp.accounts()).unwrap().permissions().mode() & 0o777;
    assert_eq!(file, 0o600, "accounts file mode is {file:o}");
    assert_eq!(
        tmp.profile_entries(),
        vec!["accounts.json".to_owned()],
        "a temporary file was left behind"
    );
    assert_eq!(load_accounts(tmp.path()).unwrap(), vec![account(ME)]);
    assert_eq!(
        fs::read_to_string(tmp.accounts()).unwrap(),
        render_accounts(&[account(ME)]),
        "the file is exactly the rendered accounts"
    );
}

/// A staging path left as a symlink is removed, not opened: the write never lands in the file
/// the link points at, and the link is not renamed into place as the accounts file.
#[test]
fn put_account_does_not_write_through_a_leftover_staging_symlink() {
    let tmp = TempProfile::new("accounts-staging-symlink");
    fs::create_dir_all(tmp.path()).unwrap();
    let victim = tmp.path().join("victim.json");
    let known = "someone else's file\n";
    fs::write(&victim, known).unwrap();
    fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).unwrap();
    let staging = tmp.path().join("accounts.json.new");
    std::os::unix::fs::symlink(&victim, &staging).unwrap();

    put(&tmp, &account(ME));

    assert_eq!(
        fs::read_to_string(&victim).unwrap(),
        known,
        "the accounts were written through the staging symlink"
    );
    let victim_mode = fs::metadata(&victim).unwrap().permissions().mode() & 0o777;
    assert_eq!(victim_mode, 0o644, "the victim's mode is {victim_mode:o}");
    let file = fs::symlink_metadata(tmp.accounts()).unwrap();
    assert!(
        file.file_type().is_file(),
        "the accounts file is not a regular file"
    );
    let mode = file.permissions().mode() & 0o777;
    assert_eq!(mode, 0o600, "accounts file mode is {mode:o}");
    assert!(
        fs::symlink_metadata(&staging).is_err(),
        "the staging path was left behind"
    );
    assert_eq!(load_accounts(tmp.path()).unwrap(), vec![account(ME)]);
}

#[test]
fn put_account_replaces_by_name_and_sorts_the_rest() {
    let tmp = TempProfile::new("accounts-replace");
    put(&tmp, &caldav_account(WORK, "https://example.com/dav"));
    put(&tmp, &account(ME));
    assert_eq!(
        load_accounts(tmp.path()).unwrap(),
        vec![account(ME), caldav_account(WORK, "https://example.com/dav")],
        "the file is sorted by name"
    );

    let mut changed = account(ME);
    changed.access = Access::Modify;
    changed.username = "someone@example.com".to_owned();
    put(&tmp, &changed);
    assert_eq!(
        load_accounts(tmp.path()).unwrap(),
        vec![changed, caldav_account(WORK, "https://example.com/dav")],
        "the name was replaced, not added"
    );
    assert_eq!(
        tmp.profile_entries(),
        vec!["accounts.json".to_owned()],
        "a temporary file was left behind"
    );
}

#[test]
fn drop_account_returns_the_account_and_none_for_an_unknown_name() {
    let tmp = TempProfile::new("accounts-drop");
    put(&tmp, &account(ME));
    put(&tmp, &account(WORK));
    let before = fs::read(tmp.accounts()).unwrap();

    assert_eq!(drop_one(&tmp, WORK), Some(account(WORK)));
    assert_eq!(load_accounts(tmp.path()).unwrap(), vec![account(ME)]);
    assert_eq!(drop_one(&tmp, WORK), None);
    assert_eq!(drop_one(&tmp, "nobody@example.com"), None);
    assert_ne!(
        fs::read(tmp.accounts()).unwrap(),
        before,
        "the file was rewritten when the account was removed"
    );

    // Removing the last account leaves an empty list, not a missing file.
    assert_eq!(drop_one(&tmp, ME), Some(account(ME)));
    assert_eq!(load_accounts(tmp.path()).unwrap(), Vec::new());
    assert_eq!(
        fs::read_to_string(tmp.accounts()).unwrap(),
        "{\n  \"accounts\": []\n}\n"
    );
}

#[test]
fn the_file_holds_only_the_secret_reference() {
    let tmp = TempProfile::new("accounts-secret-reference");
    let mut mine = account(ME);
    mine.secret = "file:me-google.json".to_owned();
    put(&tmp, &mine);

    let text = fs::read_to_string(tmp.accounts()).unwrap();
    assert!(text.contains("\"secret\": \"file:me-google.json\""));
    for secret_word in ["refresh_token", "access_token", "password"] {
        assert!(
            !text.contains(secret_word),
            "the accounts file mentions {secret_word}: {text}"
        );
    }
    assert_eq!(load_accounts(tmp.path()).unwrap()[0].secret, mine.secret);
}

#[test]
fn every_broken_file_is_refused_with_a_sentence_naming_it() {
    let cases = [
        ("{", "is not valid JSON"),
        ("[]", "is not a JSON object with an \"accounts\" array"),
        ("{}", "has no \"accounts\" array"),
        (
            "{\"version\": 1, \"accounts\": []}",
            "has an unknown field \"version\"",
        ),
        ("{\"accounts\": {}}", "has no \"accounts\" array"),
        ("{\"accounts\": [3]}", "entry 1 is not a JSON object"),
        (
            "{\"accounts\": [{\"name\": \"me\", \"kind\": \"google\", \"url\": \"\", \
              \"username\": \"me\", \"access\": \"read-only\", \"secret\": \"file:me.json\", \
              \"colour\": \"red\"}]}",
            "entry 1 has an unknown field \"colour\"",
        ),
        (
            "{\"accounts\": [{\"name\": \"me\", \"kind\": \"google\", \"url\": \"\", \
              \"username\": \"me\", \"access\": \"read-only\"}]}",
            "entry 1 has no \"secret\"",
        ),
        (
            "{\"accounts\": [{\"name\": \"me\", \"kind\": \"google\", \"url\": \"\", \
              \"username\": 7, \"access\": \"read-only\", \"secret\": \"file:me.json\"}]}",
            "entry 1 has a \"username\" that is not a string",
        ),
        (
            "{\"accounts\": [{\"name\": \"me\", \"kind\": \"imap\", \"url\": \"\", \
              \"username\": \"me\", \"access\": \"read-only\", \"secret\": \"file:me.json\"}]}",
            "account \"me\" has an unknown kind \"imap\" (expected \"google\" or \"caldav\")",
        ),
        (
            "{\"accounts\": [{\"name\": \"me\", \"kind\": \"google\", \"url\": \"\", \
              \"username\": \"me\", \"access\": \"write\", \"secret\": \"file:me.json\"}]}",
            "account \"me\" has an unknown access \"write\" (expected \"read-only\" or \"modify\")",
        ),
        (
            "{\"accounts\": [{\"name\": \"me\", \"kind\": \"google\", \"url\": \"\", \
              \"username\": \"me\", \"access\": \"read-only\", \"secret\": \"file:me.json\"}, \
             {\"name\": \"me\", \"kind\": \"caldav\", \"url\": \"x\", \
              \"username\": \"me\", \"access\": \"modify\", \"secret\": \"file:other.json\"}]}",
            "names two accounts \"me\"",
        ),
    ];
    for (text, fragment) in cases {
        let tmp = TempProfile::new("accounts-broken");
        write_file(&tmp, text);
        match load_accounts(tmp.path()) {
            Err(Error::Invalid(sentence)) => {
                assert!(
                    sentence.contains(&tmp.accounts().display().to_string()),
                    "{text:?}: the sentence does not name the file: {sentence}"
                );
                assert!(
                    sentence.contains(fragment),
                    "{text:?}: expected {fragment:?} in {sentence:?}"
                );
            }
            other => panic!("{text:?}: expected Error::Invalid, got {other:?}"),
        }
    }
}

#[test]
fn an_unreadable_file_is_refused_with_a_sentence_naming_it() {
    let tmp = TempProfile::new("accounts-unreadable");
    fs::create_dir_all(tmp.path()).unwrap();
    fs::write(tmp.accounts(), [0xff, 0xfe, 0x00]).unwrap();
    match load_accounts(tmp.path()) {
        Err(Error::Invalid(sentence)) => {
            assert!(
                sentence.contains(&tmp.accounts().display().to_string()),
                "the sentence does not name the file: {sentence}"
            );
            assert!(sentence.contains("could not be read"), "{sentence}");
        }
        other => panic!("expected Error::Invalid, got {other:?}"),
    }
}

#[test]
fn parse_and_render_agree_on_what_the_file_means() {
    let accounts = vec![account(ME), caldav_account(WORK, "https://example.com/dav")];
    let text = render_accounts(&accounts);
    assert_eq!(parse_accounts(&text).unwrap(), accounts);
    assert_eq!(
        render_accounts(&accounts),
        text,
        "rendering is deterministic"
    );
    assert_eq!(parse_accounts(&render_accounts(&[])).unwrap(), Vec::new());
}

#[test]
fn the_database_has_no_accounts_table() {
    let tmp = TempProfile::new("accounts-no-table");
    Store::open(tmp.path()).unwrap();
    let conn = Connection::open(tmp.db()).unwrap();
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap();
    let tables = stmt
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(
        !tables.iter().any(|table| table == "accounts"),
        "the schema has an accounts table: {tables:?}"
    );
    for expected in ["calendars", "changes", "events", "meta", "sync_state"] {
        assert!(
            tables.iter().any(|table| table == expected),
            "{expected} is missing from {tables:?}"
        );
    }
}

#[test]
fn accounts_survive_the_database_being_replaced_or_deleted() {
    let tmp = TempProfile::new("accounts-survive");
    put(&tmp, &account(ME));
    put(&tmp, &caldav_account(WORK, "https://example.com/dav"));
    let expected = vec![account(ME), caldav_account(WORK, "https://example.com/dav")];

    // A database written by another build: stamped 2, so `Store::open` replaces it.
    Store::open(tmp.path()).unwrap();
    {
        let conn = Connection::open(tmp.db()).unwrap();
        conn.execute_batch("PRAGMA user_version = 2").unwrap();
    }
    Store::open(tmp.path()).unwrap();
    assert_eq!(load_accounts(tmp.path()).unwrap(), expected);

    // A deleted database is not a deleted profile.
    fs::remove_file(tmp.db()).unwrap();
    assert!(!tmp.db().exists());
    assert_eq!(load_accounts(tmp.path()).unwrap(), expected);
    Store::open(tmp.path()).unwrap();
    assert_eq!(load_accounts(tmp.path()).unwrap(), expected);
}

#[test]
fn removing_the_cache_leaves_the_accounts_file_alone() {
    let tmp = TempProfile::new("accounts-remove-cache");
    put(&tmp, &account(ME));
    let before = fs::read(tmp.accounts()).unwrap();

    let mut store = Store::open(tmp.path()).unwrap();
    assert!(
        !store.remove_account(ME, 10).unwrap(),
        "nothing cached yet means nothing to forget"
    );
    assert_eq!(fs::read(tmp.accounts()).unwrap(), before);

    store
        .apply_sync(
            ME,
            &[calendar("c", "C")],
            &SyncPlan {
                upsert: vec![event(ME, "c", "1", 100, 200)],
                delete: Vec::new(),
            },
            &state(ME, 20, true, "ok", 1),
        )
        .unwrap();
    assert!(
        store.remove_account(ME, 30).unwrap(),
        "the cached rows existed"
    );
    assert!(store.all_events().unwrap().is_empty());
    assert_eq!(fs::read(tmp.accounts()).unwrap(), before);
    assert_eq!(load_accounts(tmp.path()).unwrap(), vec![account(ME)]);
}

/// Eight threads, each holding the profile lock for its own read-modify-write: every account
/// they add has to survive, and the file has to stay one parseable list. Without the lock the
/// last writer wins and the others vanish.
#[test]
fn concurrent_puts_under_the_lock_keep_every_account() {
    const WORKERS: usize = 8;
    const ROUNDS: usize = 5;

    let tmp = TempProfile::new("accounts-lock-parallel");
    let profile = tmp.path().to_path_buf();
    let mut handles = Vec::new();
    for worker in 0..WORKERS {
        let profile = profile.clone();
        handles.push(std::thread::spawn(move || {
            let name = format!("w{worker}@example.com");
            for round in 0..ROUNDS {
                let mut entry = account(&name);
                entry.username = format!("round {round}");
                let lock = ProfileLock::acquire(&profile).unwrap();
                put_account(&lock, &entry).unwrap();
            }
        }));
    }
    for handle in handles {
        handle.join().unwrap();
    }

    let accounts = load_accounts(tmp.path()).unwrap();
    let mut names = accounts
        .iter()
        .map(|account| account.name.clone())
        .collect::<Vec<_>>();
    names.sort();
    let expected = (0..WORKERS)
        .map(|worker| format!("w{worker}@example.com"))
        .collect::<Vec<_>>();
    assert_eq!(names, expected, "an account was lost between writers");
    assert_eq!(
        accounts.len(),
        WORKERS,
        "a thread added its account more than once"
    );
    for entry in &accounts {
        assert_eq!(entry.username, format!("round {}", ROUNDS - 1));
    }
    // The file is exactly the rendered accounts, so it parses and no staging file is left.
    assert_eq!(
        fs::read_to_string(tmp.accounts()).unwrap(),
        render_accounts(&accounts)
    );
    assert_eq!(
        tmp.profile_entries(),
        vec!["accounts.json".to_owned()],
        "a staging file survived the writers"
    );
}

/// A second hold on the same profile waits for the first one to be dropped, rather than
/// stealing the lock. The wait is a bounded timeout: a short one while the first guard lives,
/// a generous one after it is released.
#[test]
fn a_second_lock_waits_until_the_first_is_released() {
    use std::sync::mpsc;
    use std::time::Duration;

    let tmp = TempProfile::new("accounts-lock-waits");
    let held = ProfileLock::acquire(tmp.path()).unwrap();
    let (sender, receiver) = mpsc::channel();
    let profile = tmp.path().to_path_buf();
    let waiter = std::thread::spawn(move || {
        let second = ProfileLock::acquire(&profile).unwrap();
        sender
            .send(second.profile().to_path_buf())
            .expect("the test stopped listening");
        second
    });

    assert!(
        receiver.recv_timeout(Duration::from_millis(200)).is_err(),
        "the second hold was granted while the first was still alive"
    );
    drop(held);
    assert_eq!(
        receiver
            .recv_timeout(Duration::from_secs(10))
            .expect("the second hold never came after the first was dropped"),
        tmp.path()
    );
    drop(waiter.join().unwrap());
}

/// The lock is on the directory itself: it creates no lock file and leaves the profile holding
/// only what a write puts there.
#[test]
fn the_lock_leaves_nothing_new_in_the_profile() {
    let tmp = TempProfile::new("accounts-lock-no-file");
    assert!(tmp.entries().is_empty(), "{:?}", tmp.entries());

    let lock = ProfileLock::acquire(tmp.path()).unwrap();
    assert_eq!(lock.profile(), tmp.path());
    assert_eq!(
        tmp.profile_entries(),
        Vec::<String>::new(),
        "the lock created a file"
    );
    put_account(&lock, &account(ME)).unwrap();
    assert_eq!(
        tmp.profile_entries(),
        vec!["accounts.json".to_owned()],
        "the lock left something beside the accounts file"
    );
    drop(lock);
    assert_eq!(
        tmp.profile_entries(),
        vec!["accounts.json".to_owned()],
        "releasing the lock left something behind"
    );
}
