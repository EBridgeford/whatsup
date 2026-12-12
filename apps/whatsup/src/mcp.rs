//! The MCP server on stdin/stdout: the core speaks the protocol, this wires it to the
//! profile's cache, its change feed, the clock and the network.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{Value, json};
use whatsup_core::event::{Calendar, Event, EventKey};
use whatsup_core::feed::ChangeType;
use whatsup_core::mcp as core_mcp;
use whatsup_core::mcp::{Backend, ChangePage};
use whatsup_core::time::{self, Offsets};
use whatsup_store::Store;

use crate::cli::DEFAULT_DAYS;
use crate::clock::{Clock, LocalZone};
use crate::secrets::Secrets;
use crate::sync;

/// Everything the MCP tools need, tied to one profile.
pub struct Shell {
    store: Store,
    profile: PathBuf,
    clock: Clock,
    zone: LocalZone,
    secrets: Secrets,
}

impl Shell {
    pub fn new(
        store: Store,
        profile: PathBuf,
        clock: Clock,
        zone: LocalZone,
        secrets: Secrets,
    ) -> Shell {
        Shell {
            store,
            profile,
            clock,
            zone,
            secrets,
        }
    }
}

impl Backend for Shell {
    fn now(&self) -> i64 {
        self.clock.now()
    }

    fn offsets(&self) -> &dyn Offsets {
        &self.zone
    }

    fn status(&mut self) -> std::result::Result<Value, String> {
        let accounts = self.store.accounts().map_err(|error| error.to_string())?;
        let calendars = self
            .store
            .calendars()
            .map_err(|error| error.to_string())?
            .len();
        let events = self
            .store
            .all_events()
            .map_err(|error| error.to_string())?
            .len();
        let sync = self
            .store
            .sync_states()
            .map_err(|error| error.to_string())?;
        let feed = self.store.feed().map_err(|error| error.to_string())?;
        Ok(json!({
            "profile": self.profile.display().to_string(),
            "feed": feed,
            "accounts": accounts
                .iter()
                .map(|account| json!({"name": account.name, "kind": account.kind.as_str()}))
                .collect::<Vec<Value>>(),
            "calendars": calendars,
            "events": events,
            "sync": sync
                .iter()
                .map(|state| json!({
                    "account": state.account,
                    "at": time::format_rfc3339_utc(state.at),
                    "ok": state.ok,
                    "message": state.message,
                    "events": state.events,
                }))
                .collect::<Vec<Value>>(),
        }))
    }

    fn accounts(&mut self) -> std::result::Result<Value, String> {
        let accounts = self.store.accounts().map_err(|error| error.to_string())?;
        Ok(json!({
            "accounts": accounts
                .iter()
                .map(|account| json!({
                    "name": account.name,
                    "kind": account.kind.as_str(),
                    "url": account.url,
                    "username": account.username,
                }))
                .collect::<Vec<Value>>(),
        }))
    }

    fn calendars(&mut self) -> std::result::Result<Vec<(String, Calendar)>, String> {
        self.store.calendars().map_err(|error| error.to_string())
    }

    fn events(
        &mut self,
        from: i64,
        to: i64,
        query: Option<&str>,
    ) -> std::result::Result<Vec<Event>, String> {
        self.store
            .events_between(from, to, query)
            .map_err(|error| error.to_string())
    }

    fn event(&mut self, key: &EventKey) -> std::result::Result<Option<Event>, String> {
        self.store.event(key).map_err(|error| error.to_string())
    }

    fn changes(
        &mut self,
        after: Option<&str>,
        limit: usize,
        types: &[ChangeType],
        account: Option<&str>,
    ) -> std::result::Result<ChangePage, String> {
        let page = self
            .store
            .changes(after, limit, types, account)
            .map_err(|error| error.to_string())?;
        match page {
            Ok(rows) => Ok(ChangePage {
                feed: rows.feed,
                rows: rows.rows,
                cursor: rows.cursor,
                has_more: rows.has_more,
            }),
            // A cursor the feed cannot read after is an answer, not a failed read.
            Err(cursor) => Err(cursor.to_string()),
        }
    }

    fn sync(&mut self, account: Option<&str>) -> std::result::Result<Value, String> {
        let now = self.clock.now();
        let outcomes = sync::sync_all(
            &mut self.store,
            &self.secrets,
            now,
            sync::window(now, DEFAULT_DAYS),
            account,
        )
        .map_err(|error| error.to_string())?;
        Ok(sync::results_json(&outcomes))
    }
}

/// Serves MCP until stdin ends. stdout carries answers and nothing else.
pub fn serve(mut shell: Shell) -> crate::Result<u8> {
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = line?;
        if let Some(answer) = core_mcp::handle_line(&line, &mut shell) {
            stdout.write_all(answer.as_bytes())?;
            stdout.write_all(b"\n")?;
            stdout.flush()?;
        }
    }
    Ok(0)
}
