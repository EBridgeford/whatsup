//! Hand-written argument parsing: no clap, no derive, one [`USAGE`] string.
//!
//! [`parse`] is pure: it turns the arguments after the program name into an
//! [`Invocation`] (the global flags plus a [`Command`]) or one sentence saying what is
//! wrong. Every value it accepts has been checked before the shell touches the world.

use whatsup_core::time::parse_rfc3339;

/// The version `--version` prints.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// How many days `sync` fetches when `--days` is absent.
pub const DEFAULT_DAYS: i64 = 30;

const MIN_DAYS: i64 = 1;
const MAX_DAYS: i64 = 366;

/// Account names are at most this many characters.
const MAX_NAME: usize = 32;

/// The one hand-maintained help text.
pub const USAGE: &str = "\
whatsup <command> [options]

Calendar events from upstream accounts (kinds: google, caldav) into one local profile,
exposed through a Model Context Protocol server.

USAGE:
  whatsup [--profile PATH] [--now RFC3339] <command>

GLOBAL OPTIONS (before the command):
  --profile PATH        Profile directory; default ${XDG_DATA_HOME:-$HOME/.local/share}/whatsup
  --now RFC3339         Pretend the current instant is this RFC 3339 time

COMMANDS:
  account add google NAME --client-file FILE [--api-base URL]
        Sign in to Google with a downloaded desktop-app client JSON and store the account.
  account add caldav NAME --url URL --user USER
        Store a CalDAV account. --url is the server's CalDAV root and is required; there is
        no default. The password is read from stdin, one line.
  account list
        Print one line per account: name=... kind=... username=... url=... (never secrets).
  account remove NAME
        Forget an account, its cached events and its stored secret.
  sync [--days N] [--account NAME]
        Fetch every account, or only NAME, into the cache over [now - 1 day, now + N days);
        N is 1 to 366 and defaults to 30.
  mcp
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
    AccountAddCaldav {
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
        account: Option<String>,
    },
    Mcp,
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
        ["mcp", rest @ ..] => mcp_command(rest),
        [other, ..] => Err(format!("unknown command {other:?}; run `whatsup --help`")),
    }
}

fn account_command(args: &[&str]) -> Result<Command, String> {
    match args {
        [] => Err("`account` needs a command: add, list or remove".to_owned()),
        ["add", "google", name, rest @ ..] => google_command(name, rest),
        ["add", "caldav", name, rest @ ..] => caldav_command(name, rest),
        ["add"] => Err("`account add` needs a kind: google or caldav".to_owned()),
        ["add", other, ..] => Err(format!(
            "unknown account kind {other:?}; use google or caldav"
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

fn caldav_command(name: &str, args: &[&str]) -> Result<Command, String> {
    let name = account_name(name)?.to_owned();
    let mut user: Option<String> = None;
    let mut url: Option<String> = None;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "--user" => match tail {
                [value, tail @ ..] => {
                    if value.trim().is_empty() {
                        return Err("--user needs a user name".to_owned());
                    }
                    set_once("--user", &mut user, value)?;
                    rest = tail;
                }
                [] => return Err("--user needs a user name".to_owned()),
            },
            "--url" => match tail {
                [value, tail @ ..] => {
                    let checked = http_url("--url", value)?;
                    set_once("--url", &mut url, &checked)?;
                    rest = tail;
                }
                [] => return Err("--url needs a URL".to_owned()),
            },
            other => {
                return Err(format!(
                    "unknown argument {other:?} for `account add caldav`"
                ));
            }
        }
    }
    let Some(user) = user else {
        return Err("`account add caldav` needs --user USER".to_owned());
    };
    let Some(url) = url else {
        return Err(
            "`account add caldav` needs --url URL: there is no default CalDAV URL".to_owned(),
        );
    };
    Ok(Command::AccountAddCaldav { name, user, url })
}

fn sync_command(args: &[&str]) -> Result<Command, String> {
    let mut days = DEFAULT_DAYS;
    let mut account: Option<String> = None;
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
            "--account" => match tail {
                [value, tail @ ..] => {
                    let name = account_name(value)?.to_owned();
                    if account.is_some() {
                        return Err("--account given twice".to_owned());
                    }
                    account = Some(name);
                    rest = tail;
                }
                [] => return Err("--account needs an account name".to_owned()),
            },
            other => return Err(format!("unknown argument {other:?} for `sync`")),
        }
    }
    Ok(Command::Sync { days, account })
}

fn mcp_command(args: &[&str]) -> Result<Command, String> {
    match args {
        [] => Ok(Command::Mcp),
        [other, ..] => Err(format!("unknown argument {other:?} for `mcp`")),
    }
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
        assert!(parse(&["--help", "extra"]).is_err());
        assert!(parse(&["--version", "extra"]).is_err());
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
        assert_eq!(
            invocation.command,
            Command::Sync {
                days: 30,
                account: None
            }
        );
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
            vec![
                "account",
                "add",
                "google",
                "work",
                "--client-file",
                "a",
                "--api-base",
                "ftp://example.com",
            ],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn account_add_caldav_requires_the_url() {
        assert_eq!(
            parsed(&[
                "account",
                "add",
                "caldav",
                "home",
                "--url",
                "http://127.0.0.1:9/dav/",
                "--user",
                "kittens@example.com",
            ])
            .command,
            Command::AccountAddCaldav {
                name: "home".to_owned(),
                user: "kittens@example.com".to_owned(),
                url: "http://127.0.0.1:9/dav".to_owned(),
            }
        );
        // Without --url there is no default: it is a usage error.
        for bad in [
            vec![
                "account",
                "add",
                "caldav",
                "home",
                "--user",
                "kittens@example.com",
            ],
            vec![
                "account",
                "add",
                "caldav",
                "home",
                "--url",
                "https://dav.example.com/",
            ],
            vec![
                "account",
                "add",
                "caldav",
                "home",
                "--url",
                "https://dav.example.com/",
                "--user",
                "  ",
            ],
            vec![
                "account",
                "add",
                "caldav",
                "home",
                "--url",
                "https://dav.example.com/",
                "--user",
                "a",
                "--url",
                "https://dav.example.com/",
            ],
            vec![
                "account",
                "add",
                "caldav",
                "home",
                "--user",
                "a",
                "--url",
                "ftp://example.com",
            ],
            vec!["account", "add", "caldav", "home", "--url"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
        let no_url = parse(&[
            "account",
            "add",
            "caldav",
            "home",
            "--user",
            "kittens@example.com",
        ])
        .unwrap_err();
        assert!(no_url.contains("--url"), "{no_url}");
    }

    #[test]
    fn account_kinds_are_the_backend_types_only() {
        // A kind outside the backend types is refused, and the refusal names them.
        let error = parse(&["account", "add", "icloud", "home", "--user", "a"]).unwrap_err();
        assert!(error.contains("unknown account kind"), "{error}");
        assert!(error.contains("google or caldav"), "{error}");
        for bad in [vec!["account", "add"], vec!["account", "add", "google"]] {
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
            vec!["account", "remove", "a", "b"],
            vec!["account", "frobnicate"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn sync_days_and_account_are_checked() {
        assert_eq!(
            parsed(&["sync", "--days", "7"]).command,
            Command::Sync {
                days: 7,
                account: None
            }
        );
        assert_eq!(
            parsed(&["sync", "--days", "366"]).command,
            Command::Sync {
                days: 366,
                account: None
            }
        );
        assert_eq!(
            parsed(&["sync", "--account", "work"]).command,
            Command::Sync {
                days: 30,
                account: Some("work".to_owned())
            }
        );
        assert_eq!(
            parsed(&["sync", "--days", "2", "--account", "work"]).command,
            Command::Sync {
                days: 2,
                account: Some("work".to_owned())
            }
        );
        for bad in ["0", "367", "-3", "abc", "2.5", ""] {
            assert!(parse(&["sync", "--days", bad]).is_err(), "{bad:?}");
        }
        for bad in [
            vec!["sync", "--days"],
            vec!["sync", "--weeks", "2"],
            vec!["sync", "--days", "2", "--days", "3"],
            vec!["sync", "--account"],
            vec!["sync", "--account", "Work"],
            vec!["sync", "--account", "a", "--account", "b"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mcp_takes_no_arguments() {
        assert_eq!(parsed(&["mcp"]).command, Command::Mcp);
        assert!(parse(&["mcp", "extra"]).is_err());
        assert!(parse(&["mcp", "--notifier", "/bin/true"]).is_err());
    }

    #[test]
    fn missing_unknown_and_malformed_arguments_are_sentences() {
        assert_eq!(
            parse(&[]).unwrap_err(),
            "missing a command; run `whatsup --help`"
        );
        assert!(parse(&["calendar"]).unwrap_err().contains("calendar"));
        // The retired command is not one this build knows.
        assert!(parse(&["remind"]).is_err());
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
    fn usage_documents_every_command_by_kind_and_global_flag() {
        for needle in [
            "whatsup [--profile PATH] [--now RFC3339] <command>",
            "Calendar events from upstream accounts (kinds: google, caldav) into one local profile,",
            "--profile PATH",
            "--now RFC3339",
            "account add google NAME --client-file FILE [--api-base URL]",
            "account add caldav NAME --url URL --user USER",
            "account list",
            "account remove NAME",
            "sync [--days N] [--account NAME]",
            "mcp",
            "--help",
            "--version",
        ] {
            assert!(USAGE.contains(needle), "USAGE is missing {needle:?}");
        }
        assert!(USAGE.ends_with('\n'));
        // The retired commands and the retired flag are gone from every surface.
        for gone in ["remind", "notifier", "notif", "pending"] {
            assert!(
                !USAGE.to_ascii_lowercase().contains(gone),
                "USAGE mentions {gone}"
            );
        }
    }
}
