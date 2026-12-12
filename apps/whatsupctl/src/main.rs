//! `whatsupctl`: read the local whatsup calendar cache and account list.
//!
//! Read-only by construction: the cache is opened through
//! [`whatsup_store::Reader`] (a read-only SQLite connection), the accounts come from
//! the profile's accounts file through [`whatsup_store::load_accounts`], and this
//! binary makes no network requests and writes no files.

mod args;
mod clock;
mod run;

use args::NAME;

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = argv.iter().map(String::as_str).collect();
    let code = match args::parse(&words) {
        Ok(command) => report(run::run(command)),
        Err(message) => {
            eprintln!("{NAME}: {message}");
            eprint!("{}", args::USAGE);
            1
        }
    };
    std::process::exit(code);
}

/// One line on stderr for a failure, the exit code for either outcome.
fn report(result: run::Result<()>) -> i32 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            eprintln!("{NAME}: {error}");
            1
        }
    }
}
