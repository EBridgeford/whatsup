//! Account access round-trips, replacement and rejection of unknown values.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::{TempProfile, caldav_account};
use rusqlite::Connection;
use whatsup_store::{Access, Account, AccountKind, Error, Reader, Store};

const ME: &str = "me@example.com";

fn with_access(mut account: Account, access: Access) -> Account {
    account.access = access;
    account
}

#[test]
fn access_round_trips_for_both_values() {
    let tmp = TempProfile::new("access-roundtrip");
    let mut store = Store::open(tmp.path()).unwrap();
    store
        .put_account(&with_access(
            caldav_account(ME, "https://example.com/dav"),
            Access::ReadOnly,
        ))
        .unwrap();
    assert_eq!(store.accounts().unwrap()[0].access, Access::ReadOnly);

    store
        .put_account(&with_access(
            caldav_account(ME, "https://example.com/dav"),
            Access::Modify,
        ))
        .unwrap();
    assert_eq!(store.accounts().unwrap()[0].access, Access::Modify);

    // A second account keeps its own access.
    store
        .put_account(&with_access(
            caldav_account("work@example.com", "https://example.com/dav"),
            Access::ReadOnly,
        ))
        .unwrap();
    let by_name = store
        .accounts()
        .unwrap()
        .into_iter()
        .map(|account| (account.name, account.access))
        .collect::<Vec<_>>();
    assert_eq!(
        by_name,
        vec![
            (ME.to_owned(), Access::Modify),
            ("work@example.com".to_owned(), Access::ReadOnly),
        ]
    );

    // The read-only reader sees the same values.
    let reader = Reader::open(tmp.path()).unwrap();
    assert_eq!(
        reader
            .accounts()
            .unwrap()
            .into_iter()
            .map(|account| account.access)
            .collect::<Vec<_>>(),
        vec![Access::Modify, Access::ReadOnly]
    );
}

#[test]
fn a_second_put_account_of_the_same_name_replaces_its_access() {
    let tmp = TempProfile::new("access-replace");
    let mut store = Store::open(tmp.path()).unwrap();
    store
        .put_account(&with_access(
            caldav_account(ME, "https://example.com/dav"),
            Access::Modify,
        ))
        .unwrap();
    store
        .put_account(&with_access(
            caldav_account(ME, "https://example.com/dav"),
            Access::ReadOnly,
        ))
        .unwrap();
    assert_eq!(
        store.accounts().unwrap(),
        vec![with_access(
            caldav_account(ME, "https://example.com/dav"),
            Access::ReadOnly
        )]
    );
    assert_eq!(
        store.accounts().unwrap().len(),
        1,
        "the name was replaced, not added"
    );
}

#[test]
fn access_text_round_trips_and_nothing_else_parses() {
    for (access, text) in [(Access::ReadOnly, "read-only"), (Access::Modify, "modify")] {
        assert_eq!(access.as_str(), text);
        assert_eq!(Access::parse(text), Some(access));
    }
    for text in ["", "ReadOnly", "readonly", "write", "read_only", "MODIFY"] {
        assert_eq!(Access::parse(text), None, "{text:?} must not parse");
    }
}

#[test]
fn an_unknown_stored_access_is_invalid() {
    let tmp = TempProfile::new("access-unknown");
    let mut store = Store::open(tmp.path()).unwrap();
    store
        .put_account(&with_access(
            caldav_account(ME, "https://example.com/dav"),
            Access::Modify,
        ))
        .unwrap();
    {
        let conn = Connection::open(tmp.db()).unwrap();
        conn.execute("UPDATE accounts SET access = 'write' WHERE name = ?1", [ME])
            .unwrap();
    }
    match Reader::open(tmp.path()).unwrap().accounts() {
        Err(Error::Invalid(sentence)) => {
            assert_eq!(sentence, "unknown account access \"write\"")
        }
        other => panic!("expected Error::Invalid, got {other:?}"),
    }
    // The account kind is checked the same way.
    {
        let conn = Connection::open(tmp.db()).unwrap();
        conn.execute(
            "UPDATE accounts SET access = 'modify', kind = 'imap' WHERE name = ?1",
            [ME],
        )
        .unwrap();
    }
    match Reader::open(tmp.path()).unwrap().accounts() {
        Err(Error::Invalid(sentence)) => assert_eq!(sentence, "unknown account kind \"imap\""),
        other => panic!("expected Error::Invalid, got {other:?}"),
    }
    assert_eq!(AccountKind::parse("google"), Some(AccountKind::Google));
}
