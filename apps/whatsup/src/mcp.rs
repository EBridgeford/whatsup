//! The MCP server on stdin/stdout: the core speaks the protocol, this wires it to the
//! profile's cache, its change feed, the clock and the network.

use std::io::{BufRead, Write};
use std::path::PathBuf;

use serde_json::{Value, json};
use whatsup_core::create::{CaldavCreate, Created, GoogleCreate};
use whatsup_core::event::{Calendar, Event, EventKey, NewEvent};
use whatsup_core::feed::ChangeType;
use whatsup_core::http;
use whatsup_core::mcp as core_mcp;
use whatsup_core::mcp::{Backend, ChangePage, Tier};
use whatsup_core::render;
use whatsup_core::time::{self, Offsets};
use whatsup_store::{Access, AccountKind, Store, load_accounts};

use crate::cli::DEFAULT_DAYS;
use crate::clients;
use crate::clock::{Clock, LocalZone};
use crate::net;
use crate::secrets::Secrets;
use crate::sync;

/// Everything the MCP tools need, tied to one profile.
pub struct Shell {
    store: Store,
    profile: PathBuf,
    clock: Clock,
    zone: LocalZone,
    secrets: Secrets,
    /// The client this server was launched for; only a grant for it lets writes through.
    client: Option<String>,
}

impl Shell {
    pub fn new(
        store: Store,
        profile: PathBuf,
        clock: Clock,
        zone: LocalZone,
        secrets: Secrets,
        client: Option<String>,
    ) -> Shell {
        Shell {
            store,
            profile,
            clock,
            zone,
            secrets,
            client,
        }
    }
}

impl Backend for Shell {
    fn now(&self) -> i64 {
        self.clock.now()
    }

    fn permit(&mut self, tier: Tier) -> std::result::Result<(), String> {
        match tier {
            Tier::Read => Ok(()),
            // Read afresh, so an allow or a revoke takes effect without a restart.
            Tier::Write => clients::permit(&self.profile, self.client.as_deref()),
        }
    }

    fn offsets(&self) -> &dyn Offsets {
        &self.zone
    }

    fn status(&mut self) -> std::result::Result<Value, String> {
        let accounts = load_accounts(&self.profile).map_err(|error| error.to_string())?;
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
        let accounts = load_accounts(&self.profile).map_err(|error| error.to_string())?;
        Ok(json!({
            "accounts": accounts
                .iter()
                .map(|account| json!({
                    "name": account.name,
                    "kind": account.kind.as_str(),
                    "url": account.url,
                    "username": account.username,
                    "rights": {"remote_writes": account.access == Access::Modify},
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
            &self.profile,
            now,
            sync::window(now, DEFAULT_DAYS),
            account,
        )
        .map_err(|error| error.to_string())?;
        Ok(sync::results_json(&outcomes))
    }

    fn create(&mut self, account: &str, new: &NewEvent) -> std::result::Result<Value, String> {
        // Every check below happens before a request is sent, in this order.
        let accounts = load_accounts(&self.profile).map_err(|error| error.to_string())?;
        let Some(found) = accounts.iter().find(|known| known.name == account) else {
            return Err(format!("There is no account named {account}."));
        };
        if found.access != Access::Modify {
            return Err(format!(
                "The account {account} is read-only: whatsup may not create events in it."
            ));
        }
        let calendars = self.store.calendars().map_err(|error| error.to_string())?;
        if !calendars
            .iter()
            .any(|(owner, calendar)| owner == account && calendar.id == new.calendar)
        {
            return Err(format!(
                "The account {account} has no calendar with id {} in the cache. Call list_calendars, after sync if it is new.",
                new.calendar
            ));
        }
        let now = self.clock.now();
        let created = match found.kind {
            AccountKind::Google => {
                // The base is checked again before the secret is read or a request built.
                let endpoints = sync::google_endpoints(&found.url)?;
                let access_token = sync::google_access_token(&self.secrets, found)?;
                let mut machine = GoogleCreate::new(endpoints, account, &access_token, new.clone());
                http::drive(&mut machine, &mut |request| net::send(request))
                    .map_err(|error| error.to_string())?
            }
            AccountKind::Caldav => {
                let password = self.secrets.password(&found.secret)?;
                let mut machine = CaldavCreate::new(
                    &found.url,
                    account,
                    &found.username,
                    &password,
                    new.clone(),
                    now,
                );
                http::drive(&mut machine, &mut |request| net::send(request))
                    .map_err(|error| error.to_string())?
            }
        };
        let (status, id, event) = match created {
            Created::Created(event) => (
                "created",
                event.key.id.clone(),
                Some(render::event_json(&event, &self.zone, true)),
            ),
            Created::Exists { id } => ("exists", id, None),
        };
        // The store is never written here: sync fetches the event like any other.
        let synced = sync::sync_all(
            &mut self.store,
            &self.secrets,
            &self.profile,
            now,
            sync::window(now, DEFAULT_DAYS),
            Some(account),
        );
        let sync_answer = match synced {
            Ok(outcomes) => sync::results_json(&outcomes),
            Err(error) => json!({"accounts": [], "error": error.to_string()}),
        };
        let mut answer = json!({
            "status": status,
            "account": account,
            "calendar": new.calendar,
            "id": id,
            "sync": sync_answer,
        });
        if let Some(event) = event
            && let Value::Object(fields) = &mut answer
        {
            fields.insert("event".to_owned(), event);
        }
        Ok(answer)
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
