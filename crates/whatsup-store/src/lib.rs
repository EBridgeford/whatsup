//! SQLite persistence for whatsup.
//!
//! One profile directory holds `whatsup.sqlite`. [`Store`] is the write handle and the only
//! place that appends to the durable change feed; [`Reader`] is a read-only handle that never
//! creates a profile or a database and works while another process (or another connection in
//! this process) is writing.
//!
//! A consumer follows the feed by keeping the cursor [`Reader::changes`] hands it: the store
//! keeps the ordered changes and no per-consumer state, so nothing has to be marked as read.

use std::ops::Deref;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use whatsup_core::event::{Calendar, Event, EventKey};
use whatsup_core::feed::{self, Change, ChangeType, Cursor, CursorError, FeedRow};
use whatsup_core::sync::SyncPlan;

mod row;
mod schema;

/// The schema version this build writes (`PRAGMA user_version`).
pub const SCHEMA: i32 = 3;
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
        "the database at {0} was written by a different whatsup build; the next `whatsup` command that writes (for example `whatsup sync`) replaces it with an empty one, after which every account must be added again"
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

/// What this build may do with an account's calendars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Read the account's calendars and events; never change anything upstream.
    ReadOnly,
    /// Read, and also create events upstream.
    Modify,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::ReadOnly => "read-only",
            Access::Modify => "modify",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "read-only" => Some(Access::ReadOnly),
            "modify" => Some(Access::Modify),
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
    pub access: Access,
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

/// One page of the change feed, as a consumer reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangePageRows {
    /// The database's feed id: the first half of every cursor it issues.
    pub feed: String,
    /// The changes after the requested position, in sequence order, at most the requested limit.
    pub rows: Vec<FeedRow>,
    /// The position to pass back to read what follows this page. When no row is returned this
    /// is the newest sequence number the feed has issued, so a filtered reader does not rescan.
    pub cursor: String,
    /// Whether more matching rows exist beyond this page.
    pub has_more: bool,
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
            .prepare("SELECT name, kind, url, username, access FROM accounts ORDER BY name")?;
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

    /// This database's feed id: 16 lowercase hex characters.
    pub fn feed(&self) -> Result<String, Error> {
        meta_value(&self.conn, "feed")
    }

    /// One page of the change feed.
    ///
    /// `after` is a cursor this database issued or was handed by a consumer; `limit` is the most
    /// rows to return; an empty `types` selects every kind, and `account` narrows to one account
    /// when it is set. `None` starts at the oldest retained change.
    ///
    /// The outer error is a storage failure. The inner one reports a cursor that cannot be read
    /// after ([`CursorError`]); that is an answer to the caller, not a failed read.
    pub fn changes(
        &self,
        after: Option<&str>,
        limit: usize,
        types: &[ChangeType],
        account: Option<&str>,
    ) -> Result<Result<ChangePageRows, CursorError>, Error> {
        // One read transaction, so the cursor check and the rows it authorises see the same
        // snapshot even while another process syncs or prunes.
        let tx = self.conn.unchecked_transaction()?;
        let feed = meta_value(&tx, "feed")?;
        let last_dropped_seq = meta_value(&tx, "last_dropped_seq")?
            .parse::<i64>()
            .map_err(|_| {
                Error::Invalid("the profile's last dropped sequence is not a number".to_owned())
            })?;
        let (oldest_seq, newest_seq) =
            tx.query_row("SELECT MIN(seq), MAX(seq) FROM changes", [], |row| {
                Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?))
            })?;
        // The highest sequence number ever handed out, even if retention dropped that row.
        let newest_seq = newest_seq.unwrap_or(0).max(last_dropped_seq);
        let start = match feed::check_cursor(after, &feed, oldest_seq, newest_seq, last_dropped_seq)
        {
            Ok(seq) => seq,
            Err(err) => return Ok(Err(err)),
        };
        let newest_cursor = Cursor {
            feed: feed.clone(),
            seq: newest_seq,
        }
        .encode();
        if limit == 0 {
            tx.commit()?;
            return Ok(Ok(ChangePageRows {
                feed,
                rows: Vec::new(),
                cursor: newest_cursor,
                has_more: false,
            }));
        }

        let mut sql = format!("SELECT {} FROM changes WHERE seq > ?1", row::CHANGE_COLUMNS);
        let mut args: Vec<Box<dyn rusqlite::ToSql>> = vec![Box::new(start)];
        if !types.is_empty() {
            sql.push_str(" AND type IN (");
            for (index, kind) in types.iter().enumerate() {
                if index > 0 {
                    sql.push_str(", ");
                }
                sql.push('?');
                args.push(Box::new(kind.as_str()));
            }
            sql.push(')');
        }
        if let Some(account) = account {
            sql.push_str(" AND account = ?");
            args.push(Box::new(account.to_owned()));
        }
        sql.push_str(" ORDER BY seq LIMIT ?");
        let wanted = i64::try_from(limit).unwrap_or(i64::MAX - 1) + 1;
        args.push(Box::new(wanted));
        let raws = {
            let mut stmt = tx.prepare(&sql)?;
            let mapped = stmt.query_map(params_from_iter(args), row::raw_change)?;
            mapped.collect::<rusqlite::Result<Vec<_>>>()?
        };
        let has_more = raws.len() > limit;
        let page = raws
            .into_iter()
            .take(limit)
            .map(row::RawChange::into_feed_row)
            .collect::<Result<Vec<FeedRow>, Error>>()?;
        let cursor = match page.last() {
            Some(row) => Cursor {
                feed: feed.clone(),
                seq: row.seq,
            }
            .encode(),
            None => newest_cursor,
        };
        tx.commit()?;
        Ok(Ok(ChangePageRows {
            feed,
            rows: page,
            cursor,
            has_more,
        }))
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
            "INSERT INTO accounts(name, kind, url, username, access) \
             VALUES(?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(name) DO UPDATE SET
                 kind = excluded.kind, url = excluded.url, username = excluded.username,
                 access = excluded.access",
            params![
                account.name,
                account.kind.as_str(),
                account.url,
                account.username,
                account.access.as_str()
            ],
        )?;
        Ok(())
    }

    /// Remove an account and every row belonging to it, and append an `account.removed` change.
    /// Returns whether the account existed; a name that was not known appends nothing.
    pub fn remove_account(&mut self, name: &str, at: i64) -> Result<bool, Error> {
        let tx = self.conn.transaction()?;
        let existed = tx.execute("DELETE FROM accounts WHERE name = ?1", params![name])? > 0;
        if !existed {
            tx.commit()?;
            return Ok(false);
        }
        for sql in [
            "DELETE FROM events WHERE account = ?1",
            "DELETE FROM calendars WHERE account = ?1",
            "DELETE FROM sync_state WHERE account = ?1",
        ] {
            tx.execute(sql, params![name])?;
        }
        append_change(
            &tx,
            at,
            &Change {
                kind: ChangeType::AccountRemoved,
                account: name.to_owned(),
                event: None,
                message: String::new(),
            },
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// Apply one sync result for `account` in a single transaction.
    ///
    /// The account's calendar list is replaced, deletes are applied before upserts, the sync
    /// state is written, and finally one feed row is appended per change the plan represents —
    /// computed against the events as they are stored inside this same transaction — plus an
    /// account trouble or recovery row when the outcome is a transition. A plan that changes
    /// nothing and no account transition append nothing, so an unchanged sync leaves the feed
    /// untouched. Rows are keyed by each event's or key's own [`EventKey`] fields; `account`
    /// selects whose calendar list, sync state and previous outcome are read.
    pub fn apply_sync(
        &mut self,
        account: &str,
        calendars: &[Calendar],
        plan: &SyncPlan,
        state: &SyncState,
    ) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        let previous_ok = previous_ok(&tx, account)?;
        let stored = {
            let sql = format!(
                "SELECT {} FROM events WHERE account = ?1 AND calendar = ?2 AND id = ?3",
                row::EVENT_COLUMNS
            );
            let mut load = tx.prepare(&sql)?;
            let mut stored = Vec::new();
            for key in plan.delete.iter().chain(plan.upsert.iter().map(|e| &e.key)) {
                let raw = load
                    .query_row(params![key.account, key.calendar, key.id], row::raw_event)
                    .optional()?;
                if let Some(raw) = raw {
                    stored.push(raw.into_event()?);
                }
            }
            stored
        };
        let changes = feed::changes_for_plan(&stored, plan);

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
            let mut delete =
                tx.prepare("DELETE FROM events WHERE account = ?1 AND calendar = ?2 AND id = ?3")?;
            for key in &plan.delete {
                delete.execute(params![key.account, key.calendar, key.id])?;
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
        for change in &changes {
            append_change(&tx, state.at, change)?;
        }
        if let Some(change) = feed::account_change(previous_ok, state.ok, account, &state.message) {
            append_change(&tx, state.at, &change)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Record a sync attempt — for example a failed one — in one transaction.
    ///
    /// Writes the sync state and appends an `account.trouble` or `account.recovered` row when
    /// the outcome is a transition; a repeated failure or a repeated success appends nothing.
    pub fn record_sync(&mut self, state: &SyncState) -> Result<(), Error> {
        let tx = self.conn.transaction()?;
        let previous_ok = previous_ok(&tx, &state.account)?;
        write_state(&tx, &state.account, state)?;
        if let Some(change) =
            feed::account_change(previous_ok, state.ok, &state.account, &state.message)
        {
            append_change(&tx, state.at, &change)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Drop events that ended before `events_before` and feed rows recorded before
    /// `changes_before`.
    ///
    /// Dropping a past event appends nothing: the feed reports upstream changes, not the local
    /// cache aging. Dropping feed rows moves the database's `last_dropped_seq` up to the highest
    /// sequence number it dropped, so a cursor that pointed into the dropped range is refused
    /// and sequence numbers are never reused. Returns how many rows were removed.
    pub fn prune(&mut self, events_before: i64, changes_before: i64) -> Result<usize, Error> {
        let tx = self.conn.transaction()?;
        let dropped_seq: Option<i64> = tx.query_row(
            "SELECT MAX(seq) FROM changes WHERE at < ?1",
            params![changes_before],
            |row| row.get(0),
        )?;
        let events = tx.execute(
            "DELETE FROM events WHERE \"end\" < ?1",
            params![events_before],
        )?;
        let changes = tx.execute("DELETE FROM changes WHERE at < ?1", params![changes_before])?;
        if let Some(dropped) = dropped_seq {
            let high_water = meta_value(&tx, "last_dropped_seq")?
                .parse::<i64>()
                .map_err(|_| {
                    Error::Invalid("the profile's last dropped sequence is not a number".to_owned())
                })?;
            if dropped > high_water {
                tx.execute(
                    "UPDATE meta SET value = ?1 WHERE key = 'last_dropped_seq'",
                    params![dropped.to_string()],
                )?;
            }
        }
        tx.commit()?;
        Ok(events + changes)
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

/// The account's previous sync outcome, if it has one.
fn previous_ok(conn: &Connection, account: &str) -> Result<Option<bool>, Error> {
    let ok: Option<i64> = conn
        .query_row(
            "SELECT ok FROM sync_state WHERE account = ?1",
            params![account],
            |row| row.get(0),
        )
        .optional()?;
    Ok(ok.map(|value| value != 0))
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

/// Append one change to the feed, in the caller's transaction.
fn append_change(conn: &Connection, at: i64, change: &Change) -> Result<(), Error> {
    let (calendar, id, start, event_json) =
        match &change.event {
            Some(event) => (
                Some(event.key.calendar.as_str()),
                Some(event.key.id.as_str()),
                Some(event.start),
                Some(serde_json::to_string(event).map_err(|err| {
                    Error::Invalid(format!("an event could not be recorded: {err}"))
                })?),
            ),
            None => (None, None, None, None),
        };
    conn.execute(
        "INSERT INTO changes(at, type, account, calendar, id, start, event_json, message) \
         VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            at,
            change.kind.as_str(),
            change.account,
            calendar,
            id,
            start,
            event_json,
            change.message
        ],
    )?;
    Ok(())
}

/// One `meta` value.
fn meta_value(conn: &Connection, key: &str) -> Result<String, Error> {
    let value: Option<String> = conn
        .query_row(
            "SELECT value FROM meta WHERE key = ?1",
            params![key],
            |row| row.get(0),
        )
        .optional()?;
    value.ok_or_else(|| Error::Invalid(format!("the profile has no {key}")))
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
            access: crate::Access::ReadOnly,
        }
    }

    #[test]
    fn reader_connection_rejects_writes() {
        let temp = Temp::new("unit-read-only");
        let mut store = Store::open(&temp.profile()).unwrap();
        store.put_account(&account("me@example.com")).unwrap();

        for sql in [
            "INSERT INTO accounts(name, kind, url, username) \
             VALUES('other@example.com', 'google', '', '')",
            "INSERT INTO changes(at, type, account, message) \
             VALUES(0, 'account.removed', 'other@example.com', '')",
            "UPDATE meta SET value = 'fedcba9876543210' WHERE key = 'feed'",
        ] {
            let attempted = store.reader().conn.execute(sql, []);
            assert!(
                attempted.is_err(),
                "the read-only connection accepted a write: {sql}"
            );
        }

        // The writer itself is unharmed.
        store.put_account(&account("other@example.com")).unwrap();
        assert_eq!(store.accounts().unwrap().len(), 2);
    }
}
