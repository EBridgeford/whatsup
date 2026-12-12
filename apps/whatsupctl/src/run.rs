//! Query execution: the imperative shell around [`whatsup_store::Reader`].
//!
//! Which events a window holds, which are due for a reminder and how an event is
//! rendered are decisions of `whatsup_core`; this module only opens the profile,
//! reads the clock and prints.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use whatsup_core::event::{Event, EventKey, Status};
use whatsup_core::remind::{self, RemindPolicy};
use whatsup_core::render;
use whatsup_core::time::{self, Offsets};
use whatsup_store::{Reader, SyncState};

use crate::args::{Command, Globals, NAME, USAGE};
use crate::clock::LocalTime;

/// The result type of the shell: one boxed error, printed as one line.
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

/// How long the default `list` window is, in seconds.
const LIST_SPAN: i64 = 7 * 86_400;
/// How far before `now` the default `search` window starts, in seconds.
const SEARCH_BACK: i64 = 30 * 86_400;
/// How far after `now` the default `search` window ends, in seconds.
const SEARCH_FORWARD: i64 = 366 * 86_400;

/// The keys `show` prints, in the order it prints them.
const SHOW_FIELDS: [&str; 16] = [
    "account",
    "calendar",
    "id",
    "uid",
    "title",
    "location",
    "start",
    "end",
    "start_local",
    "end_local",
    "all_day",
    "status",
    "response",
    "busy",
    "url",
    "description",
];

/// Run one parsed command.
pub fn run(command: Command) -> Result<()> {
    match command {
        Command::Help => {
            print!("{USAGE}");
            Ok(())
        }
        Command::Version => {
            println!("{NAME} {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Command::Upcoming {
            globals,
            hours,
            json,
            include_cancelled,
        } => {
            let shell = Shell::open(&globals)?;
            let to = shell.now.saturating_add(hours.saturating_mul(3_600));
            let events = shell.reader.events_between(shell.now, to, None)?;
            shell.print_events(&events, include_cancelled, json);
            Ok(())
        }
        Command::List {
            globals,
            from,
            to,
            json,
            include_cancelled,
        } => {
            let shell = Shell::open(&globals)?;
            let start = match from.as_deref() {
                Some(text) => instant(text, &shell.clock)?,
                None => shell.now,
            };
            let end = match to.as_deref() {
                Some(text) => instant(text, &shell.clock)?,
                None => shell.now.saturating_add(LIST_SPAN),
            };
            let events = shell.reader.events_between(start, end, None)?;
            shell.print_events(&events, include_cancelled, json);
            Ok(())
        }
        Command::Search {
            globals,
            text,
            from,
            to,
            json,
            include_cancelled,
        } => {
            let shell = Shell::open(&globals)?;
            let start = match from.as_deref() {
                Some(text) => instant(text, &shell.clock)?,
                None => shell.now.saturating_sub(SEARCH_BACK),
            };
            let end = match to.as_deref() {
                Some(text) => instant(text, &shell.clock)?,
                None => shell.now.saturating_add(SEARCH_FORWARD),
            };
            let events = shell.reader.events_between(start, end, Some(&text))?;
            shell.print_events(&events, include_cancelled, json);
            Ok(())
        }
        Command::Show {
            globals,
            account,
            calendar,
            id,
            json,
        } => {
            let shell = Shell::open(&globals)?;
            let key = EventKey {
                account: account.clone(),
                calendar: calendar.clone(),
                id: id.clone(),
            };
            let Some(event) = shell.reader.event(&key)? else {
                return Err(format!("no event {account} {calendar} {id}").into());
            };
            if json {
                let document = json!({ "event": render::event_json(&event, &shell.clock, true) });
                println!("{document}");
            } else {
                for (name, value) in fields(&event, &shell.clock) {
                    println!("{name}: {}", plain(&value));
                }
            }
            Ok(())
        }
        Command::Pending {
            globals,
            lead,
            json,
        } => {
            let shell = Shell::open(&globals)?;
            let default = RemindPolicy::default();
            let policy = RemindPolicy {
                lead: lead.unwrap_or(default.lead),
                ..default
            };
            let events = shell.reader.all_events()?;
            let notified = shell.reader.notified()?;
            let due = remind::due(&events, &notified, shell.now, &policy, &shell.clock);
            shell.print_events(&due, false, json);
            Ok(())
        }
        Command::Accounts { globals, json } => {
            let shell = Shell::open(&globals)?;
            let accounts = shell.reader.accounts()?;
            if json {
                let documents: Vec<Value> = accounts
                    .iter()
                    .map(|account| {
                        json!({
                            "name": account.name,
                            "kind": account.kind.as_str(),
                            "url": account.url,
                            "username": account.username,
                        })
                    })
                    .collect();
                println!("{}", json!({ "accounts": documents }));
            } else {
                for account in &accounts {
                    println!("{}\t{}", plain(&account.name), account.kind.as_str());
                }
            }
            Ok(())
        }
        Command::Status { globals, json } => {
            let shell = Shell::open(&globals)?;
            status(&shell, json)
        }
    }
}

/// One open profile and the clock the command should use.
struct Shell {
    reader: Reader,
    clock: LocalTime,
    now: i64,
}

impl Shell {
    /// Open the profile read-only and resolve `now` (`--now` wins over the clock).
    fn open(globals: &Globals) -> Result<Self> {
        let profile = profile_path(globals.profile.as_deref())?;
        let reader = Reader::open(&profile)?;
        let clock = LocalTime::system();
        let now = globals.now.unwrap_or_else(|| clock.now());
        Ok(Self { reader, clock, now })
    }

    /// Events as tab-separated lines or one `{"events": [...]}` document.
    fn print_events(&self, events: &[Event], include_cancelled: bool, json: bool) {
        let visible: Vec<&Event> = events
            .iter()
            .filter(|event| include_cancelled || event.status != Status::Cancelled)
            .collect();
        if json {
            let documents: Vec<Value> = visible
                .iter()
                .map(|event| render::event_json(event, &self.clock, false))
                .collect();
            println!("{}", json!({ "events": documents }));
        } else {
            for event in visible {
                println!("{}", safe_line(&render::event_line(event, &self.clock)));
            }
        }
    }
}

/// `status`: last sync, outcome, message and recorded event count per account.
fn status(shell: &Shell, json: bool) -> Result<()> {
    let accounts = shell.reader.accounts()?;
    let states = shell.reader.sync_states()?;
    let by_account: BTreeMap<&str, &SyncState> = states
        .iter()
        .map(|state| (state.account.as_str(), state))
        .collect();
    if json {
        let documents: Vec<Value> = accounts
            .iter()
            .map(|account| match by_account.get(account.name.as_str()) {
                Some(state) => json!({
                    "account": account.name,
                    "at": time::format_rfc3339_utc(state.at),
                    "ok": state.ok,
                    "message": state.message,
                    "events": state.events,
                }),
                None => json!({
                    "account": account.name,
                    "at": Value::Null,
                    "ok": Value::Null,
                    "message": "",
                    "events": 0,
                }),
            })
            .collect();
        let now = time::format_rfc3339_utc(shell.now);
        println!("{}", json!({ "accounts": documents, "now": now }));
        return Ok(());
    }
    for account in &accounts {
        match by_account.get(account.name.as_str()) {
            Some(state) => {
                let message = if state.message.is_empty() {
                    "-"
                } else {
                    state.message.as_str()
                };
                println!(
                    "{}\t{}\t{}\t{}\t{}",
                    plain(&account.name),
                    time::format_local(state.at, &shell.clock),
                    if state.ok { "ok" } else { "failed" },
                    plain(message),
                    state.events,
                );
            }
            None => println!("{}\t-\tnever\t-\t0", plain(&account.name)),
        }
    }
    Ok(())
}

/// The `show` document as ordered `(key, value)` pairs.
fn fields(event: &Event, offsets: &dyn Offsets) -> Vec<(&'static str, String)> {
    let document = render::event_json(event, offsets, true);
    SHOW_FIELDS
        .iter()
        .map(|name| {
            let value = match document.get(name) {
                Some(Value::String(text)) => text.clone(),
                Some(other) => other.to_string(),
                None => String::new(),
            };
            (*name, value)
        })
        .collect()
}

/// A `--from`/`--to` value: an RFC 3339 instant, or `YYYY-MM-DD` as local midnight.
fn instant(text: &str, offsets: &dyn Offsets) -> Result<i64> {
    if text.len() == 10 {
        let date = time::parse_date(text)?;
        return Ok(time::local_midnight(date, offsets));
    }
    Ok(time::parse_rfc3339(text)?)
}

/// The profile directory: `--profile`, else `${XDG_DATA_HOME:-$HOME/.local/share}/whatsup`.
fn profile_path(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_owned());
    }
    default_profile(std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"))
        .ok_or_else(|| "neither XDG_DATA_HOME nor HOME is set; pass --profile".into())
}

/// The pure part of [`profile_path`].
fn default_profile(xdg_data_home: Option<OsString>, home: Option<OsString>) -> Option<PathBuf> {
    if let Some(base) = xdg_data_home.filter(|value| !value.is_empty()) {
        return Some(PathBuf::from(base).join("whatsup"));
    }
    let home = home.filter(|value| !value.is_empty())?;
    Some(
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("whatsup"),
    )
}

/// Text safe for a terminal: every ASCII control character except the tab column
/// separator is dropped. `render::event_line` already flattens tabs and newlines in
/// the fields; this also removes escapes and the rest.
fn safe_line(line: &str) -> String {
    line.chars()
        .filter(|c| *c == '\t' || !c.is_ascii_control())
        .collect()
}

/// Text safe for a terminal with no separators to protect.
fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_ascii_control()).collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    #[test]
    fn xdg_data_home_wins_over_home() {
        assert_eq!(
            default_profile(Some(OsString::from("/x")), Some(OsString::from("/h"))),
            Some(PathBuf::from("/x/whatsup"))
        );
    }

    #[test]
    fn home_is_the_fallback() {
        assert_eq!(
            default_profile(None, Some(OsString::from("/h"))),
            Some(PathBuf::from("/h/.local/share/whatsup"))
        );
        assert_eq!(
            default_profile(Some(OsString::new()), Some(OsString::from("/h"))),
            Some(PathBuf::from("/h/.local/share/whatsup"))
        );
    }

    #[test]
    fn no_home_at_all_is_none() {
        assert_eq!(default_profile(None, None), None);
        assert_eq!(
            default_profile(Some(OsString::new()), Some(OsString::new())),
            None
        );
    }

    #[test]
    fn control_characters_are_stripped() {
        assert_eq!(plain("a\tb\nc\u{1b}[31m"), "abc[31m");
        assert_eq!(safe_line("a\tb\nc\u{1b}[31m"), "a\tbc[31m");
    }

    #[test]
    fn dates_are_local_midnight_and_instants_as_given() {
        use whatsup_core::time::FixedOffset;
        let utc = FixedOffset(0);
        let east = FixedOffset(2 * 3_600);
        assert_eq!(instant("2026-12-24", &utc).unwrap(), 1_798_070_400);
        assert_eq!(instant("2026-12-24", &east).unwrap(), 1_798_070_400 - 7_200);
        assert_eq!(
            instant("2026-12-15T20:00:00Z", &east).unwrap(),
            1_797_364_800
        );
        assert!(instant("2026-12-24T25:00:00Z", &utc).is_err());
        assert!(instant("24/12/2026", &utc).is_err());
    }
}
