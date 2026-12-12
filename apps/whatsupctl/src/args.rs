//! Argument parsing: one hand-written USAGE string and a pure `parse`.
//!
//! Grammar: `whatsupctl [--profile PATH] [--now RFC3339] COMMAND [OPTIONS]`.
//! The global options come first; every command then accepts `--json`. Parsing
//! reads no environment and no clock, so it is unit-tested directly.

use std::path::PathBuf;

use whatsup_core::time;

/// The name this binary uses in error messages.
pub const NAME: &str = "whatsupctl";

/// The one hand-maintained usage text, printed on `help`, `--help` and on every
/// usage error.
pub const USAGE: &str = "\
usage: whatsupctl [--profile PATH] [--now RFC3339] COMMAND [OPTIONS]

Read the local whatsup calendar cache. This program never writes and never uses
the network.

Commands (each accepts --json for one JSON document on stdout):
  upcoming [--hours N] [--include-cancelled]
      events overlapping [now, now + N hours); N defaults to 24 (1..=744)
  list [--from T] [--to T] [--include-cancelled]
      events overlapping [from, to); T is RFC3339 or YYYY-MM-DD meaning local
      midnight; defaults to now .. now + 7 days
  search TEXT [--from T] [--to T] [--include-cancelled]
      events whose title, location or description contains TEXT, ignoring case;
      defaults to now - 30 days .. now + 366 days
  show ACCOUNT CALENDAR ID
      one event with its description, one \"key: value\" line per field
  pending [--lead SPAN]
      events due for a reminder now and not yet warned about; marks nothing
  accounts
      one \"name<TAB>kind\" line per account
  status
      account<TAB>last sync<TAB>ok<TAB>message<TAB>event count, per account
  help | --help
      this text
  --version
      the version

Options:
  --profile PATH   profile directory, default ${XDG_DATA_HOME:-$HOME/.local/share}/whatsup
  --now RFC3339    pretend that now is this instant (what-if queries)
  --json           one JSON document on stdout instead of text

Text output is tab separated. Cancelled events are left out of upcoming, list and
search unless --include-cancelled is given.
";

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
    Upcoming {
        globals: Globals,
        hours: i64,
        json: bool,
        include_cancelled: bool,
    },
    List {
        globals: Globals,
        from: Option<String>,
        to: Option<String>,
        json: bool,
        include_cancelled: bool,
    },
    Search {
        globals: Globals,
        text: String,
        from: Option<String>,
        to: Option<String>,
        json: bool,
        include_cancelled: bool,
    },
    Show {
        globals: Globals,
        account: String,
        calendar: String,
        id: String,
        json: bool,
    },
    Pending {
        globals: Globals,
        lead: Option<i64>,
        json: bool,
    },
    Accounts {
        globals: Globals,
        json: bool,
    },
    Status {
        globals: Globals,
        json: bool,
    },
    Help,
    Version,
}

/// The window and output flags `list` and `search` share.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Range {
    from: Option<String>,
    to: Option<String>,
    json: bool,
    include_cancelled: bool,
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
        ["pending", tail @ ..] => pending(globals, tail),
        ["accounts", tail @ ..] => accounts(globals, tail),
        ["status", tail @ ..] => status(globals, tail),
        [flag, ..] if flag.starts_with('-') => Err(format!("unknown flag {flag}")),
        [command, ..] => Err(format!("unknown command {command}")),
    }
}

/// `upcoming`: `[--hours N] [--json] [--include-cancelled]`.
fn upcoming(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let mut hours = 24;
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
            "--hours" => {
                let value = tail
                    .get(at + 1)
                    .copied()
                    .ok_or("--hours needs a number of hours")?;
                hours = parse_hours(value)?;
                at += 2;
            }
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    Ok(Command::Upcoming {
        globals,
        hours,
        json,
        include_cancelled,
    })
}

/// `list`: `[--from T] [--to T] [--json] [--include-cancelled]`.
fn list(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let range = range_flags(tail)?;
    Ok(Command::List {
        globals,
        from: range.from,
        to: range.to,
        json: range.json,
        include_cancelled: range.include_cancelled,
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

/// `pending [--lead SPAN] [--json]`.
fn pending(globals: Globals, tail: &[&str]) -> Result<Command, String> {
    let mut lead = None;
    let mut json = false;
    let mut at = 0;
    while let Some(&arg) = tail.get(at) {
        match arg {
            "--json" => {
                json = true;
                at += 1;
            }
            "--lead" => {
                let value = tail
                    .get(at + 1)
                    .copied()
                    .ok_or("--lead needs a span like 45m or 2h")?;
                lead = Some(time::parse_span(value).map_err(|error| error.0)?);
                at += 2;
            }
            other => return Err(format!("unexpected argument {other}")),
        }
    }
    Ok(Command::Pending {
        globals,
        lead,
        json,
    })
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

/// The flags `list` and `search` share.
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

/// The only flag `accounts` and `status` take.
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
    let hours: i64 = value
        .parse()
        .map_err(|_| format!("--hours must be a whole number from 1 to 744, got {value:?}"))?;
    if !(1..=744).contains(&hours) {
        return Err(format!("--hours must be from 1 to 744, got {hours}"));
    }
    Ok(hours)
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
                hours: 24,
                json: false,
                include_cancelled: false,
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
            "--hours",
            "6",
            "--json",
            "--include-cancelled",
        ]);
        assert_eq!(
            parsed,
            Ok(Command::Upcoming {
                globals: Globals {
                    profile: Some(PathBuf::from("/tmp/p")),
                    now: Some(instant("2026-12-15T20:00:00Z")),
                },
                hours: 6,
                json: true,
                include_cancelled: true,
            })
        );
    }

    #[test]
    fn list_takes_dates_and_output_flags() {
        assert_eq!(
            parse(&[
                "list",
                "--from",
                "2026-12-01",
                "--to",
                "2026-12-08",
                "--json"
            ]),
            Ok(Command::List {
                globals: globals(),
                from: Some("2026-12-01".to_owned()),
                to: Some("2026-12-08".to_owned()),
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
    fn pending_takes_an_optional_lead() {
        assert_eq!(
            parse(&["pending"]),
            Ok(Command::Pending {
                globals: globals(),
                lead: None,
                json: false,
            })
        );
        assert_eq!(
            parse(&["pending", "--lead", "2h", "--json"]),
            Ok(Command::Pending {
                globals: globals(),
                lead: Some(7_200),
                json: true,
            })
        );
    }

    #[test]
    fn accounts_and_status_take_only_json() {
        assert_eq!(
            parse(&["accounts", "--json"]),
            Ok(Command::Accounts {
                globals: globals(),
                json: true,
            })
        );
        assert_eq!(
            parse(&["status"]),
            Ok(Command::Status {
                globals: globals(),
                json: false,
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
            parse(&["list", "--limit", "3"]),
            Err("unexpected argument --limit".to_owned())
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
    fn windows_need_values_and_valid_spans() {
        assert_eq!(
            parse(&["list", "--from"]),
            Err("--from needs a value".to_owned())
        );
        assert_eq!(
            parse(&["list", "--to", ""]),
            Err("--to needs a value".to_owned())
        );
        assert_eq!(
            parse(&["pending", "--lead"]),
            Err("--lead needs a span like 45m or 2h".to_owned())
        );
        assert_eq!(
            parse(&["pending", "--lead", "0m"]),
            Err("invalid span \"0m\" (try 45s, 90m, 2h or 7d)".to_owned())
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
