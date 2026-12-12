//! SQLite persistence for whatsup.
//!
//! One profile directory holds `whatsup.sqlite`. [`Store`] is the write handle; [`Reader`] is a
//! read-only handle that never creates a profile or a database and works while another process
//! (or another connection in this process) is writing.

use std::collections::BTreeSet;
use std::ops::Deref;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use whatsup_core::event::{Calendar, Event, EventKey, NotifiedKey};
use whatsup_core::sync::SyncPlan;

mod row;
mod schema;

/// The schema version this build writes (`PRAGMA user_version`).
pub const SCHEMA: i32 = 1;
/// The database file name inside a profile directory.
pub const DB_FILE: &str = "whatsup.sqlite";

/// How long a connection waits for a lock before giving up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Everything that can go wrong talking to a profile.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("no whatsup profile at {0}; run `whatsup sync` first")]
    Missing(String),
    #[error(
        "the profile at {0} was written by a different whatsup build; delete it and run `whatsup sync`"
    )]
    Schema(String),
    #[error("profile I/O: {0}")]
    Io(#[from] std::io::Error),
    #[error("SQLite: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("{0}")]
    Invalid(String),
}

/// Which protocol an account speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccountKind {
    Google,
    Caldav,
}

impl AccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountKind::Google => "google",
            AccountKind::Caldav => "caldav",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "google" => Some(AccountKind::Google),
            "caldav" => Some(AccountKind::Caldav),
            _ => None,
        }
    }
}

/// One configured account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub kind: AccountKind,
    pub url: String,
    pub username: String,
}

/// The outcome of the last sync attempt for one account.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncState {
    pub account: String,
    pub at: i64,
    pub ok: bool,
    pub message: String,
    pub events: i64,
}

/// Read-only access to a profile.
#[derive(Debug)]
pub struct Reader {
    conn: Connection,
}

impl Reader {
    /// Open the profile at `profile` read-only.
    ///
    /// Never creates the directory, the database or its `-wal`/`-shm` companions: a profile
    /// without a database file is reported as [`Error::Missing`].
    pub fn open(profile: &Path) -> Result<Reader, Error> {
        let db = profile.join(DB_FILE);
        if !db.is_file() {
            return Err(Error::Missing(profile.display().to_string()));
        }
        let conn = Connection::open_with_flags(&db, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        conn.busy_timeout(BUSY_TIMEOUT)?;
        conn.execute_batch("PRAGMA query_only = ON;")?;
        if schema::version(&conn)? != SCHEMA {
            return Err(Error::Schema(profile.display().to_string()));
        }
        Ok(Reader { conn })
    }

    /// Every account, ordered by name.
    pub fn accounts(&self) -> Result<Vec<Account>, Error> {
        let mut stmt = self
            .conn
            .prepare("SELECT name, kind, url, username FROM accounts ORDER BY name")?;
        let rows = stmt.query_map([], row::raw_account)?;
        let raws = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter()
            .map(row::RawAccount::into_account)
            .collect::<Result<Vec<Account>, Error>>()
    }

    /// Every known calendar as `(account, calendar)`, ordered by `(account, id)`.
    pub fn calendars(&self) -> Result<Vec<(String, Calendar)>, Error> {
        let mut stmt = self
            .conn
            .prepare("SELECT account, id, name FROM calendars ORDER BY account, id")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                Calendar {
                    id: row.get(1)?,
                    name: row.get(2)?,
                },
            ))
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Error::from)
    }

    /// Every stored event, sorted by key.
    pub fn all_events(&self) -> Result<Vec<Event>, Error> {
        self.query_events(
            &format!(
                "SELECT {} FROM events ORDER BY account, calendar, id",
                row::EVENT_COLUMNS
            ),
            params![],
        )
    }

    /// Events overlapping the half-open window `[from, to)`, sorted by `(start, key)`.
    ///
    /// Overlap semantics are those of [`whatsup_core::event::Window::overlaps`], zero-length
    /// events included. `query` keeps events whose title, location or description contains it,
    /// ignoring case; it is compared as literal text, so SQL and LIKE metacharacters in it have
    /// no special meaning.
    pub fn events_between(
        &self,
        from: i64,
        to: i64,
        query: Option<&str>,
    ) -> Result<Vec<Event>, Error> {
        let mut events = self.query_events(
            &format!(
                "SELECT {} FROM events WHERE \
                 ((\"end\" > start AND \"end\" > ?1 AND start < ?2) \
                 OR (\"end\" <= start AND start >= ?1 AND start < ?2)) \
                 ORDER BY start, account, calendar, id",
                row::EVENT_COLUMNS
            ),
            params![from, to],
        )?;
        if let Some(query) = query {
            let needle = query.to_lowercase();
            if !needle.is_empty() {
                events.retain(|e| {
                    folds_to(&e.title, &needle)
                        || folds_to(&e.location, &needle)
                        || folds_to(&e.description, &needle)
                });
            }
        }
        Ok(events)
    }

    /// One event, if it is stored.
    pub fn event(&self, key: &EventKey) -> Result<Option<Event>, Error> {
        let sql = format!(
            "SELECT {} FROM events WHERE account = ?1 AND calendar = ?2 AND id = ?3",
            row::EVENT_COLUMNS
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let raw = stmt
            .query_row(params![key.account, key.calendar, key.id], row::raw_event)
            .optional()?;
        match raw {
            Some(raw) => raw.into_event().map(Some),
            None => Ok(None),
        }
    }

    /// Every reminder already shown.
    pub fn notified(&self) -> Result<BTreeSet<NotifiedKey>, Error> {
        let mut stmt = self
            .conn
            .prepare("SELECT account, calendar, id, start FROM notified")?;
        let rows = stmt.query_map([], |row| {
            Ok(NotifiedKey {
                key: EventKey {
                    account: row.get(0)?,
                    calendar: row.get(1)?,
                    id: row.get(2)?,
                },
                start: row.get(3)?,
            })
        })?;
        let keys = rows.collect::<rusqlite::Result<BTreeSet<_>>>()?;
        Ok(keys)
    }

    /// The last sync state of every account, ordered by account.
    pub fn sync_states(&self) -> Result<Vec<SyncState>, Error> {
        let mut stmt = self
            .conn
            .prepare("SELECT account, at, ok, message, events FROM sync_state ORDER BY account")?;
        let rows = stmt.query_map([], |row| {
            Ok(SyncState {
                account: row.get(0)?,
                at: row.get(1)?,
                ok: row.get::<_, i64>(2)? != 0,
                message: row.get(3)?,
                events: row.get(4)?,
            })
        })?;
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .map_err(Error::from)
    }

    /// Run one event query whose select list is exactly [`row::EVENT_COLUMNS`].
    fn query_events(&self, sql: &str, params: impl rusqlite::Params) -> Result<Vec<Event>, Error> {
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(params, row::raw_event)?;
        let raws = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        raws.into_iter()
            .map(row::RawEvent::into_event)
            .collect::<Result<Vec<Event>, Error>>()
    }
}

/// The write handle for a profile.
#[derive(Debug)]
pub struct Store {
    conn: Connection,
    reader: Reader,
}

impl Store {
    /// Open (creating if needed) the profile at `profile`.
    ///
    /// The directory is created with mode 0700. A database that is not stamped with exactly
    /// [`SCHEMA`] — older, newer, or never written — is deleted along with its `-wal`/`-shm`
    /// companions and created anew: there are no migrations, and deleting the profile and
    /// syncing again is the way across a schema change. A database at [`SCHEMA`] is opened as
    /// it is, without any DDL. The connection uses WAL, `synchronous=FULL`, foreign keys and a
    /// 5 second busy timeout.
    pub fn open(profile: &Path) -> Result<Store, Error> {
        use std::os::unix::fs::DirBuilderExt;

        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(profile)?;
        let db = profile.join(DB_FILE);
        let mut conn = Connection::open(&db)?;
        // A missing database is created empty here too, so this one test covers it as well.
        let stale = schema::version(&conn)? != SCHEMA;
        if stale {
            drop(conn);
            remove_db_files(&db)?;
            conn = Connection::open(&db)?;
        }
        schema::configure(&conn)?;
        if stale {
            schema::create(&conn)?;
        }
        let reader = Reader::open(profile)?;
        Ok(Store { conn, reader })
    }

    /// Read access over the same profile.
    pub fn reader(&self) -> &Reader {
        &self.reader
    }

    /// Insert or replace the account with this name.
    pub fn put_account(&mut self, account: &Account) -> Result<(), Error> {
        self.conn.execute(
            "INSERT INTO accounts(name, kind, url, username) VALUES(?1, ?2, ?3, ?4)
             ON CONFLICT(name) DO UPDATE SET
                 kind = excluded.kind, url = excluded.url, username = excluded.username",
            params![
                account.name,
                account.kind.as_str(),
                account.url,
                account.username
            ],
        )?;
        Ok(())
    }

    /// Remove an account and every row belonging to it. Returns whether the account existed.
    pub fn remove_account(&mut self, name: &str) -> Result<bool, Error> {
        let tx = self.conn.transaction()?;
        let existed = tx.execute("DELETE FROM accounts WHERE name = ?1", params![name])? > 0;
        for sql in [
            "DELETE FROM events WHERE account = ?1",
            "DELETE FROM calendars WHERE account = ?1",
            "DELETE FROM notified WHERE account = ?1",
            "DELETE FROM sync_state WHERE account = ?1",
        ] {
            tx.execute(sql, params![name])?;
        }
        tx.commit()?;
        Ok(existed)
    }

    /// Apply one sync result for `account` in a single transaction.
    ///
    /// The account's calendar list is replaced, deletes are applied before upserts, and the
    /// sync state is written last. Rows are keyed by each event's or key's own
    /// [`EventKey`] fields; `account` selects whose calendar list and sync state are written.
    pub fn apply_sync(
        &mut self,
        account: &str,
        calendars: &[Calendar],
        plan: &SyncPlan,
        state: &SyncState,
    ) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM calendars WHERE account = ?1", params![account])?;
        {
            let mut insert = tx.prepare(
                "INSERT OR REPLACE INTO calendars(account, id, name) VALUES(?1, ?2, ?3)",
            )?;
            for calendar in calendars {
                insert.execute(params![account, calendar.id, calendar.name])?;
            }
        }
        {
            let mut event =
                tx.prepare("DELETE FROM events WHERE account = ?1 AND calendar = ?2 AND id = ?3")?;
            let mut reminder = tx
                .prepare("DELETE FROM notified WHERE account = ?1 AND calendar = ?2 AND id = ?3")?;
            for key in &plan.delete {
                event.execute(params![key.account, key.calendar, key.id])?;
                reminder.execute(params![key.account, key.calendar, key.id])?;
            }
        }
        {
            let mut upsert = tx.prepare(row::UPSERT_EVENT)?;
            for event in &plan.upsert {
                upsert.execute(params![
                    event.key.account,
                    event.key.calendar,
                    event.key.id,
                    event.uid,
                    event.title,
                    event.location,
                    event.description,
                    event.start,
                    event.end,
                    flag(event.all_day),
                    event.status.as_str(),
                    event.response.as_str(),
                    flag(event.busy),
                    event.url,
                ])?;
            }
        }
        write_state(&tx, account, state)?;
        tx.commit()?;
        Ok(())
    }

    /// Record a sync attempt, for example a failed one.
    pub fn record_sync(&mut self, state: &SyncState) -> Result<(), Error> {
        write_state(&self.conn, &state.account, state)
    }

    /// Remember that these reminders were shown. Returns how many rows were new.
    pub fn mark_notified(&mut self, keys: &[NotifiedKey], at: i64) -> Result<usize, Error> {
        let tx = self.conn.transaction()?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO notified(account, calendar, id, start, at) \
                 VALUES(?1, ?2, ?3, ?4, ?5)",
            )?;
            for key in keys {
                inserted += stmt.execute(params![
                    key.key.account,
                    key.key.calendar,
                    key.key.id,
                    key.start,
                    at
                ])?;
            }
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Drop events that ended before `before` and reminders for starts before it.
    /// Returns how many rows were removed.
    pub fn prune(&mut self, before: i64) -> Result<usize, Error> {
        let tx = self.conn.transaction()?;
        let events = tx.execute("DELETE FROM events WHERE \"end\" < ?1", params![before])?;
        let notified = tx.execute("DELETE FROM notified WHERE start < ?1", params![before])?;
        tx.commit()?;
        Ok(events + notified)
    }
}

impl Deref for Store {
    type Target = Reader;

    fn deref(&self) -> &Reader {
        &self.reader
    }
}

/// Delete the database file and its `-wal`/`-shm` companions, ignoring absent ones.
fn remove_db_files(db: &Path) -> Result<(), Error> {
    for suffix in ["", "-wal", "-shm"] {
        let mut path = db.as_os_str().to_owned();
        path.push(suffix);
        match std::fs::remove_file(Path::new(&path)) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(Error::Io(err)),
        }
    }
    Ok(())
}

/// `1`/`0` for a boolean column.
fn flag(value: bool) -> i64 {
    if value { 1 } else { 0 }
}

/// Whether `haystack`, lowercased, contains the already-lowercased `needle`.
fn folds_to(haystack: &str, needle: &str) -> bool {
    haystack.to_lowercase().contains(needle)
}

/// Insert or replace the sync state of `account`.
fn write_state(conn: &Connection, account: &str, state: &SyncState) -> Result<(), Error> {
    conn.execute(
        "INSERT OR REPLACE INTO sync_state(account, at, ok, message, events) \
         VALUES(?1, ?2, ?3, ?4, ?5)",
        params![
            account,
            state.at,
            flag(state.ok),
            state.message,
            state.events
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::process;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Temp {
        base: PathBuf,
    }

    impl Temp {
        fn new(name: &str) -> Self {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let base = std::env::temp_dir()
                .join(format!("whatsup-store-{name}-{}-{nanos}", process::id()));
            fs::create_dir_all(&base).unwrap();
            Temp { base }
        }

        fn profile(&self) -> PathBuf {
            self.base.join("profile")
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.base));
        }
    }

    fn account(name: &str) -> Account {
        Account {
            name: name.to_owned(),
            kind: AccountKind::Google,
            url: String::new(),
            username: name.to_owned(),
        }
    }

    #[test]
    fn reader_connection_rejects_writes() {
        let temp = Temp::new("unit-read-only");
        let mut store = Store::open(&temp.profile()).unwrap();
        store.put_account(&account("me@example.com")).unwrap();

        let attempted = store.reader().conn.execute(
            "INSERT INTO accounts(name, kind, url, username) \
             VALUES('other@example.com', 'google', '', '')",
            [],
        );
        assert!(
            attempted.is_err(),
            "the read-only connection accepted a write"
        );

        // The writer itself is unharmed.
        store.put_account(&account("other@example.com")).unwrap();
        assert_eq!(store.accounts().unwrap().len(), 2);
    }
}
