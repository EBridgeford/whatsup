//! Shared fixtures for the store's integration tests.
#![allow(dead_code)]

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::time::{SystemTime, UNIX_EPOCH};

use whatsup_core::event::{Calendar, Event, EventKey, NotifiedKey, Response, Status};
use whatsup_store::{Account, AccountKind, SyncState};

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
        let base = env::temp_dir().join(format!("whatsup-store-{test}-{}-{nanos}", process::id()));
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

/// A plain Google account.
pub fn account(name: &str) -> Account {
    Account {
        name: name.to_owned(),
        kind: AccountKind::Google,
        url: String::new(),
        username: name.to_owned(),
    }
}

/// A CalDAV account.
pub fn caldav_account(name: &str, url: &str) -> Account {
    Account {
        name: name.to_owned(),
        kind: AccountKind::Caldav,
        url: url.to_owned(),
        username: name.to_owned(),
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

/// A reminder dedup key.
pub fn note(account: &str, calendar: &str, id: &str, start: i64) -> NotifiedKey {
    NotifiedKey {
        key: key(account, calendar, id),
        start,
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
