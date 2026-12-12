//! Shared fixtures for the whatsupctl integration tests: throwaway profiles under
//! the system temp dir, a seeded event set and a runner for the real binary.

#![allow(clippy::unwrap_used, clippy::expect_used)]
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, Output};
use std::time::{SystemTime, UNIX_EPOCH};

use whatsup_core::event::{Calendar, Event, EventKey, Fetched, Response, Status, Window};
use whatsup_core::sync::reconcile;
use whatsup_store::{Access, Account, AccountKind, Store, SyncState, put_account};

/// The binary under test.
pub const BIN: &str = env!("CARGO_BIN_EXE_whatsupctl");

/// The --now the fixtures are laid out around: 2026-12-15T20:00:00Z.
pub const NOW: &str = "2026-12-15T20:00:00Z";

/// The account all the Google fixtures belong to.
pub const ME: &str = "me@example.com";
/// The CalDAV account.
pub const CALDAV: &str = "caldav@example.com";
/// The CalDAV account's server.
pub const CALDAV_URL: &str = "https://caldav.example.com";

/// A throwaway base directory, removed on drop.
pub struct Temp {
    base: PathBuf,
}

impl Temp {
    /// A new directory whatsup-ctl-<name>-<pid>-<nanos> under the temp dir.
    pub fn new(name: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let base =
            env::temp_dir().join(format!("whatsup-ctl-{name}-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        Temp { base }
    }

    /// The base directory.
    pub fn path(&self) -> &Path {
        &self.base
    }

    /// The profile directory inside it; it exists only once a Store has run.
    pub fn profile(&self) -> PathBuf {
        self.base.join("profile")
    }

    /// The profile path as a string for argv.
    pub fn profile_arg(&self) -> String {
        self.profile().to_string_lossy().into_owned()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        drop(fs::remove_dir_all(&self.base));
    }
}

/// One finished run of the binary.
pub struct Run {
    pub status: i32,
    pub stdout: String,
    pub stderr: String,
}

/// Run the binary with TZ=UTC and a controlled environment.
pub fn run(args: &[&str]) -> Run {
    run_with(args, "UTC", &[])
}

/// Run the binary with a time zone and extra environment variables.
pub fn run_with(args: &[&str], tz: &str, envs: &[(&str, &str)]) -> Run {
    let mut command = Process::new(BIN);
    command.args(args).env("TZ", tz);
    for (name, value) in envs {
        command.env(name, value);
    }
    finish(command.output().unwrap())
}

/// Run the binary with the usual profile, --now and extra arguments.
pub fn query(temp: &Temp, tail: &[&str]) -> Run {
    let profile = temp.profile_arg();
    let mut args = vec!["--profile", profile.as_str(), "--now", NOW];
    args.extend_from_slice(tail);
    run(&args)
}

fn finish(output: Output) -> Run {
    Run {
        status: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8(output.stdout).unwrap(),
        stderr: String::from_utf8(output.stderr).unwrap(),
    }
}

/// The secret reference an account named `name` would carry.
///
/// Fixtures never need a real secret: the read-only binary neither opens nor prints it.
pub fn secret(name: &str) -> String {
    format!("file:{name}.json")
}

/// A read-only Google account.
pub fn account(name: &str) -> Account {
    Account {
        name: name.to_owned(),
        kind: AccountKind::Google,
        url: String::new(),
        username: name.to_owned(),
        access: Access::ReadOnly,
        secret: secret(name),
    }
}

/// A read-only CalDAV account.
pub fn caldav(name: &str, url: &str) -> Account {
    Account {
        name: name.to_owned(),
        kind: AccountKind::Caldav,
        url: url.to_owned(),
        username: name.to_owned(),
        access: Access::ReadOnly,
        secret: secret(name),
    }
}

/// A Google account with upstream write access.
pub fn writable(name: &str) -> Account {
    Account {
        access: Access::Modify,
        ..account(name)
    }
}

/// Seed one account into the profile's accounts file.
pub fn add_account(profile: &Path, account: &Account) {
    let lock = whatsup_store::ProfileLock::acquire(profile).unwrap();
    put_account(&lock, account).unwrap();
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
    let mut event = event(account, calendar, id, start, end);
    event.title = title.to_owned();
    event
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

/// Epoch seconds of an RFC 3339 instant (panics on bad input: fixtures are literals).
pub fn at(text: &str) -> i64 {
    whatsup_core::time::parse_rfc3339(text).unwrap()
}

/// The window every fixture fetch covers: wide enough to hold the seeded events.
pub fn window() -> Window {
    Window {
        start: at("2026-01-01T00:00:00Z"),
        end: at("2029-01-01T00:00:00Z"),
    }
}

/// Plan one sync of account_name from what a fetch returned, then apply it.
pub fn sync(
    store: &mut Store,
    account_name: &str,
    calendars: &[Calendar],
    events: Vec<Event>,
    state: SyncState,
) {
    let fetched = Fetched {
        calendars: calendars.to_vec(),
        incomplete: Vec::new(),
        events,
        warnings: Vec::new(),
    };
    let stored = store.all_events().unwrap();
    let plan = reconcile(&stored, &fetched, account_name, window());
    store
        .apply_sync(account_name, calendars, &plan, &state)
        .unwrap();
}

/// The fixture set every command test reads:
///
/// - me@example.com (google), calendars primary and work
/// - caldav@example.com (caldav, https://caldav.example.com), calendar personal
/// - timed, all-day, cancelled, declined, unicode and control-character events, one
///   in the past only search reaches.
///
/// Returns the temp directory holding the seeded profile.
pub fn seeded(name: &str) -> Temp {
    let temp = Temp::new(name);
    add_account(&temp.profile(), &account(ME));
    add_account(&temp.profile(), &caldav(CALDAV, CALDAV_URL));
    let mut store = Store::open(&temp.profile()).unwrap();

    let mut standup = titled(
        ME,
        "primary",
        "e1",
        at("2026-12-15T19:00:00Z"),
        at("2026-12-15T21:00:00Z"),
        "Standup",
    );
    standup.location = "Room 1".to_owned();
    standup.description = "Daily sync".to_owned();
    standup.url = "https://calendar.example.com/e1".to_owned();

    let mut offsite = titled(
        ME,
        "primary",
        "e2",
        at("2026-12-17T00:00:00Z"),
        at("2026-12-18T00:00:00Z"),
        "Offsite",
    );
    offsite.all_day = true;
    offsite.location = "HQ".to_owned();

    let mut cancelled = titled(
        ME,
        "primary",
        "e3",
        at("2026-12-15T22:00:00Z"),
        at("2026-12-15T23:00:00Z"),
        "Cancelled meeting",
    );
    cancelled.status = Status::Cancelled;

    let mut declined = titled(
        ME,
        "work",
        "e4",
        at("2026-12-15T23:00:00Z"),
        at("2026-12-15T23:30:00Z"),
        "Declined meeting",
    );
    declined.response = Response::Declined;

    let mut unicode = titled(
        ME,
        "work",
        "e5",
        at("2026-12-16T01:00:00Z"),
        at("2026-12-16T02:00:00Z"),
        "Café ☕ 会議",
    );
    unicode.location = "Zoom".to_owned();
    unicode.description = "ünïcode notes".to_owned();

    // A title and location written by someone else, with every character that could
    // forge a second line or a terminal escape.
    let mut nasty = titled(
        ME,
        "work",
        "e6",
        at("2026-12-16T03:00:00Z"),
        at("2026-12-16T04:00:00Z"),
        "Tab\there\nLine\r\nESC\x1b[31mred",
    );
    nasty.location = "Loc\twith\nnewline".to_owned();
    nasty.description = "desc with \x07bell and \x1b[2Jclear".to_owned();

    let mut past = titled(
        ME,
        "primary",
        "e7",
        at("2026-12-01T10:00:00Z"),
        at("2026-12-01T11:00:00Z"),
        "Retrospective",
    );
    past.location = "Room 5".to_owned();
    past.description = "Discuss 100% of plans and 50% less".to_owned();

    let ancient = titled(
        ME,
        "primary",
        "e8",
        at("2026-10-01T10:00:00Z"),
        at("2026-10-01T11:00:00Z"),
        "Ancient",
    );

    let future = titled(
        ME,
        "primary",
        "e9",
        at("2028-01-01T10:00:00Z"),
        at("2028-01-01T11:00:00Z"),
        "Far future",
    );

    let mut review = titled(
        ME,
        "work",
        "e10",
        at("2026-12-15T20:15:00Z"),
        at("2026-12-15T20:45:00Z"),
        "Design review",
    );
    review.location = "Room 2".to_owned();

    let mut lunch = titled(
        CALDAV,
        "personal",
        "f1",
        at("2026-12-15T20:30:00Z"),
        at("2026-12-15T21:30:00Z"),
        "Team lunch",
    );
    lunch.location = "Café".to_owned();

    sync(
        &mut store,
        ME,
        &[calendar("primary", "Primary"), calendar("work", "Work")],
        vec![
            standup, offsite, cancelled, declined, unicode, nasty, past, ancient, future, review,
        ],
        state(ME, at("2026-12-15T19:00:00Z"), true, "ok", 10),
    );
    sync(
        &mut store,
        CALDAV,
        &[calendar("personal", "Personal")],
        vec![lunch],
        state(
            CALDAV,
            at("2026-12-15T18:30:00Z"),
            false,
            "sign-in is needed again: token expired",
            1,
        ),
    );
    temp
}

/// Every file under root, keyed by relative path, with length, content hash and
/// modification time.
pub fn snapshot(root: &Path) -> BTreeMap<String, (u64, u64, SystemTime)> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    let mut files = BTreeMap::new();
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let path = entry.path();
        let metadata = entry.metadata().unwrap();
        if metadata.is_dir() {
            continue;
        }
        let bytes = fs::read(&path).unwrap();
        let mut hasher = DefaultHasher::new();
        bytes.hash(&mut hasher);
        let name = entry.file_name().to_string_lossy().into_owned();
        files.insert(
            name,
            (
                bytes.len() as u64,
                hasher.finish(),
                metadata.modified().unwrap(),
            ),
        );
    }
    files
}

/// The permission bits of the profile directory and of every file directly inside it,
/// keyed by name (the directory itself is `".`").
pub fn modes(root: &Path) -> BTreeMap<String, u32> {
    use std::os::unix::fs::PermissionsExt;

    let mut modes = BTreeMap::new();
    let dir = fs::metadata(root).unwrap();
    modes.insert(".".to_owned(), dir.permissions().mode() & 0o777);
    for entry in fs::read_dir(root).unwrap() {
        let entry = entry.unwrap();
        let metadata = entry.metadata().unwrap();
        if metadata.is_dir() {
            continue;
        }
        modes.insert(
            entry.file_name().to_string_lossy().into_owned(),
            metadata.permissions().mode() & 0o777,
        );
    }
    modes
}

/// A one-calendar Google account for the small window-edge fixtures.
fn simple_store(temp: &Temp, events: Vec<Event>) {
    add_account(&temp.profile(), &account(ME));
    let mut store = Store::open(&temp.profile()).unwrap();
    let count = events.len() as i64;
    sync(
        &mut store,
        ME,
        &[calendar("c", "C")],
        events,
        state(ME, at("2026-12-15T19:00:00Z"), true, "ok", count),
    );
}

/// Events that pin down the edges of upcoming's window around NOW: one that ended
/// exactly at now, one that starts exactly at now, a zero-length one, and one two
/// hours out.
pub fn edge_profile(name: &str) -> Temp {
    let temp = Temp::new(name);
    let ended = titled(
        ME,
        "c",
        "ended",
        at("2026-12-15T18:00:00Z"),
        at("2026-12-15T20:00:00Z"),
        "Ended",
    );
    let started = titled(
        ME,
        "c",
        "started",
        at("2026-12-15T20:00:00Z"),
        at("2026-12-15T21:00:00Z"),
        "Started",
    );
    let zero = titled(
        ME,
        "c",
        "zero",
        at("2026-12-15T20:30:00Z"),
        at("2026-12-15T20:30:00Z"),
        "Zero",
    );
    let next = titled(
        ME,
        "c",
        "next",
        at("2026-12-15T22:00:00Z"),
        at("2026-12-15T23:00:00Z"),
        "Next",
    );
    simple_store(&temp, vec![ended, started, zero, next]);
    temp
}

/// Two events around the local midnight that separates 2026-12-16 from 2026-12-17 in
/// a zone west of UTC (03:00Z and 06:00Z).
pub fn midnight_profile(name: &str) -> Temp {
    let temp = Temp::new(name);
    let early = titled(
        ME,
        "c",
        "early",
        at("2026-12-16T03:00:00Z"),
        at("2026-12-16T03:30:00Z"),
        "Early",
    );
    let late = titled(
        ME,
        "c",
        "late",
        at("2026-12-16T06:00:00Z"),
        at("2026-12-16T06:30:00Z"),
        "Late",
    );
    simple_store(&temp, vec![early, late]);
    temp
}

/// A profile with one account and no sync yet: nothing but the account row.
pub fn account_only(name: &str) -> Temp {
    let temp = Temp::new(name);
    add_account(&temp.profile(), &account("never@example.com"));
    Store::open(&temp.profile()).unwrap();
    temp
}

/// A profile with a synced-looking account file but no database at all.
pub fn accounts_only(name: &str) -> Temp {
    let temp = Temp::new(name);
    add_account(&temp.profile(), &writable("new@example.com"));
    temp
}
