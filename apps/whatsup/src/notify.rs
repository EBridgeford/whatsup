//! Running the desktop notifier: one program, its arguments passed as argv.

use std::process::{Command, Stdio};

/// What a desktop notifier gets when `--notifier` is absent.
pub const DEFAULT: &str = "notify-send";

/// How the user's desktop notification is shown.
pub struct Notifier {
    program: String,
}

impl Notifier {
    pub fn new(program: Option<&str>) -> Notifier {
        Notifier {
            program: program.unwrap_or(DEFAULT).to_owned(),
        }
    }

    /// Runs `CMD --app-name=whatsup TITLE BODY` and reports whether it succeeded.
    /// Nothing is passed through a shell.
    pub fn run(&self, title: &str, body: &str) -> Result<(), String> {
        let status = Command::new(&self.program)
            .arg("--app-name=whatsup")
            .arg(title)
            .arg(body)
            .stdout(Stdio::null())
            .status();
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("{} exited with {}", self.program, describe(status))),
            Err(error) => Err(format!("cannot run {}: {error}", self.program)),
        }
    }
}

fn describe(status: std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("status {code}"),
        None => "a signal".to_owned(),
    }
}
