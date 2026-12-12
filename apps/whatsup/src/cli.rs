//! Hand-written argument parsing: no clap, no derive, one [`USAGE`] string.
//!
//! [`parse`] is pure: it turns the arguments after the program name into an
//! [`Invocation`] (the global flags plus a [`Command`]) or one sentence saying what is
//! wrong. Every value it accepts has been checked before the shell touches the world.

use whatsup_core::time::parse_rfc3339;
use whatsup_store::Access;

use crate::net;

/// The version `--version` prints.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The one line `--version` prints: the version, the build revision and the schema.
pub fn version_line() -> String {
    let rev = option_env!("WHATSUP_REV").unwrap_or("unknown");
    format!(
        "whatsup {VERSION} rev={rev} schema={}",
        whatsup_store::SCHEMA
    )
}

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
  account add google NAME --client-file FILE [--access read-only|modify] [--api-base URL]
        Sign in to Google with a downloaded desktop-app client JSON and store the account.
        --access modify also asks for permission to create events there; it defaults to
        read-only. --api-base is for testing against a local stand-in and is accepted only
        for this machine (localhost, 127.0.0.0/8 or [::1]).
  account add caldav NAME --url URL --user USER [--access read-only|modify]
        Store a CalDAV account. --url is the server's CalDAV root and is required; there is
        no default. The password is read from stdin, one line. --access defaults to
        read-only.
  account list
        Print one line per account: name=... kind=... access=... username=... url=...
        (never secrets).
  account remove NAME
        Forget an account, its cached events and its stored secret.
  agents list
        Print one line per client in the grants file: client=NAME write=true|false.
  agents allow CLIENT
        Let this client create events. It refuses without a terminal: it asks on
        stderr for the client's name and grants it only when the name is typed exactly.
  agents revoke CLIENT
        Take the grant back. No terminal is needed.
  sync [--days N] [--account NAME]
        Fetch every account, or only NAME, into the cache over [now - 1 day, now + N days);
        N is 1 to 366 and defaults to 30.
  mcp [--client CLIENT]
        Serve the Model Context Protocol on stdin and stdout. --client fixes which client
        this server acts for; without it, no client may create events.

  --help                Print this text.
  --version             Print the version.

Account and client names are 1 to 32 characters of a-z, 0-9 and -.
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
        access: Access,
    },
    AccountAddCaldav {
        name: String,
        user: String,
        url: String,
        access: Access,
    },
    AccountList,
    AccountRemove {
        name: String,
    },
    AgentsList,
    AgentsAllow {
        client: String,
    },
    AgentsRevoke {
        client: String,
    },
    Sync {
        days: i64,
        account: Option<String>,
    },
    Mcp {
        client: Option<String>,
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
    checked_name("account", name)
}

/// One MCP client name, which follows the same rule as an account name.
pub fn client_name(name: &str) -> Result<&str, String> {
    checked_name("client", name)
}

/// A name of 1 to [`MAX_NAME`] characters of a-z, 0-9 and -, or the sentence saying why not.
fn checked_name<'a>(what: &str, name: &'a str) -> Result<&'a str, String> {
    let length_ok = !name.is_empty() && name.len() <= MAX_NAME;
    let chars_ok = name
        .bytes()
        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    if length_ok && chars_ok {
        Ok(name)
    } else {
        Err(format!(
            "{what} name {name:?} must be 1 to {MAX_NAME} characters of a-z, 0-9 and -"
        ))
    }
}

/// The `--access` value: read-only or modify.
fn access_value(value: &str) -> Result<Access, String> {
    Access::parse(value)
        .ok_or_else(|| format!("--access must be read-only or modify, not {value:?}"))
}

/// Records one `--access` value, refusing a second one.
fn set_access(slot: Option<Access>, value: &str) -> Result<Option<Access>, String> {
    if slot.is_some() {
        return Err("--access given twice".to_owned());
    }
    Ok(Some(access_value(value)?))
}

/// Stores `value` in `slot`, refusing a flag that was given twice.
fn set_once(flag: &str, slot: &mut Option<String>, value: &str) -> Result<(), String> {
    if slot.is_some() {
        return Err(format!("{flag} given twice"));
    }
    *slot = Some(value.to_owned());
    Ok(())
}

/// One URL this machine may send to, without a trailing slash (callers append paths to it).
///
/// The rule is [`net::url_refusal`]'s, the one every outgoing request follows, so a URL that
/// carries a user name or password, or a remote host over plain http, is a usage error here.
fn http_url(flag: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim_end_matches('/');
    match net::url_refusal(trimmed) {
        None => Ok(trimmed.to_owned()),
        Some(sentence) => Err(format!("{flag}: {sentence}")),
    }
}

/// One Google API base, without a trailing slash, held to [`net::api_base_refusal`].
///
/// The base is tighter than an ordinary outgoing URL: it must name this machine, because it
/// decides where the account's client secret and tokens are sent.
fn api_base_value(flag: &str, value: &str) -> Result<String, String> {
    let trimmed = value.trim_end_matches('/');
    match net::api_base_refusal(trimmed) {
        None => Ok(trimmed.to_owned()),
        Some(sentence) => Err(format!("{flag}: {sentence}")),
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
        ["agents", rest @ ..] => agents_command(rest),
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
    let mut access: Option<Access> = None;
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
                    let url = api_base_value("--api-base", value)?;
                    if api_base.is_some() {
                        return Err("--api-base given twice".to_owned());
                    }
                    api_base = Some(url);
                    rest = tail;
                }
                [] => return Err("--api-base needs a URL".to_owned()),
            },
            "--access" => match tail {
                [value, tail @ ..] => {
                    access = set_access(access, value)?;
                    rest = tail;
                }
                [] => return Err("--access needs read-only or modify".to_owned()),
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
        access: access.unwrap_or(Access::ReadOnly),
    })
}

fn caldav_command(name: &str, args: &[&str]) -> Result<Command, String> {
    let name = account_name(name)?.to_owned();
    let mut user: Option<String> = None;
    let mut url: Option<String> = None;
    let mut access: Option<Access> = None;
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
            "--access" => match tail {
                [value, tail @ ..] => {
                    access = set_access(access, value)?;
                    rest = tail;
                }
                [] => return Err("--access needs read-only or modify".to_owned()),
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
    Ok(Command::AccountAddCaldav {
        name,
        user,
        url,
        access: access.unwrap_or(Access::ReadOnly),
    })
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
    let mut client: Option<String> = None;
    let mut rest = args;
    while let [flag, tail @ ..] = rest {
        match *flag {
            "--client" => match tail {
                [value, tail @ ..] => {
                    let name = client_name(value)?.to_owned();
                    if client.is_some() {
                        return Err("--client given twice".to_owned());
                    }
                    client = Some(name);
                    rest = tail;
                }
                [] => return Err("--client needs a client name".to_owned()),
            },
            other => return Err(format!("unknown argument {other:?} for `mcp`")),
        }
    }
    Ok(Command::Mcp { client })
}

/// `agents list`, `agents allow CLIENT` and `agents revoke CLIENT`.
fn agents_command(args: &[&str]) -> Result<Command, String> {
    match args {
        [] => Err("`agents` needs a command: list, allow or revoke".to_owned()),
        ["list"] => Ok(Command::AgentsList),
        ["list", ..] => Err("`agents list` takes no arguments".to_owned()),
        ["allow", client] => Ok(Command::AgentsAllow {
            client: client_name(client)?.to_owned(),
        }),
        ["allow"] => Err("`agents allow` needs a client name".to_owned()),
        ["allow", ..] => Err("`agents allow` takes exactly one client name".to_owned()),
        ["revoke", client] => Ok(Command::AgentsRevoke {
            client: client_name(client)?.to_owned(),
        }),
        ["revoke"] => Err("`agents revoke` needs a client name".to_owned()),
        ["revoke", ..] => Err("`agents revoke` takes exactly one client name".to_owned()),
        [other, ..] => Err(format!(
            "unknown agents command {other:?}; use list, allow or revoke"
        )),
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
                access: Access::ReadOnly,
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
                access: Access::ReadOnly,
            }
        );
        assert_eq!(
            parsed(&[
                "account",
                "add",
                "google",
                "work",
                "--client-file",
                "c.json",
                "--access",
                "modify",
            ])
            .command,
            Command::AccountAddGoogle {
                name: "work".to_owned(),
                client_file: "c.json".to_owned(),
                api_base: None,
                access: Access::Modify,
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
            vec![
                "account",
                "add",
                "google",
                "work",
                "--client-file",
                "a",
                "--access",
            ],
            vec![
                "account",
                "add",
                "google",
                "work",
                "--client-file",
                "a",
                "--access",
                "write",
            ],
            vec![
                "account",
                "add",
                "google",
                "work",
                "--client-file",
                "a",
                "--access",
                "modify",
                "--access",
                "read-only",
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
                access: Access::ReadOnly,
            }
        );
        assert_eq!(
            parsed(&[
                "account",
                "add",
                "caldav",
                "home",
                "--url",
                "http://127.0.0.1:9/dav",
                "--user",
                "kittens@example.com",
                "--access",
                "modify",
            ])
            .command,
            Command::AccountAddCaldav {
                name: "home".to_owned(),
                user: "kittens@example.com".to_owned(),
                url: "http://127.0.0.1:9/dav".to_owned(),
                access: Access::Modify,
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
    fn account_urls_follow_the_one_transport_rule() {
        let userinfo = parse(&[
            "account",
            "add",
            "caldav",
            "home",
            "--url",
            "https://bob:URLPASS@127.0.0.1:9/dav/",
            "--user",
            "bob",
        ])
        .unwrap_err();
        assert!(userinfo.contains("--url"), "{userinfo}");
        assert!(userinfo.contains("user name or password"), "{userinfo}");
        assert!(!userinfo.contains("URLPASS"), "{userinfo}");
        assert!(!userinfo.contains("bob"), "{userinfo}");

        let remote = parse(&[
            "account",
            "add",
            "caldav",
            "home",
            "--url",
            "http://example.com/dav/",
            "--user",
            "bob",
        ])
        .unwrap_err();
        assert!(remote.contains("--url"), "{remote}");
        assert!(
            remote.contains("plain http is only accepted for this machine"),
            "{remote}"
        );
        assert!(remote.contains("https"), "{remote}");

        // The Google client's api base is held to the same rule, without echoing the secret.
        let api = parse(&[
            "account",
            "add",
            "google",
            "work",
            "--client-file",
            "c.json",
            "--api-base",
            "https://bob:CLIENTSECRET@example.com/",
        ])
        .unwrap_err();
        assert!(api.contains("--api-base"), "{api}");
        assert!(api.contains("user name or password"), "{api}");
        assert!(!api.contains("CLIENTSECRET"), "{api}");

        // This machine over plain http stays accepted, and the trailing slash is still trimmed.
        assert_eq!(
            parsed(&[
                "account",
                "add",
                "caldav",
                "home",
                "--url",
                "http://127.0.0.1:9/dav/",
                "--user",
                "bob",
            ])
            .command,
            Command::AccountAddCaldav {
                name: "home".to_owned(),
                user: "bob".to_owned(),
                url: "http://127.0.0.1:9/dav".to_owned(),
                access: Access::ReadOnly,
            }
        );
    }

    #[test]
    fn a_google_api_base_must_be_this_machine() {
        let remote = parse(&[
            "account",
            "add",
            "google",
            "work",
            "--client-file",
            "c.json",
            "--api-base",
            "https://evil.example/base",
        ])
        .unwrap_err();
        assert!(remote.contains("--api-base"), "{remote}");
        assert!(remote.contains("only accepted on this machine"), "{remote}");
        assert!(remote.contains("local stand-in"), "{remote}");
        // The sentence names no part of the URL a person typed.
        assert!(!remote.contains("evil.example"), "{remote}");
        assert!(!remote.contains("/base"), "{remote}");

        // A loopback base still parses, with its trailing slash trimmed.
        assert_eq!(
            parsed(&[
                "account",
                "add",
                "google",
                "work",
                "--client-file",
                "c.json",
                "--api-base",
                "http://127.0.0.1:8080/base/",
            ])
            .command,
            Command::AccountAddGoogle {
                name: "work".to_owned(),
                client_file: "c.json".to_owned(),
                api_base: Some("http://127.0.0.1:8080/base".to_owned()),
                access: Access::ReadOnly,
            }
        );
        // USAGE says what the base is for.
        assert!(USAGE.contains("local stand-in"), "{USAGE}");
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
    fn mcp_fixes_the_client_it_serves() {
        assert_eq!(parsed(&["mcp"]).command, Command::Mcp { client: None });
        assert_eq!(
            parsed(&["mcp", "--client", "opencode"]).command,
            Command::Mcp {
                client: Some("opencode".to_owned())
            }
        );
        for bad in [
            vec!["mcp", "extra"],
            vec!["mcp", "--notifier", "/bin/true"],
            vec!["mcp", "--client"],
            vec!["mcp", "--client", "OpenCode"],
            vec!["mcp", "--client", "a", "--client", "b"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
        // The client name rule is the account name rule.
        let error = parse(&["mcp", "--client", "OpenCode"]).unwrap_err();
        assert!(error.contains("client name"), "{error}");
        for needle in ["1 to 32", "a-z, 0-9 and -"] {
            assert!(error.contains(needle), "{error}");
        }
    }

    #[test]
    fn agents_list_allow_and_revoke_take_a_checked_client_name() {
        assert_eq!(parsed(&["agents", "list"]).command, Command::AgentsList);
        assert_eq!(
            parsed(&["agents", "allow", "opencode"]).command,
            Command::AgentsAllow {
                client: "opencode".to_owned()
            }
        );
        assert_eq!(
            parsed(&["agents", "revoke", "opencode"]).command,
            Command::AgentsRevoke {
                client: "opencode".to_owned()
            }
        );
        for bad in [
            vec!["agents"],
            vec!["agents", "list", "extra"],
            vec!["agents", "allow"],
            vec!["agents", "allow", "a", "b"],
            vec!["agents", "allow", "OpenCode"],
            vec!["agents", "revoke"],
            vec!["agents", "revoke", "a", "b"],
            vec!["agents", "revoke", "work_1"],
            vec!["agents", "frobnicate"],
        ] {
            assert!(parse(&bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_version_line_names_the_version_revision_and_schema() {
        let line = version_line();
        assert!(
            line.starts_with(&format!("whatsup {VERSION} rev=")),
            "{line}"
        );
        assert!(
            line.ends_with(&format!(" schema={}", whatsup_store::SCHEMA)),
            "{line}"
        );
        // `whatsup <version> rev=<rev> schema=<schema>`, with a revision always present.
        let tokens: Vec<&str> = line.split(' ').collect();
        assert_eq!(tokens.len(), 4, "{line}");
        let rev = tokens[2].trim_start_matches("rev=");
        assert!(!rev.is_empty(), "{line}");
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
            "account add google NAME --client-file FILE [--access read-only|modify] [--api-base URL]",
            "account add caldav NAME --url URL --user USER [--access read-only|modify]",
            "account list",
            "name=... kind=... access=... username=... url=...",
            "account remove NAME",
            "agents list",
            "client=NAME write=true|false",
            "agents allow CLIENT",
            "agents revoke CLIENT",
            "sync [--days N] [--account NAME]",
            "mcp [--client CLIENT]",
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
