//! Argument parsing: one hand-written USAGE string and a pure `parse`.
//!
//! Grammar: `whatsupctl [--profile PATH] [--now RFC3339] COMMAND [OPTIONS]`.
//! The global options come first; every command then accepts `--json`. Parsing
//! reads no environment and no clock, so it is unit-tested directly.

use std::path::PathBuf;

use whatsup_core::feed::ChangeType;
use whatsup_core::time;

/// The name this binary uses in error messages.
pub const NAME: &str = "whatsupctl";

/// The one hand-maintained usage text, printed on `help`, `--help` and on every
/// usage error.
pub const USAGE: &str = "\
usage: whatsupctl [--profile PATH] [--now RFC3339] COMMAND [OPTIONS]

Read the local whatsup calendar cache and the profile's accounts file. This
program never writes and never uses the network.

Commands (each accepts --json for one JSON document on stdout):
  upcoming [--after T] [--hours N] [--limit N]
      events whose start time is after T and no later than now + N hours, soonest
      first, cancelled ones left out; T defaults to one second before now and N to
      24. Pass next_after (printed on stderr when the page was cut) back as --after
      to continue: consecutive calls cover consecutive, non-overlapping ranges of
      start times
  list [--from T] [--to T] [--account A] [--calendar C] [--include-cancelled]
      events overlapping [from, to); T is RFC3339 or YYYY-MM-DD meaning local
      midnight; defaults to now .. now + 7 days
  search TEXT [--from T] [--to T] [--include-cancelled]
      events whose title, location or description contains TEXT, ignoring case;
      defaults to now - 30 days .. now + 366 days
  show ACCOUNT CALENDAR ID
      one event with its description, one \"key: value\" line per field
  changes [--after CURSOR] [--limit N] [--type T]... [--account A]
      the durable change feed, oldest first: seq, local time, type, account,
      calendar, id, local start and title or message, one tab separated line each.
      The position to continue from follows on stderr as cursor=<cursor>
      has_more=<bool>; pass it back as --after. A cursor from a recreated profile
      is refused
  calendars
      one \"account<TAB>id<TAB>name\" line per calendar
  accounts
      one \"name<TAB>kind<TAB>access=read-only|modify\" line per account, from the
      profile's accounts file; no database is needed
  status
      account<TAB>last sync<TAB>ok<TAB>message<TAB>event count<TAB>access=..., per
      account, from the accounts file and the cache; needs a synced profile
  help | --help
      this text
  --version
      the version

Options:
  --profile PATH   profile directory, default ${XDG_DATA_HOME:-$HOME/.local/share}/whatsup
  --now RFC3339    pretend that now is this instant (what-if queries)
  --json           one JSON document on stdout instead of text
  --from, --to T   an RFC3339 instant, or YYYY-MM-DD meaning local midnight
  --after T        upcoming: an RFC3339 instant; changes: a cursor from earlier
  --hours N        how far ahead of now the upcoming window ends, 1..=744 (24)
  --limit N        upcoming 1..=500 (100), changes 1..=100 (20)
  --type T         a change type to keep, repeatable: event.added, event.changed,
                   event.removed, account.trouble, account.recovered,
                   account.removed
  --account A      only this account; --calendar C only this calendar id

Text output is tab separated and carries no control characters. Absent fields are
empty. Cancelled events are left out of upcoming and of list and search unless
--include-cancelled is given.
";

/// The most events one `upcoming` page returns.
const MAX_UPCOMING_LIMIT: usize = 500;
/// The page size `upcoming` uses when `--limit` is absent.
const DEFAULT_UPCOMING_LIMIT: usize = 100;
/// The most changes one `changes` page returns.
const MAX_CHANGES_LIMIT: usize = 100;
/// The page size `changes` uses when `--limit` is absent.
const DEFAULT_CHANGES_LIMIT: usize = 20;
/// The most hours an `upcoming` window may cover: 31 days.
const MAX_HOURS: i64 = 744;
/// The `upcoming` window length when `--hours` is absent.
const DEFAULT_HOURS: i64 = 24;

/// The global options that precede the command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Globals {
    /// `--profile`: the profile directory, when given.
    pub profile: Option<PathBuf>,
    /// `--now`: the instant to pretend is now, in epoch seconds.
    pub now: Option<i64>,
}

/// One command line, fully parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    /// Start-paged events: `(after, until]` by start instant.
    Upcoming {
        globals: Globals,
        after: Option<String>,
        hours: i64,
        limit: usize,
        json: bool,
    },
    /// Events overlapping a window, optionally narrowed to one account and calendar.
    List {
        globals: Globals,
        from: Option<String>,
        to: Option<String>,
        account: Option<String>,
        calendar: Option<String>,
        json: bool,
        include_cancelled: bool,
    },
    /// Events overlapping a window whose text matches.
    Search {
        globals: Globals,
        text: String,
        from: Option<String>,
        to: Option<String>,
        json: bool,
        include_cancelled: bool,
    },
    /// One event by identity, with its description.
    Show {
        globals: Globals,
        account: String,
        calendar: String,
        id: String,
        json: bool,
    },
    /// The durable change feed after a cursor.
    Changes {
        globals: Globals,
        after: Option<String>,
        limit: usize,
        types: Vec<ChangeType>,
        account: Option<String>,
        json: bool,
    },
    /// Every known calendar.
    Calendars { globals: Globals, json: bool },
    /// Every configured account.
    Accounts { globals: Globals, json: bool },
    /// The last sync of every account.
    Status { globals: Globals, json: bool },
    /// The usage text.
    Help,
    /// The version line.
    Version,
}

/// Parse one command line. The error is a sentence for `whatsupctl: <sentence>`.
pub fn parse(args: &[&str]) -> Result<Command, String> {
    let mut profile: Option<PathBuf> = None;
    let mut now: Option<i64> = None;
    let mut at = 0;
    while let Some(&arg) = args.get(at) {
        match arg {
            "--profile" => {
                let value = args
                    .get(at + 1)
                    .copied()
                    .ok_or("--profile needs a directory")?;
                if value.is_empty() {
                    return Err("--profile needs a directory".to_owned());
                }
                profile = Some(PathBuf::from(value));
                at += 2;
            }
            "--now" => {
                let value = args
                    .get(at + 1)
                    .copied()
                    .ok_or("--now needs an RFC 3339 instant")?;
                now = Some(time::parse_rfc3339(value).map_err(|error| error.to_string())?);
                at += 2;
            }
            _ => break,
        }
    }
    let globals = Globals { profile, now };
    let rest = args.get(at..).unwrap_or_default();
    match rest {
        [] => Err("no command given".to_owned()),
        ["help"] | ["--help"] => Ok(Command::Help),
        ["--version"] => Ok(Command::Version),
        ["help" | "--help" | "--version", ..] => Err("help takes no arguments".to_owned()),
        ["upcoming", tail @ ..] => upcoming(globals, tail),
        ["list", tail @ ..] => list(globals, tail),
        ["search", tail @ ..] => search(globals, tail),
        ["show", tail @ ..] => show(globals, tail),
        ["changes", tail @ ..] => changes(globals, tail),
        ["calendars", tail @ ..] => calendars(globals, tail),
        ["accounts", tail @ ..] => accounts(globals, tail),
        ["status", tail @ ..] => status(globals, tail),
        [flag, ..] if flag.starts_with('-') => Err(format!("unknown flag {flag}")),
        [command, ..] => Err(format!("unknown command {command}")),
    }
}

/// `upcoming`: `[--after T] [--hours N] [--limit N] [--json]`.
fn upcoming(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let mut after = None;
    let mut hours = DEFAULT_HOURS;
    let mut limit = DEFAULT_UPCOMING_LIMIT;
    let mut json = false;
    let mut at = 0;
    while let Some(&arg) = tail.get(at) {
        match arg {
            "--json" => {
                json = true;
                at += 1;
            }
            "--after" => {
                after = Some(value(tail, &mut at, "--after")?);
            }
            "--hours" => {
                let given = value(tail, &mut at, "--hours")?;
                hours = parse_hours(&given)?;
            }
            "--limit" => {
                let given = value(tail, &mut at, "--limit")?;
                limit = parse_limit(&given, MAX_UPCOMING_LIMIT)?;
            }
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    Ok(Command::Upcoming {
        globals,
        after,
        hours,
        limit,
        json,
    })
}

/// `list`: `[--from T] [--to T] [--account A] [--calendar C] [--json]
/// [--include-cancelled]`.
fn list(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let mut from = None;
    let mut to = None;
    let mut account = None;
    let mut calendar = None;
    let mut json = false;
    let mut include_cancelled = false;
    let mut at = 0;
    while let Some(&arg) = tail.get(at) {
        match arg {
            "--json" => {
                json = true;
                at += 1;
            }
            "--include-cancelled" => {
                include_cancelled = true;
                at += 1;
            }
            "--from" => from = Some(value(tail, &mut at, "--from")?),
            "--to" => to = Some(value(tail, &mut at, "--to")?),
            "--account" => account = Some(value(tail, &mut at, "--account")?),
            "--calendar" => calendar = Some(value(tail, &mut at, "--calendar")?),
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    Ok(Command::List {
        globals,
        from,
        to,
        account,
        calendar,
        json,
        include_cancelled,
    })
}

/// `search TEXT`: the text, then `[--from T] [--to T] [--json] [--include-cancelled]`.
fn search(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let (text, rest) = tail
        .split_first()
        .ok_or("search needs a text to look for")?;
    if text.is_empty() {
        return Err("search needs a text to look for".to_owned());
    }
    if text.starts_with('-') {
        return Err(format!("search needs a text before any flag, got {text:?}"));
    }
    let range = range_flags(rest)?;
    Ok(Command::Search {
        globals,
        text: (*text).to_owned(),
        from: range.from,
        to: range.to,
        json: range.json,
        include_cancelled: range.include_cancelled,
    })
}

/// `show ACCOUNT CALENDAR ID [--json]`.
fn show(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let mut names = Vec::new();
    let mut json = false;
    for arg in tail {
        match *arg {
            "--json" => json = true,
            other if other.starts_with('-') => {
                return Err(format!("unexpected argument {other}"));
            }
            other => names.push(other),
        }
    }
    let [account, calendar, id] = names.as_slice() else {
        return Err("show needs ACCOUNT CALENDAR ID".to_owned());
    };
    if account.is_empty() || calendar.is_empty() || id.is_empty() {
        return Err("show needs ACCOUNT CALENDAR ID".to_owned());
    }
    Ok(Command::Show {
        globals,
        account: (*account).to_owned(),
        calendar: (*calendar).to_owned(),
        id: (*id).to_owned(),
        json,
    })
}

/// `changes`: `[--after CURSOR] [--limit N] [--type T]... [--account A] [--json]`.
fn changes(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let mut after = None;
    let mut limit = DEFAULT_CHANGES_LIMIT;
    let mut types = Vec::new();
    let mut account = None;
    let mut json = false;
    let mut at = 0;
    while let Some(&arg) = tail.get(at) {
        match arg {
            "--json" => {
                json = true;
                at += 1;
            }
            "--after" => after = Some(value(tail, &mut at, "--after")?),
            "--limit" => {
                let given = value(tail, &mut at, "--limit")?;
                limit = parse_limit(&given, MAX_CHANGES_LIMIT)?;
            }
            "--type" => {
                let given = value(tail, &mut at, "--type")?;
                types.push(parse_type(&given)?);
            }
            "--account" => account = Some(value(tail, &mut at, "--account")?),
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    Ok(Command::Changes {
        globals,
        after,
        limit,
        types,
        account,
        json,
    })
}

/// `calendars [--json]`.
fn calendars(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let json = json_flag(tail)?;
    Ok(Command::Calendars { globals, json })
}

/// `accounts [--json]`.
fn accounts(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let json = json_flag(tail)?;
    Ok(Command::Accounts { globals, json })
}

/// `status [--json]`.
fn status(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let json = json_flag(tail)?;
    Ok(Command::Status { globals, json })
}

/// The window and output flags `list` and `search` share.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Range {
    from: Option<String>,
    to: Option<String>,
    json: bool,
    include_cancelled: bool,
}

/// The flags `search` takes after its text.
fn range_flags(tail: &[&str]) -> Result<Range, String> {
    let mut range = Range::default();
    let mut at = 0;
    while let Some(&arg) = tail.get(at) {
        match arg {
            "--json" => {
                range.json = true;
                at += 1;
            }
            "--include-cancelled" => {
                range.include_cancelled = true;
                at += 1;
            }
            "--from" => {
                range.from = Some(value(tail, &mut at, "--from")?);
            }
            "--to" => {
                range.to = Some(value(tail, &mut at, "--to")?);
            }
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    Ok(range)
}

/// The only flag `calendars`, `accounts` and `status` take.
fn json_flag(tail: &[&str]) -> Result<bool, String> {
    let mut json = false;
    for arg in tail {
        match *arg {
            "--json" => json = true,
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    Ok(json)
}

/// The value of a flag at `at + 1`, advancing `at` past the pair.
fn value(tail: &[&str], at: &mut usize, flag: &str) -> Result<String, String> {
    let value = tail
        .get(*at + 1)
        .copied()
        .ok_or_else(|| format!("{flag} needs a value"))?;
    if value.is_empty() {
        return Err(format!("{flag} needs a value"));
    }
    *at += 2;
    Ok(value.to_owned())
}

/// A whole number of hours from 1 to 744 (31 days).
fn parse_hours(value: &str) -> Result<i64, String> {
    let hours: i64 = value.parse().map_err(|_| {
        format!("--hours must be a whole number from 1 to {MAX_HOURS}, got {value:?}")
    })?;
    if !(1..=MAX_HOURS).contains(&hours) {
        return Err(format!(
            "--hours must be from 1 to {MAX_HOURS}, got {hours}"
        ));
    }
    Ok(hours)
}

/// A page size from 1 to `max`.
fn parse_limit(value: &str, max: usize) -> Result<usize, String> {
    let limit: usize = value
        .parse()
        .map_err(|_| format!("--limit must be a whole number from 1 to {max}, got {value:?}"))?;
    if !(1..=max).contains(&limit) {
        return Err(format!("--limit must be from 1 to {max}, got {limit}"));
    }
    Ok(limit)
}

/// One of the six change type names, or a usage error listing them.
fn parse_type(value: &str) -> Result<ChangeType, String> {
    ChangeType::parse(value).ok_or_else(|| {
        let names: Vec<&str> = ChangeType::ALL.iter().map(|kind| kind.as_str()).collect();
        format!(
            "--type must name one of {}, not {value:?}",
            names.join(", ")
        )
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn globals() -> Globals {
        Globals {
            profile: None,
            now: None,
        }
    }

    fn instant(text: &str) -> i64 {
        time::parse_rfc3339(text).unwrap()
    }

    #[test]
    fn help_and_version() {
        assert_eq!(parse(&["help"]), Ok(Command::Help));
        assert_eq!(parse(&["--help"]), Ok(Command::Help));
        assert_eq!(parse(&["--version"]), Ok(Command::Version));
        assert_eq!(
            parse(&["help", "extra"]),
            Err("help takes no arguments".to_owned())
        );
    }

    #[test]
    fn upcoming_defaults() {
        assert_eq!(
            parse(&["upcoming"]),
            Ok(Command::Upcoming {
                globals: globals(),
                after: None,
                hours: 24,
                limit: 100,
                json: false,
            })
        );
    }

    #[test]
    fn global_flags_come_first_and_carry_values() {
        let parsed = parse(&[
            "--profile",
            "/tmp/p",
            "--now",
            "2026-12-15T20:00:00Z",
            "upcoming",
            "--after",
            "2026-12-15T20:15:00Z",
            "--hours",
            "6",
            "--limit",
            "2",
            "--json",
        ]);
        assert_eq!(
            parsed,
            Ok(Command::Upcoming {
                globals: Globals {
                    profile: Some(PathBuf::from("/tmp/p")),
                    now: Some(instant("2026-12-15T20:00:00Z")),
                },
                after: Some("2026-12-15T20:15:00Z".to_owned()),
                hours: 6,
                limit: 2,
                json: true,
            })
        );
    }

    #[test]
    fn list_takes_dates_filters_and_output_flags() {
        assert_eq!(
            parse(&[
                "list",
                "--from",
                "2026-12-01",
                "--to",
                "2026-12-08",
                "--account",
                "me@example.com",
                "--calendar",
                "primary",
                "--json"
            ]),
            Ok(Command::List {
                globals: globals(),
                from: Some("2026-12-01".to_owned()),
                to: Some("2026-12-08".to_owned()),
                account: Some("me@example.com".to_owned()),
                calendar: Some("primary".to_owned()),
                json: true,
                include_cancelled: false,
            })
        );
        assert_eq!(
            parse(&["list", "--include-cancelled"]),
            Ok(Command::List {
                globals: globals(),
                from: None,
                to: None,
                account: None,
                calendar: None,
                json: false,
                include_cancelled: true,
            })
        );
    }

    #[test]
    fn search_takes_text_then_a_window() {
        assert_eq!(
            parse(&[
                "search",
                "Team sync",
                "--from",
                "2026-01-01T00:00:00Z",
                "--to",
                "2026-02-01"
            ]),
            Ok(Command::Search {
                globals: globals(),
                text: "Team sync".to_owned(),
                from: Some("2026-01-01T00:00:00Z".to_owned()),
                to: Some("2026-02-01".to_owned()),
                json: false,
                include_cancelled: false,
            })
        );
        assert_eq!(
            parse(&["--profile", "p", "search", "100%"]),
            Ok(Command::Search {
                globals: Globals {
                    profile: Some(PathBuf::from("p")),
                    now: None,
                },
                text: "100%".to_owned(),
                from: None,
                to: None,
                json: false,
                include_cancelled: false,
            })
        );
    }

    #[test]
    fn show_takes_three_names() {
        let expected = Ok(Command::Show {
            globals: globals(),
            account: "me@example.com".to_owned(),
            calendar: "primary".to_owned(),
            id: "e1".to_owned(),
            json: true,
        });
        assert_eq!(
            parse(&["show", "me@example.com", "primary", "e1", "--json"]),
            expected
        );
        assert_eq!(
            parse(&["show", "--json", "me@example.com", "primary", "e1"]),
            expected
        );
    }

    #[test]
    fn changes_defaults_and_every_option() {
        assert_eq!(
            parse(&["changes"]),
            Ok(Command::Changes {
                globals: globals(),
                after: None,
                limit: 20,
                types: Vec::new(),
                account: None,
                json: false,
            })
        );
        assert_eq!(
            parse(&[
                "changes",
                "--after",
                "0123456789abcdef-7",
                "--limit",
                "100",
                "--type",
                "event.added",
                "--type",
                "account.removed",
                "--account",
                "me@example.com",
                "--json",
            ]),
            Ok(Command::Changes {
                globals: globals(),
                after: Some("0123456789abcdef-7".to_owned()),
                limit: 100,
                types: vec![ChangeType::EventAdded, ChangeType::AccountRemoved],
                account: Some("me@example.com".to_owned()),
                json: true,
            })
        );
    }

    #[test]
    fn calendars_accounts_and_status_take_only_json() {
        assert_eq!(
            parse(&["calendars", "--json"]),
            Ok(Command::Calendars {
                globals: globals(),
                json: true,
            })
        );
        assert_eq!(
            parse(&["accounts"]),
            Ok(Command::Accounts {
                globals: globals(),
                json: false,
            })
        );
        assert_eq!(
            parse(&["status", "--json"]),
            Ok(Command::Status {
                globals: globals(),
                json: true,
            })
        );
    }

    #[test]
    fn nothing_to_do_is_an_error() {
        assert_eq!(parse(&[]), Err("no command given".to_owned()));
        assert_eq!(
            parse(&["--profile", "p"]),
            Err("no command given".to_owned())
        );
    }

    #[test]
    fn unknown_commands_and_flags_are_errors() {
        assert_eq!(
            parse(&["frobnicate"]),
            Err("unknown command frobnicate".to_owned())
        );
        assert_eq!(
            parse(&["--verbose"]),
            Err("unknown flag --verbose".to_owned())
        );
        assert_eq!(
            parse(&["accounts", "me"]),
            Err("unexpected argument me".to_owned())
        );
    }

    #[test]
    fn global_flags_need_values() {
        assert_eq!(
            parse(&["--profile"]),
            Err("--profile needs a directory".to_owned())
        );
        assert_eq!(
            parse(&["--profile", ""]),
            Err("--profile needs a directory".to_owned())
        );
        assert_eq!(
            parse(&["--now"]),
            Err("--now needs an RFC 3339 instant".to_owned())
        );
        assert_eq!(
            parse(&["--now", "yesterday", "status"]),
            Err("invalid time: not an RFC 3339 instant: \"yesterday\"".to_owned())
        );
    }

    #[test]
    fn hours_must_be_in_range() {
        for bad in ["0", "745", "abc", "-3", "1.5"] {
            let parsed = parse(&["upcoming", "--hours", bad]);
            assert!(parsed.is_err(), "{bad:?} should be rejected");
        }
        assert!(parse(&["upcoming", "--hours"]).is_err());
        assert!(parse(&["upcoming", "--hours", "744"]).is_ok());
    }

    #[test]
    fn limits_are_checked_per_command() {
        assert_eq!(
            parse(&["upcoming", "--limit", "0"]),
            Err("--limit must be from 1 to 500, got 0".to_owned())
        );
        assert_eq!(
            parse(&["upcoming", "--limit", "501"]),
            Err("--limit must be from 1 to 500, got 501".to_owned())
        );
        assert_eq!(
            parse(&["upcoming", "--limit", "x"]),
            Err("--limit must be a whole number from 1 to 500, got \"x\"".to_owned())
        );
        assert_eq!(
            parse(&["changes", "--limit", "101"]),
            Err("--limit must be from 1 to 100, got 101".to_owned())
        );
        assert!(parse(&["upcoming", "--limit"]).is_err());
        assert!(parse(&["changes", "--limit", "1"]).is_ok());
    }

    #[test]
    fn change_types_must_be_one_of_the_six() {
        let six = "event.added, event.changed, event.removed, account.trouble, \
                   account.recovered, account.removed";
        assert_eq!(
            parse(&["changes", "--type", "event.moved"]),
            Err(format!(
                "--type must name one of {six}, not \"event.moved\""
            ))
        );
        assert_eq!(
            parse(&["changes", "--type"]),
            Err("--type needs a value".to_owned())
        );
    }

    #[test]
    fn windows_need_values() {
        assert_eq!(
            parse(&["list", "--from"]),
            Err("--from needs a value".to_owned())
        );
        assert_eq!(
            parse(&["list", "--to", ""]),
            Err("--to needs a value".to_owned())
        );
        assert_eq!(
            parse(&["list", "--account"]),
            Err("--account needs a value".to_owned())
        );
        assert_eq!(
            parse(&["list", "--calendar", ""]),
            Err("--calendar needs a value".to_owned())
        );
        assert_eq!(
            parse(&["upcoming", "--after"]),
            Err("--after needs a value".to_owned())
        );
    }

    #[test]
    fn search_requires_text_before_flags() {
        assert_eq!(
            parse(&["search"]),
            Err("search needs a text to look for".to_owned())
        );
        assert_eq!(
            parse(&["search", ""]),
            Err("search needs a text to look for".to_owned())
        );
        assert_eq!(
            parse(&["search", "--json"]),
            Err("search needs a text before any flag, got \"--json\"".to_owned())
        );
    }

    #[test]
    fn show_requires_three_names() {
        assert_eq!(
            parse(&["show"]),
            Err("show needs ACCOUNT CALENDAR ID".to_owned())
        );
        assert_eq!(
            parse(&["show", "a", "b"]),
            Err("show needs ACCOUNT CALENDAR ID".to_owned())
        );
        assert_eq!(
            parse(&["show", "a", "", "c"]),
            Err("show needs ACCOUNT CALENDAR ID".to_owned())
        );
        assert_eq!(
            parse(&["show", "a", "b", "c", "--all"]),
            Err("unexpected argument --all".to_owned())
        );
    }
}
