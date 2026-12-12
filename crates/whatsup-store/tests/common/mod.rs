//! Shared fixtures for the store's integration tests.
#![allow(dead_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use whatsup_core::event::{Calendar, Event, EventKey, Response, Status};
use whatsup_core::feed::{Change, ChangeType, FeedRow};
use whatsup_store::{Access, Account, AccountKind, ChangePageRows, Store, SyncState};

/// Makes every fixture directory of one process unique, whatever the clock resolution.
static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// A throwaway directory under the system temp dir, removed on drop.
pub struct TempProfile {
    base: PathBuf,
    profile: PathBuf,
}

impl TempProfile {
    pub fn new(test: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let base = env::temp_dir().join(format!(
            "whatsup-store-{test}-{}-{nanos}-{sequence}",
            process::id()
        ));
        fs::create_dir_all(&base).unwrap();
        let profile = base.join("profile");
        TempProfile { base, profile }
    }

    /// The profile directory. It does not exist until a [`whatsup_store::Store`] creates it.
    pub fn path(&self) -> &Path {
        &self.profile
    }

    /// The database file inside the profile.
    pub fn db(&self) -> PathBuf {
        self.profile.join(whatsup_store::DB_FILE)
    }

    /// The accounts file inside the profile.
    pub fn accounts(&self) -> PathBuf {
        self.profile.join(whatsup_store::ACCOUNTS_FILE)
    }

    /// Entry names directly inside the profile, sorted. Nothing when it does not exist.
    pub fn profile_entries(&self) -> Vec<String> {
        let mut names = match fs::read_dir(&self.profile) {
            Ok(entries) => entries
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };
        names.sort();
        names
    }

    /// Entry names directly inside the base directory.
    pub fn entries(&self) -> Vec<String> {
        let mut names = fs::read_dir(&self.base)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect::<Vec<_>>();
        names.sort();
        names
    }
}

impl Drop for TempProfile {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.base));
    }
}

/// A plain read-only Google account, with the secret reference an added account would get.
pub fn account(name: &str) -> Account {
    Account {
        name: name.to_owned(),
        kind: AccountKind::Google,
        url: String::new(),
        username: name.to_owned(),
        access: Access::ReadOnly,
        secret: format!("file:{name}.json"),
    }
}

/// A CalDAV account.
pub fn caldav_account(name: &str, url: &str) -> Account {
    Account {
        name: name.to_owned(),
        kind: AccountKind::Caldav,
        url: url.to_owned(),
        username: name.to_owned(),
        access: Access::ReadOnly,
        secret: format!("file:{name}.json"),
    }
}

/// A calendar.
pub fn calendar(id: &str, name: &str) -> Calendar {
    Calendar {
        id: id.to_owned(),
        name: name.to_owned(),
    }
}

/// A minimal confirmed event.
pub fn event(account: &str, calendar: &str, id: &str, start: i64, end: i64) -> Event {
    Event {
        key: EventKey {
            account: account.to_owned(),
            calendar: calendar.to_owned(),
            id: id.to_owned(),
        },
        uid: format!("{id}@example.com"),
        title: format!("Event {id}"),
        location: String::new(),
        description: String::new(),
        start,
        end,
        all_day: false,
        status: Status::Confirmed,
        response: Response::Accepted,
        busy: true,
        url: String::new(),
    }
}

/// An event with a title.
pub fn titled(account: &str, calendar: &str, id: &str, start: i64, end: i64, title: &str) -> Event {
    let mut e = event(account, calendar, id, start, end);
    e.title = title.to_owned();
    e
}

/// An event key.
pub fn key(account: &str, calendar: &str, id: &str) -> EventKey {
    EventKey {
        account: account.to_owned(),
        calendar: calendar.to_owned(),
        id: id.to_owned(),
    }
}

/// A sync state.
pub fn state(account: &str, at: i64, ok: bool, message: &str, events: i64) -> SyncState {
    SyncState {
        account: account.to_owned(),
        at,
        ok,
        message: message.to_owned(),
        events,
    }
}

/// One page of the feed, unwrapped: a storage failure or a refused cursor panics this fixture.
pub fn page(
    store: &Store,
    after: Option<&str>,
    limit: usize,
    types: &[ChangeType],
    account: Option<&str>,
) -> ChangePageRows {
    store
        .changes(after, limit, types, account)
        .unwrap()
        .unwrap()
}

/// Every feed row, read by paging with a small limit so paging itself is exercised.
pub fn all_rows(store: &Store) -> Vec<FeedRow> {
    let mut rows = Vec::new();
    let mut after: Option<String> = None;
    loop {
        let page = page(store, after.as_deref(), 7, &[], None);
        let more = page.has_more;
        let cursor = page.cursor;
        rows.extend(page.rows);
        if !more {
            return rows;
        }
        after = Some(cursor);
    }
}

/// Every change in the feed, in sequence order.
pub fn all_changes(store: &Store) -> Vec<Change> {
    all_rows(store).into_iter().map(|row| row.change).collect()
}
