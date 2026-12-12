//! The read-write whatsup shell: accounts, sign-in, sync, reminders and the MCP server.
//!
//! Every decision belongs to whatsup-core; this binary does I/O and wiring only.

mod account;
mod cli;
mod clock;
mod mcp;
mod net;
mod notify;
mod remind;
mod secrets;
mod sync;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use whatsup_store::Store;

use crate::cli::Command;
use crate::clock::{Clock, LocalZone};
use crate::notify::Notifier;
use crate::secrets::Secrets;

/// The one sentence per failure this binary prints.
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(error) => {
            eprintln!("whatsup: {error}");
            ExitCode::from(1)
        }
    }
}

fn run() -> Result<u8> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let borrowed: Vec<&str> = args.iter().map(String::as_str).collect();
    let invocation = cli::parse(&borrowed)?;
    let clock = Clock::new(invocation.now);
    match invocation.command {
        Command::Help => {
            print!("{}", cli::USAGE);
            Ok(0)
        }
        Command::Version => {
            println!("whatsup {}", cli::VERSION);
            Ok(0)
        }
        Command::AccountAddGoogle {
            name,
            client_file,
            api_base,
        } => {
            let profile = profile_dir(invocation.profile)?;
            account::add_google(&profile, &name, Path::new(&client_file), api_base)?;
            Ok(0)
        }
        Command::AccountAddFastmail { name, user, url } => {
            let profile = profile_dir(invocation.profile)?;
            account::add_fastmail(&profile, &name, &user, &url)?;
            Ok(0)
        }
        Command::AccountList => {
            let profile = profile_dir(invocation.profile)?;
            account::list(&profile)?;
            Ok(0)
        }
        Command::AccountRemove { name } => {
            let profile = profile_dir(invocation.profile)?;
            account::remove(&profile, &name)?;
            Ok(0)
        }
        Command::Sync { days } => {
            let profile = profile_dir(invocation.profile)?;
            let now = clock.now();
            let mut store = Store::open(&profile)?;
            let secrets = Secrets::new(&profile);
            let outcomes = sync::sync_all(&mut store, &secrets, now, sync::window(now, days))?;
            sync::print(&outcomes);
            Ok(u8::from(outcomes.iter().any(|outcome| !outcome.ok)))
        }
        Command::Remind {
            lead,
            no_sync,
            dry_run,
            notifier,
        } => {
            let profile = profile_dir(invocation.profile)?;
            let now = clock.now();
            let zone = LocalZone::system()?;
            let mut store = Store::open(&profile)?;
            let secrets = Secrets::new(&profile);
            if !no_sync {
                let outcomes = sync::sync_all(
                    &mut store,
                    &secrets,
                    now,
                    sync::window(now, cli::DEFAULT_DAYS),
                )?;
                for outcome in &outcomes {
                    if let Some(error) = &outcome.error {
                        eprintln!("whatsup: {}: {error}", outcome.account);
                    }
                }
            }
            let notifier = Notifier::new(notifier.as_deref());
            remind::run(&mut store, &notifier, now, &zone, lead, dry_run)
        }
        Command::Mcp { notifier } => {
            let profile = profile_dir(invocation.profile)?;
            let zone = LocalZone::system()?;
            let store = Store::open(&profile)?;
            let shell = mcp::Shell::new(
                store,
                profile.clone(),
                clock,
                zone,
                Notifier::new(notifier.as_deref()),
                Secrets::new(&profile),
            );
            mcp::serve(shell)
        }
    }
}

/// The profile directory: `--profile`, else $XDG_DATA_HOME, else $HOME/.local/share.
fn profile_dir(profile: Option<String>) -> Result<PathBuf> {
    if let Some(path) = profile {
        return Ok(PathBuf::from(path));
    }
    if let Some(base) = std::env::var_os("XDG_DATA_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(base).join("whatsup"));
    }
    if let Some(home) = std::env::var_os("HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("whatsup"));
    }
    Err("cannot find the profile directory: set HOME or XDG_DATA_HOME, or pass --profile".into())
}
