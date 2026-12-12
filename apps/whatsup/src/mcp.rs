//! The MCP server on stdin/stdout: the core speaks the protocol, this wires it to the
//! profile, the clock and the desktop notifier.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{Value, json};
use whatsup_core::event::{Event, NotifiedKey};
use whatsup_core::mcp as core_mcp;
use whatsup_core::mcp::Backend;
use whatsup_core::time::{self, Offsets};
use whatsup_store::Store;

use crate::cli::DEFAULT_DAYS;
use crate::clock::{Clock, LocalZone};
use crate::notify::Notifier;
use crate::remind;
use crate::secrets::Secrets;
use crate::sync;

/// Everything the MCP tools need, tied to one profile.
pub struct Shell {
    store: Store,
    profile: PathBuf,
    clock: Clock,
    zone: LocalZone,
    notifier: Notifier,
    secrets: Secrets,
}

impl Shell {
    pub fn new(
        store: Store,
        profile: PathBuf,
        clock: Clock,
        zone: LocalZone,
        notifier: Notifier,
        secrets: Secrets,
    ) -> Shell {
        Shell {
            store,
            profile,
            clock,
            zone,
            notifier,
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
        let sync = self
            .store
            .sync_states()
            .map_err(|error| error.to_string())?;
        let events = self
            .store
            .all_events()
            .map_err(|error| error.to_string())?
            .len();
        Ok(json!({
            "accounts": accounts
                .iter()
                .map(|account| json!({"name": account.name, "kind": account.kind.as_str()}))
                .collect::<Vec<Value>>(),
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
            "events": events,
            "profile": self.profile.display().to_string(),
        }))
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

    fn pending(&mut self, lead: Option<i64>) -> std::result::Result<Vec<Event>, String> {
        let now = self.clock.now();
        remind::select(self.store.reader(), now, lead, &self.zone)
            .map_err(|error| error.to_string())
    }

    fn sync(&mut self) -> std::result::Result<Value, String> {
        let now = self.clock.now();
        let outcomes = sync::sync_all(
            &mut self.store,
            &self.secrets,
            now,
            sync::window(now, DEFAULT_DAYS),
        )
        .map_err(|error| error.to_string())?;
        Ok(sync::results_json(&outcomes))
    }

    fn notify(
        &mut self,
        title: &str,
        body: &str,
        keys: &[NotifiedKey],
    ) -> std::result::Result<Value, String> {
        self.notifier.run(title, body)?;
        let marked = self
            .store
            .mark_notified(keys, self.clock.now())
            .map_err(|error| error.to_string())?;
        Ok(json!({"notified": marked}))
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
