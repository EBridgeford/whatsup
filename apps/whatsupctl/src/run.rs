//! Query execution: the imperative shell around [`whatsup_store::Reader`].
//!
//! Which events a window holds, which start after a cursor and how an event or a
//! change is rendered are decisions of `whatsup_core`; this module only opens the
//! profile, reads the clock and prints.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use whatsup_core::event::{Event, EventKey, Status};
use whatsup_core::feed::FeedRow;
use whatsup_core::render;
use whatsup_core::time::{self, Offsets};
use whatsup_core::upcoming;
use whatsup_store::{Access, Account, Reader, SyncState, load_accounts};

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
/// Two days either side of an `upcoming` range, so an all-day event whose local
/// midnight sits far from its floating date is still read from the cache.
const UPCOMING_PAD: i64 = 2 * 86_400;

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
            println!(
                "{NAME} {} rev={} schema={}",
                env!("CARGO_PKG_VERSION"),
                option_env!("WHATSUP_REV").unwrap_or("unknown"),
                whatsup_store::SCHEMA,
            );
            Ok(())
        }
        Command::Upcoming {
            globals,
            after,
            hours,
            limit,
            json,
        } => {
            let shell = Shell::open(&globals)?;
            let after = match after.as_deref() {
                Some(text) => time::parse_rfc3339(text)?,
                None => shell.now.saturating_sub(1),
            };
            let until = shell.now.saturating_add(hours.saturating_mul(3_600));
            if after >= until {
                return Err(format!(
                    "--after must be before the end of the window, which is now plus {hours} hours ({})",
                    time::format_rfc3339_utc(until)
                )
                .into());
            }
            let events = shell.reader.events_between(
                after.saturating_sub(UPCOMING_PAD),
                until.saturating_add(UPCOMING_PAD),
                None,
            )?;
            let page = upcoming::starting(&events, after, until, limit, &shell.clock);
            if json {
                let documents: Vec<Value> = page
                    .events
                    .iter()
                    .map(|event| render::event_json(event, &shell.clock, false))
                    .collect();
                println!(
                    "{}",
                    json!({
                        "events": documents,
                        "after": time::format_rfc3339_utc(after),
                        "until": time::format_rfc3339_utc(until),
                        "next_after": time::format_rfc3339_utc(page.next_after),
                        "truncated": page.truncated,
                    })
                );
            } else {
                for event in &page.events {
                    println!("{}", safe_line(&render::event_line(event, &shell.clock)));
                }
                if page.truncated {
                    eprintln!("next_after={}", time::format_rfc3339_utc(page.next_after));
                }
            }
            Ok(())
        }
        Command::List {
            globals,
            from,
            to,
            account,
            calendar,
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
            shell.print_events(
                &events,
                account.as_deref(),
                calendar.as_deref(),
                include_cancelled,
                json,
            );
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
            shell.print_events(&events, None, None, include_cancelled, json);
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
        Command::Changes {
            globals,
            after,
            limit,
            types,
            account,
            json,
        } => {
            let shell = Shell::open(&globals)?;
            let page =
                shell
                    .reader
                    .changes(after.as_deref(), limit, &types, account.as_deref())??;
            if json {
                let documents: Vec<Value> = page
                    .rows
                    .iter()
                    .map(|row| render::change_json(row, &page.feed, &shell.clock))
                    .collect();
                println!(
                    "{}",
                    json!({
                        "changes": documents,
                        "cursor": page.cursor,
                        "has_more": page.has_more,
                    })
                );
            } else {
                for row in &page.rows {
                    println!("{}", change_line(row, &shell.clock));
                }
                eprintln!("cursor={} has_more={}", page.cursor, page.has_more);
            }
            Ok(())
        }
        Command::Calendars { globals, json } => {
            let shell = Shell::open(&globals)?;
            let calendars = shell.reader.calendars()?;
            if json {
                let documents: Vec<Value> = calendars
                    .iter()
                    .map(|(account, calendar)| {
                        json!({
                            "account": account,
                            "id": calendar.id,
                            "name": calendar.name,
                        })
                    })
                    .collect();
                println!("{}", json!({ "calendars": documents }));
            } else {
                for (account, calendar) in &calendars {
                    println!(
                        "{}\t{}\t{}",
                        plain(account),
                        plain(&calendar.id),
                        plain(&calendar.name)
                    );
                }
            }
            Ok(())
        }
        Command::Accounts { globals, json } => {
            // The accounts file stands alone: no database, and therefore no sync, is
            // needed to list who the profile holds.
            let profile = profile_path(globals.profile.as_deref())?;
            let accounts = load_accounts(&profile)?;
            print_accounts(&accounts, json);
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
    profile: PathBuf,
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
        Ok(Self {
            profile,
            reader,
            clock,
            now,
        })
    }

    /// Events as tab-separated lines or one `{"events": [...]}` document.
    ///
    /// `account` and `calendar` narrow the set when they are given; cancelled events
    /// stay out unless `include_cancelled` is set.
    fn print_events(
        &self,
        events: &[Event],
        account: Option<&str>,
        calendar: Option<&str>,
        include_cancelled: bool,
        json: bool,
    ) {
        let visible: Vec<&Event> = events
            .iter()
            .filter(|event| account.is_none_or(|wanted| wanted == event.key.account))
            .filter(|event| calendar.is_none_or(|wanted| wanted == event.key.calendar))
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

/// One feed row as the tab separated text line of `changes`.
///
/// `seq`, local recording time, type, account, calendar, id, local start and either
/// the event's title or the change's message. A change without an event leaves those
/// four fields empty.
fn change_line(row: &FeedRow, offsets: &dyn Offsets) -> String {
    let change = &row.change;
    let (calendar, id, start, text) = match &change.event {
        Some(event) => (
            event.key.calendar.clone(),
            event.key.id.clone(),
            start_local(event, offsets),
            title_text(event),
        ),
        None => (
            String::new(),
            String::new(),
            String::new(),
            change.message.clone(),
        ),
    };
    [
        row.seq.to_string(),
        time::format_local(row.at, offsets),
        change.kind.as_str().to_owned(),
        change.account.clone(),
        calendar,
        id,
        start,
        text,
    ]
    .iter()
    .map(|field| plain(field))
    .collect::<Vec<String>>()
    .join("\t")
}

/// The local start of `event`: `YYYY-MM-DD HH:MM`, or the floating date of an all-day
/// event.
fn start_local(event: &Event, offsets: &dyn Offsets) -> String {
    if event.all_day {
        time::format_date(event.start)
    } else {
        time::format_local(event.start, offsets)
    }
}

/// The event's title, with `(no title)` standing in for an empty one.
fn title_text(event: &Event) -> String {
    if event.title.is_empty() {
        "(no title)".to_owned()
    } else {
        event.title.clone()
    }
}

/// Every account as tab-separated lines or one `{"accounts": [...]}` document.
///
/// The accounts come from the profile's accounts file, never from the database, and the
/// secret reference is not printed in either form.
fn print_accounts(accounts: &[Account], json: bool) {
    if json {
        let documents: Vec<Value> = accounts
            .iter()
            .map(|account| {
                json!({
                    "name": account.name,
                    "kind": account.kind.as_str(),
                    "url": account.url,
                    "username": account.username,
                    "rights": rights(account),
                })
            })
            .collect();
        println!("{}", json!({ "accounts": documents }));
    } else {
        for account in accounts {
            println!(
                "{}\t{}\taccess={}",
                plain(&account.name),
                account.kind.as_str(),
                account.access.as_str()
            );
        }
    }
}

/// What the account's access lets this build do upstream.
fn rights(account: &Account) -> Value {
    json!({ "remote_writes": account.access == Access::Modify })
}

/// `status`: last sync, outcome, message and recorded event count per account, plus
/// the database's feed id in the JSON form.
///
/// It reads the accounts file like every other command but still needs a database: a
/// profile that was never synced has no sync state to report, so it is the store's
/// `Missing` sentence rather than an invented empty answer.
fn status(shell: &Shell, json: bool) -> Result<()> {
    let accounts = load_accounts(&shell.profile)?;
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
                    "rights": rights(account),
                }),
                None => json!({
                    "account": account.name,
                    "at": Value::Null,
                    "ok": Value::Null,
                    "message": "",
                    "events": 0,
                    "rights": rights(account),
                }),
            })
            .collect();
        println!(
            "{}",
            json!({
                "accounts": documents,
                "feed": shell.reader.feed()?,
                "now": time::format_rfc3339_utc(shell.now),
            })
        );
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
                    "{}\t{}\t{}\t{}\t{}\taccess={}",
                    plain(&account.name),
                    time::format_local(state.at, &shell.clock),
                    if state.ok { "ok" } else { "failed" },
                    plain(message),
                    state.events,
                    account.access.as_str(),
                );
            }
            None => println!(
                "{}\t-\tnever\t-\t0\taccess={}",
                plain(&account.name),
                account.access.as_str()
            ),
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

/// Text safe for a terminal: every control character (C0, DEL and C1) and every
/// bidirectional format character is dropped, except the tab column separator.
/// `render::event_line` already flattens tabs and newlines in the fields; this also
/// removes escapes and the rest.
fn safe_line(line: &str) -> String {
    line.chars()
        .filter(|c| *c == '\t' || !(c.is_control() || is_directional_format(*c)))
        .collect()
}

/// Text safe for a terminal with no separators to protect.
fn plain(text: &str) -> String {
    text.chars()
        .filter(|c| !(c.is_control() || is_directional_format(*c)))
        .collect()
}

/// Whether `c` is a Unicode bidirectional or line/paragraph format character
/// that can reorder what a terminal shows, from an event written by someone else.
fn is_directional_format(c: char) -> bool {
    matches!(
        c,
        '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}'
    )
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
    fn c1_controls_and_bidi_overrides_are_stripped() {
        // U+009B is the 8-bit CSI, which a terminal reads as the start of an escape;
        // U+202E and U+2066 reorder the line that follows.
        assert_eq!(plain("a\u{9b}31mb"), "a31mb");
        assert_eq!(safe_line("a\u{9b}31mb"), "a31mb");
        assert_eq!(plain("a\u{202e}b"), "ab");
        assert_eq!(safe_line("a\u{202e}b"), "ab");
        assert_eq!(plain("a\u{2066}b"), "ab");
        assert_eq!(safe_line("a\u{2066}b"), "ab");
    }

    #[test]
    fn safe_line_keeps_the_tab_separator_and_plain_drops_it() {
        assert_eq!(safe_line("a\tb"), "a\tb");
        assert_eq!(plain("a\tb"), "ab");
    }

    #[test]
    fn ordinary_text_is_unchanged() {
        assert_eq!(plain("Café ✨ 日本"), "Café ✨ 日本");
        assert_eq!(safe_line("Café ✨ 日本"), "Café ✨ 日本");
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
