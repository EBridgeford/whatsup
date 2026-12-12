//! Hand-written argument parsing: no clap, no derive, one [`USAGE`] string.
//!
//! [`parse`] is pure: it turns the arguments after the program name into an
//! [`Invocation`] (the global flags plus a [`Command`]) or one sentence saying what is
//! wrong. Every value it accepts has been checked before the shell touches the world.

use whatsup_core::time::{parse_rfc3339, parse_span};

/// The version `--version` prints.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How many days `sync` fetches when `--days` is absent.
pub const DEFAULT_DAYS: i64 = 30;

const MIN_DAYS: i64 = 1;
const MAX_DAYS: i64 = 366;

/// The CalDAV URL a Fastmail account gets when `--url` is absent.
pub const DEFAULT_FASTMAIL_URL: &str = "https://caldav.fastmail.com/";

/// Account names are at most this many characters.
const MAX_NAME: usize = 32;

/// The one hand-maintained help text.
pub const USAGE: &str = "\
whatsup <command> [options]

Calendar events from Google Calendar and Fastmail CalDAV into one local profile,
with desktop reminders and a Model Context Protocol server.

USAGE:
  whatsup [--profile PATH] [--now RFC3339] <command>

GLOBAL OPTIONS (before the command):
  --profile PATH        Profile directory; default ${XDG_DATA_HOME:-$HOME/.local/share}/whatsup
  --now RFC3339         Pretend the current instant is this RFC 3339 time

COMMANDS:
  account add google NAME --client-file FILE [--api-base URL]
        Sign in to Google with a downloaded desktop-app client JSON and store the account.
  account add fastmail NAME --user EMAIL [--url URL]
        Store a Fastmail CalDAV account; the app password is read from stdin, one line.
        The URL defaults to https://caldav.fastmail.com/
  account list
        Print one line per account: name=... kind=... username=... url=... (never secrets).
  account remove NAME
        Forget an account, its cached events and its stored secret.
  sync [--days N]
        Fetch every account into the cache over [now - 1 day, now + N days);
        N is 1 to 366 and defaults to 30.
  remind [--lead SPAN] [--no-sync] [--dry-run] [--notifier CMD]
        Announce events that are due on the desktop. SPAN is like 45m, 2h or 7d and
        defaults to 75m. CMD defaults to notify-send. --no-sync keeps the cache as it
        is; --dry-run prints what would be announced and marks nothing.
  mcp [--notifier CMD]
        Serve the Model Context Protocol on stdin and stdout.

  --help                Print this text.
  --version             Print the version.

Account names are 1 to 32 characters of a-z, 0-9 and -.
";

/// What the user asked for, after the global flags.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Command {
    Help,
    Version,
    AccountAddGoogle {
        name: String,
        client_file: String,
        api_base: Option<String>,
    },
    AccountAddFastmail {
        name: String,
        user: String,
        url: String,
    },
    AccountList,
    AccountRemove {
        name: String,
    },
    Sync {
        days: i64,
    },
    Remind {
        lead: Option<i64>,
        no_sync: bool,
        dry_run: bool,
        notifier: Option<String>,
    },
    Mcp {
        notifier: Option<String>,
    },
}

/// The global flags plus the command they apply to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub profile: Option<String>,
    pub now: Option<i64>,
    pub command: Command,
}

/// Reads the arguments after the program name. The global flags [`--profile`] and
/// [`--now`] must come first, then exactly one command.
pub fn parse(args: &[&str]) -> Result<Invocation, String> {
    let mut rest = args;
    let mut profile: Option<String> = None;
    let mut now: Option<i64> = None;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "--profile" => match tail {
                [value, tail @ ..] => {
                    if value.is_empty() {
                        return Err("--profile needs a directory".to_owned());
                    }
                    set_once("--profile", &mut profile, value)?;
                    rest = tail;
                }
                [] => return Err("--profile needs a directory".to_owned()),
            },
            "--now" => match tail {
                [value, tail @ ..] => {
                    let instant = parse_rfc3339(value).map_err(|error| format!("--now {error}"))?;
                    if now.is_some() {
                        return Err("--now given twice".to_owned());
                    }
                    now = Some(instant);
                    rest = tail;
                }
                [] => return Err("--now needs an RFC 3339 instant".to_owned()),
            },
            _ => break,
        }
    }
    Ok(Invocation {
        profile,
        now,
        command: command(rest)?,
    })
}

/// One account name, checked against the documented rule.
pub fn account_name(name: &str) -> Result<&str, String> {
    let length_ok = !name.is_empty() && name.len() <= MAX_NAME;
    let chars_ok = name
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if length_ok && chars_ok {
        Ok(name)
    } else {
        Err(format!(
            "account name {name:?} must be 1 to {MAX_NAME} characters of a-z, 0-9 and -"
        ))
    }
}

/// Stores `value` in `slot`, refusing a flag that was given twice.
fn set_once(flag: &str, slot: &mut Option<String>, value: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("{flag} given twice"));
    }
    *slot = Some(value.to_owned());
    Ok(())
}

/// One http or https URL, without a trailing slash (callers append paths to it).
fn http_url(flag: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim_end_matches('/');
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        Ok(trimmed.to_owned())
    } else {
        Err(format!(
            "{flag} must be an http or https URL, not {value:?}"
        ))
    }
}

/// The days of one sync window, checked against 1..=366.
fn days_value(value: &str) -> Result<i64, String> {
    let problem =
        || format!("--days must be a whole number from {MIN_DAYS} to {MAX_DAYS}, not {value:?}");
    let parsed: i64 = value.parse().map_err(|_error| problem())?;
    if (MIN_DAYS..=MAX_DAYS).contains(&parsed) {
        Ok(parsed)
    } else {
        Err(problem())
    }
}

/// Routes the arguments that follow the global flags.
fn command(args: &[&str]) -> Result<Command, String> {
    match args {
        [] => Err("missing a command; run `whatsup --help`".to_owned()),
        ["--help"] => Ok(Command::Help),
        ["--version"] => Ok(Command::Version),
        ["account", rest @ ..] => account_command(rest),
        ["sync", rest @ ..] => sync_command(rest),
        ["remind", rest @ ..] => remind_command(rest),
        ["mcp", rest @ ..] => mcp_command(rest),
        [other, ..] => Err(format!("unknown command {other:?}; run `whatsup --help`")),
    }
}

fn account_command(args: &[&str]) -> Result<Command, String> {
    match args {
        [] => Err("`account` needs a command: add, list or remove".to_owned()),
        ["add", "google", name, rest @ ..] => google_command(name, rest),
        ["add", "fastmail", name, rest @ ..] => fastmail_command(name, rest),
        ["add"] => Err("`account add` needs a kind: google or fastmail".to_owned()),
        ["add", other, ..] => Err(format!(
            "unknown account kind {other:?}; use google or fastmail"
        )),
        ["list"] => Ok(Command::AccountList),
        ["list", ..] => Err("`account list` takes no arguments".to_owned()),
        ["remove", name] => Ok(Command::AccountRemove {
            name: account_name(name)?.to_owned(),
        }),
        ["remove"] => Err("`account remove` needs an account name".to_owned()),
        ["remove", ..] => Err("`account remove` takes exactly one name".to_owned()),
        [other, ..] => Err(format!(
            "unknown account command {other:?}; use add, list or remove"
        )),
    }
}

fn google_command(name: &str, args: &[&str]) -> Result<Command, String> {
    let name = account_name(name)?.to_owned();
    let mut client_file: Option<String> = None;
    let mut api_base: Option<String> = None;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "--client-file" => match tail {
                [value, tail @ ..] => {
                    set_once("--client-file", &mut client_file, value)?;
                    rest = tail;
                }
                [] => return Err("--client-file needs a file path".to_owned()),
            },
            "--api-base" => match tail {
                [value, tail @ ..] => {
                    let url = http_url("--api-base", value)?;
                    if api_base.is_some() {
                        return Err("--api-base given twice".to_owned());
                    }
                    api_base = Some(url);
                    rest = tail;
                }
                [] => return Err("--api-base needs a URL".to_owned()),
            },
            other => {
                return Err(format!(
                    "unknown argument {other:?} for `account add google`"
                ));
            }
        }
    }
    let Some(client_file) = client_file else {
        return Err("`account add google` needs --client-file FILE".to_owned());
    };
    Ok(Command::AccountAddGoogle {
        name,
        client_file,
        api_base,
    })
}

fn fastmail_command(name: &str, args: &[&str]) -> Result<Command, String> {
    let name = account_name(name)?.to_owned();
    let mut user: Option<String> = None;
    let mut url: Option<String> = None;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "--user" => match tail {
                [value, tail @ ..] => {
                    if value.trim().is_empty() {
                        return Err("--user needs an email address".to_owned());
                    }
                    set_once("--user", &mut user, value)?;
                    rest = tail;
                }
                [] => return Err("--user needs an email address".to_owned()),
            },
            "--url" => match tail {
                [value, tail @ ..] => {
                    http_url("--url", value)?;
                    set_once("--url", &mut url, value)?;
                    rest = tail;
                }
                [] => return Err("--url needs a URL".to_owned()),
            },
            other => {
                return Err(format!(
                    "unknown argument {other:?} for `account add fastmail`"
                ));
            }
        }
    }
    let Some(user) = user else {
        return Err("`account add fastmail` needs --user EMAIL".to_owned());
    };
    Ok(Command::AccountAddFastmail {
        name,
        user,
        url: url.unwrap_or_else(|| DEFAULT_FASTMAIL_URL.to_owned()),
    })
}

fn sync_command(args: &[&str]) -> Result<Command, String> {
    let mut days = DEFAULT_DAYS;
    let mut rest = args;
    let mut seen = false;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "--days" => match tail {
                [value, tail @ ..] => {
                    if seen {
                        return Err("--days given twice".to_owned());
                    }
                    days = days_value(value)?;
                    seen = true;
                    rest = tail;
                }
                [] => return Err("--days needs a number of days".to_owned()),
            },
            other => return Err(format!("unknown argument {other:?} for `sync`")),
        }
    }
    Ok(Command::Sync { days })
}

fn remind_command(args: &[&str]) -> Result<Command, String> {
    let mut lead: Option<i64> = None;
    let mut no_sync = false;
    let mut dry_run = false;
    let mut notifier: Option<String> = None;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "--lead" => match tail {
                [value, tail @ ..] => {
                    if lead.is_some() {
                        return Err("--lead given twice".to_owned());
                    }
                    lead = Some(parse_span(value).map_err(|error| format!("--lead {error}"))?);
                    rest = tail;
                }
                [] => return Err("--lead needs a span such as 45m or 2h".to_owned()),
            },
            "--no-sync" => {
                no_sync = true;
                rest = tail;
            }
            "--dry-run" => {
                dry_run = true;
                rest = tail;
            }
            "--notifier" => match tail {
                [value, tail @ ..] => {
                    set_once("--notifier", &mut notifier, value)?;
                    rest = tail;
                }
                [] => return Err("--notifier needs a command".to_owned()),
            },
            other => return Err(format!("unknown argument {other:?} for `remind`")),
        }
    }
    Ok(Command::Remind {
        lead,
        no_sync,
        dry_run,
        notifier,
    })
}

fn mcp_command(args: &[&str]) -> Result<Command, String> {
    let mut notifier: Option<String> = None;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "--notifier" => match tail {
                [value, tail @ ..] => {
                    set_once("--notifier", &mut notifier, value)?;
                    rest = tail;
                }
                [] => return Err("--notifier needs a command".to_owned()),
            },
            other => return Err(format!("unknown argument {other:?} for `mcp`")),
        }
    }
    Ok(Command::Mcp { notifier })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;

    fn parsed(args: &[&str]) -> Invocation {
        parse(args).unwrap()
    }

    #[test]
    fn help_and_version_are_commands_of_their_own() {
        assert_eq!(parsed(&["--help"]).command, Command::Help);
        assert_eq!(parsed(&["--version"]).command, Command::Version);
        assert_eq!(
            parsed(&["--profile", "/tmp/p", "--help"])
                .profile
                .as_deref(),
            Some("/tmp/p")
        );
    }

    #[test]
    fn global_flags_come_first_and_parse_to_values() {
        let invocation = parsed(&[
            "--profile",
            "/tmp/profile",
            "--now",
            "2026-12-12T12:00:00Z",
            "sync",
        ]);
        assert_eq!(invocation.profile.as_deref(), Some("/tmp/profile"));
        assert_eq!(
            invocation.now,
            Some(whatsup_core::time::parse_rfc3339("2026-12-12T12:00:00Z").unwrap())
        );
        assert_eq!(invocation.command, Command::Sync { days: 30 });
        // Without globals.
        assert_eq!(parsed(&["sync"]).profile, None);
        // A global flag after the command is an error, not a silent extra.
        assert!(parse(&["sync", "--profile", "/tmp/p"]).is_err());
    }

    #[test]
    fn account_add_google_needs_the_client_file() {
        let invocation = parsed(&[
            "account",
            "add",
            "google",
            "work",
            "--client-file",
            "/tmp/client.json",
            "--api-base",
            "http://127.0.0.1:8080/base/",
        ]);
        assert_eq!(
            invocation.command,
            Command::AccountAddGoogle {
                name: "work".to_owned(),
                client_file: "/tmp/client.json".to_owned(),
                api_base: Some("http://127.0.0.1:8080/base".to_owned()),
            }
        );
        assert_eq!(
            parsed(&[
                "account",
                "add",
                "google",
                "work",
                "--client-file",
                "c.json"
            ])
            .command,
            Command::AccountAddGoogle {
                name: "work".to_owned(),
                client_file: "c.json".to_owned(),
                api_base: None,
            }
        );
        for bad in [
            vec!["account", "add", "google", "work"],
            vec!["account", "add", "google", "work", "--client-file"],
            vec![
                "account",
                "add",
                "google",
                "work",
                "--client-file",
                "a",
                "--api-base",
            ],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn account_add_fastmail_defaults_the_url() {
        assert_eq!(
            parsed(&[
                "account",
                "add",
                "fastmail",
                "personal",
                "--user",
                "kittens@example.com"
            ])
            .command,
            Command::AccountAddFastmail {
                name: "personal".to_owned(),
                user: "kittens@example.com".to_owned(),
                url: DEFAULT_FASTMAIL_URL.to_owned(),
            }
        );
        assert_eq!(
            parsed(&[
                "account",
                "add",
                "fastmail",
                "personal",
                "--user",
                "kittens@example.com",
                "--url",
                "http://127.0.0.1:9/",
            ])
            .command,
            Command::AccountAddFastmail {
                name: "personal".to_owned(),
                user: "kittens@example.com".to_owned(),
                url: "http://127.0.0.1:9/".to_owned(),
            }
        );
        for bad in [
            vec!["account", "add", "fastmail", "personal"],
            vec!["account", "add", "fastmail", "personal", "--user", "  "],
            vec!["account", "add", "fastmail", "personal", "--user"],
            vec![
                "account",
                "add",
                "fastmail",
                "personal",
                "--user",
                "a@example.com",
                "--url",
                "ftp://example.com",
            ],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn account_list_and_remove_are_plain() {
        assert_eq!(parsed(&["account", "list"]).command, Command::AccountList);
        assert_eq!(
            parsed(&["account", "remove", "personal"]).command,
            Command::AccountRemove {
                name: "personal".to_owned()
            }
        );
        for bad in [
            vec!["account"],
            vec!["account", "list", "extra"],
            vec!["account", "remove"],
            vec!["account", "add"],
            vec!["account", "add", "icloud", "x"],
            vec!["account", "frobnicate"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sync_days_are_checked() {
        assert_eq!(
            parsed(&["sync", "--days", "7"]).command,
            Command::Sync { days: 7 }
        );
        assert_eq!(
            parsed(&["sync", "--days", "366"]).command,
            Command::Sync { days: 366 }
        );
        assert_eq!(
            parsed(&["sync", "--days", "1"]).command,
            Command::Sync { days: 1 }
        );
        for bad in ["0", "367", "-3", "abc", "2.5", ""] {
            assert!(parse(&["sync", "--days", bad]).is_err(), "{bad:?}");
        }
        assert!(parse(&["sync", "--days"]).is_err());
        assert!(parse(&["sync", "--weeks", "2"]).is_err());
        assert!(parse(&["sync", "--days", "2", "--days", "3"]).is_err());
    }

    #[test]
    fn remind_collects_all_its_flags() {
        assert_eq!(
            parsed(&["remind"]).command,
            Command::Remind {
                lead: None,
                no_sync: false,
                dry_run: false,
                notifier: None,
            }
        );
        assert_eq!(
            parsed(&[
                "remind",
                "--lead",
                "45m",
                "--no-sync",
                "--dry-run",
                "--notifier",
                "/bin/true",
            ])
            .command,
            Command::Remind {
                lead: Some(45 * 60),
                no_sync: true,
                dry_run: true,
                notifier: Some("/bin/true".to_owned()),
            }
        );
        for bad in [
            vec!["remind", "--lead"],
            vec!["remind", "--lead", "0m"],
            vec!["remind", "--lead", "soon"],
            vec!["remind", "--notifier"],
            vec!["remind", "--no-sync=yes"],
            vec!["remind", "--notifier", "a", "--notifier", "b"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mcp_takes_an_optional_notifier() {
        assert_eq!(parsed(&["mcp"]).command, Command::Mcp { notifier: None });
        assert_eq!(
            parsed(&["mcp", "--notifier", "/bin/true"]).command,
            Command::Mcp {
                notifier: Some("/bin/true".to_owned())
            }
        );
        assert!(parse(&["mcp", "--notifier"]).is_err());
        assert!(parse(&["mcp", "extra"]).is_err());
    }

    #[test]
    fn missing_unknown_and_malformed_arguments_are_sentences() {
        assert_eq!(
            parse(&[]).unwrap_err(),
            "missing a command; run `whatsup --help`"
        );
        assert!(parse(&["calendar"]).unwrap_err().contains("calendar"));
        assert!(parse(&["--profile"]).unwrap_err().contains("--profile"));
        assert!(parse(&["--now", "tomorrow", "sync"]).is_err());
        assert!(parse(&["--now"]).is_err());
        assert!(
            parse(&[
                "--now",
                "2026-12-12T12:00:00Z",
                "--now",
                "2026-12-12T12:00:00Z"
            ])
            .is_err()
        );
        // No error message leaks a panic marker.
        for bad in [vec!["sync", "--days", "999"], vec!["--nope"]] {
            let message = parse(&bad).unwrap_err();
            assert!(!message.is_empty());
            assert!(!message.contains("panicked"), "{message}");
        }
    }

    #[test]
    fn account_names_follow_the_documented_rule() {
        assert_eq!(account_name("personal"), Ok("personal"));
        assert_eq!(account_name("a"), Ok("a"));
        assert_eq!(account_name("work-2026"), Ok("work-2026"));
        let longest = "a".repeat(32);
        assert_eq!(account_name(&longest), Ok(longest.as_str()));
        for bad in [
            "",
            "Personal",
            "work_1",
            "work 1",
            "work.1",
            "work/1",
            "é",
            "-with a space",
            &"a".repeat(33),
        ] {
            assert!(account_name(bad).is_err(), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn usage_documents_every_command_and_global_flag() {
        for needle in [
            "whatsup [--profile PATH] [--now RFC3339] <command>",
            "--profile PATH",
            "--now RFC3339",
            "account add google NAME --client-file FILE [--api-base URL]",
            "account add fastmail NAME --user EMAIL [--url URL]",
            "account list",
            "account remove NAME",
            "sync [--days N]",
            "remind [--lead SPAN] [--no-sync] [--dry-run] [--notifier CMD]",
            "mcp [--notifier CMD]",
            "--help",
            "--version",
        ] {
            assert!(USAGE.contains(needle), "USAGE is missing {needle:?}");
        }
        assert!(USAGE.ends_with('\n'));
    }
}
