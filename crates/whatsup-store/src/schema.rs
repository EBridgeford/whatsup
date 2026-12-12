//! The one schema and the pragmas the write connection uses.
//!
//! There is exactly one version of the tables ([crate::SCHEMA]) and no migrations: when the
//! tables change, the statements below change and a stale database is replaced, not upgraded.

use std::time::Duration;

use rusqlite::Connection;

use crate::{Error, SCHEMA};

/// How long a write connection waits for a lock before giving up.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// The whole schema, created once in a fresh database.
///
/// `changes` is the durable change feed: `seq` is `AUTOINCREMENT` so a sequence number is
/// never handed out twice, even after retention dropped rows. The event columns are `NULL` for
/// `account.*` rows, and `event_json` holds the event as the core type serialises it.
/// `meta` carries the database's feed id (16 lowercase hex characters, random, generated here
/// so a recreated database has a new one) and how far retention has dropped the feed.
pub(crate) const DDL: &str = r#"
CREATE TABLE accounts (
    name     TEXT PRIMARY KEY NOT NULL,
    kind     TEXT NOT NULL,
    url      TEXT NOT NULL,
    username TEXT NOT NULL,
    access   TEXT NOT NULL
);

CREATE TABLE calendars (
    account TEXT NOT NULL,
    id      TEXT NOT NULL,
    name    TEXT NOT NULL,
    PRIMARY KEY (account, id)
);

CREATE TABLE events (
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

CREATE INDEX events_by_start ON events (start);

CREATE TABLE changes (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    at         INTEGER NOT NULL,
    type       TEXT NOT NULL,
    account    TEXT NOT NULL,
    calendar   TEXT,
    id         TEXT,
    start      INTEGER,
    event_json TEXT,
    message    TEXT NOT NULL
);

CREATE INDEX changes_by_at ON changes (at);

CREATE TABLE meta (
    key   TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

INSERT INTO meta(key, value) VALUES
    ('feed', lower(hex(randomblob(8)))),
    ('last_dropped_seq', '0');

CREATE TABLE sync_state (
    account TEXT PRIMARY KEY NOT NULL,
    at      INTEGER NOT NULL,
    ok      INTEGER NOT NULL,
    message TEXT NOT NULL,
    events  INTEGER NOT NULL
);
"#;

/// The schema version the database claims (`PRAGMA user_version`).
pub(crate) fn version(conn: &Connection) -> Result<i32, Error> {
    Ok(conn.query_row("PRAGMA user_version", [], |row| row.get::<_, i32>(0))?)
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

/// Create the schema and stamp the version, in one transaction.
pub(crate) fn create(conn: &Connection) -> Result<(), Error> {
    let tx = conn.unchecked_transaction()?;
    tx.execute_batch(DDL)?;
    // `SCHEMA` is an integer constant, so this cannot carry SQL from outside.
    tx.execute_batch(&format!("PRAGMA user_version = {SCHEMA}"))?;
    tx.commit()?;
    Ok(())
}
