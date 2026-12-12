//! Schema, pragmas and version handling.

use std::time::Duration;

use rusqlite::Connection;

use crate::{Error, SCHEMA};

/// How long a write connection waits for a lock before giving up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The whole schema. Every statement is idempotent.
pub(crate) const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS accounts (
    name     TEXT PRIMARY KEY NOT NULL,
    kind     TEXT NOT NULL,
    url      TEXT NOT NULL,
    username TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS calendars (
    account TEXT NOT NULL,
    id      TEXT NOT NULL,
    name    TEXT NOT NULL,
    PRIMARY KEY (account, id)
);

CREATE TABLE IF NOT EXISTS events (
    account     TEXT NOT NULL,
    calendar    TEXT NOT NULL,
    id          TEXT NOT NULL,
    uid         TEXT NOT NULL,
    title       TEXT NOT NULL,
    location    TEXT NOT NULL,
    description TEXT NOT NULL,
    start       INTEGER NOT NULL,
    "end"       INTEGER NOT NULL,
    all_day     INTEGER NOT NULL,
    status      TEXT NOT NULL,
    response    TEXT NOT NULL,
    busy        INTEGER NOT NULL,
    url         TEXT NOT NULL,
    PRIMARY KEY (account, calendar, id)
);

CREATE INDEX IF NOT EXISTS events_by_start ON events (start);

CREATE TABLE IF NOT EXISTS notified (
    account  TEXT NOT NULL,
    calendar TEXT NOT NULL,
    id       TEXT NOT NULL,
    start    INTEGER NOT NULL,
    at       INTEGER NOT NULL,
    PRIMARY KEY (account, calendar, id, start)
);

CREATE TABLE IF NOT EXISTS sync_state (
    account TEXT PRIMARY KEY NOT NULL,
    at      INTEGER NOT NULL,
    ok      INTEGER NOT NULL,
    message TEXT NOT NULL,
    events  INTEGER NOT NULL
);
"#;

/// Fail when the profile was written by a newer build.
pub(crate) fn check_version(conn: &Connection) -> Result<(), Error> {
    let version = conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?;
    if version > SCHEMA {
        return Err(Error::Newer);
    }
    Ok(())
}

/// Durable, concurrent-safe, foreign-key enforcing write settings.
pub(crate) fn configure(conn: &Connection) -> Result<(), Error> {
    conn.busy_timeout(BUSY_TIMEOUT)?;
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = FULL;
         PRAGMA foreign_keys = ON;",
    )?;
    Ok(())
}

/// Create the schema and stamp the version.
pub(crate) fn init(conn: &Connection) -> Result<(), Error> {
    conn.execute_batch(DDL)?;
    // `SCHEMA` is an integer constant, so this cannot carry SQL from outside.
    conn.execute_batch(&format!("PRAGMA user_version = {SCHEMA}"))?;
    Ok(())
}
