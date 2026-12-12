//! The grants file: which MCP clients a person has allowed to create events.
//!
//! `<profile>/agent-clients.json`, mode 0600, rewritten atomically, holds one entry per
//! client: `{"clients": {"<id>": {"write": true}}}`. The server reads it fresh before
//! every write, so an allow or a revoke takes effect without restarting it, and every
//! failure — no client, no file, unreadable file, malformed file, missing entry — leaves
//! creating events off.

use std::collections::BTreeMap;
use std::fs;
use std::io::{IsTerminal, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};
use whatsup_store::ProfileLock;

/// The grants file name inside a profile.
pub const CLIENTS_FILE: &str = "agent-clients.json";

/// The file's own mode: only its owner may read who may write.
const FILE_MODE: u32 = 0o600;

/// The refusal of a write when the server was started without `--client`.
pub const NO_CLIENT_REFUSAL: &str = "Creating events is off: this server was started without --client, so no grant applies to it. A person can turn it on by registering the server as `whatsup mcp --client NAME` and running `whatsup agents allow NAME` in a terminal.";

/// The refusal of a write for a client no grant covers.
pub fn grant_refusal(client: &str) -> String {
    format!(
        "Creating events is off for the client {client}. Only a person can turn it on, by running `whatsup agents allow {client}` in a terminal."
    )
}

/// The clients the grants file lists and whether each may write.
pub type Grants = BTreeMap<String, bool>;

/// Whether `client` may write, given the grants file's text (`None` when there is none).
///
/// Pure, and fail closed: no client, no text, unreadable or malformed text, or no entry
/// for the client all answer `false`.
pub fn write_granted(text: Option<&str>, client: Option<&str>) -> bool {
    let Some(client) = client else {
        return false;
    };
    let Some(text) = text else {
        return false;
    };
    match parse_grants(text) {
        Ok(grants) => grants.get(client).copied().unwrap_or(false),
        Err(_) => false,
    }
}

/// Reads the grants file's entries, failing closed when it is missing.
pub fn parse_grants(text: &str) -> Result<Grants, String> {
    let value: Value = serde_json::from_str(text)
        .map_err(|error| format!("the grants file is not valid JSON: {error}"))?;
    let Value::Object(mut root) = value else {
        return Err("the grants file is not a JSON object with a \"clients\" object".to_owned());
    };
    let Some(Value::Object(entries)) = root.remove("clients") else {
        return Err("the grants file has no \"clients\" object".to_owned());
    };
    if let Some(key) = root.keys().next() {
        return Err(format!("the grants file has an unknown field \"{key}\""));
    }
    let mut grants = Grants::new();
    for (client, entry) in entries {
        let Value::Object(mut fields) = entry else {
            return Err(format!(
                "the grants file's client \"{client}\" is not a JSON object"
            ));
        };
        let write = match fields.remove("write") {
            None => false,
            Some(Value::Bool(flag)) => flag,
            Some(_) => {
                return Err(format!(
                    "the grants file's client \"{client}\" has a \"write\" that is not a boolean"
                ));
            }
        };
        if let Some(key) = fields.keys().next() {
            return Err(format!(
                "the grants file's client \"{client}\" has an unknown field \"{key}\""
            ));
        }
        grants.insert(client, write);
    }
    Ok(grants)
}

/// Renders the grants file's text: clients sorted by name, one entry per client.
pub fn render_grants(grants: &Grants) -> Result<String, String> {
    let clients: Map<String, Value> = grants
        .iter()
        .map(|(client, write)| (client.clone(), json!({"write": write})))
        .collect();
    let mut root = Map::new();
    root.insert("clients".to_owned(), Value::Object(clients));
    serde_json::to_string_pretty(&Value::Object(root))
        .map(|text| format!("{text}\n"))
        .map_err(|error| format!("cannot encode the grants file: {error}"))
}

/// The profile's grants, or an empty map when there is no file.
pub fn load(profile: &Path) -> Result<Grants, String> {
    let path = profile.join(CLIENTS_FILE);
    match fs::read_to_string(&path) {
        Ok(text) => {
            parse_grants(&text).map_err(|sentence| format!("{}: {sentence}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Grants::new()),
        Err(error) => Err(format!("{}: cannot read it: {error}", path.display())),
    }
}

/// Whether `client` may write in this profile, reading the grants file fresh.
///
/// `Err` is the sentence to show for a refusal; `Ok` means the grant is there.
pub fn permit(profile: &Path, client: Option<&str>) -> Result<(), String> {
    let Some(client) = client else {
        return Err(NO_CLIENT_REFUSAL.to_owned());
    };
    let text = fs::read_to_string(profile.join(CLIENTS_FILE)).ok();
    if write_granted(text.as_deref(), Some(client)) {
        Ok(())
    } else {
        Err(grant_refusal(client))
    }
}

/// The grants file's clients, one line each: `client=NAME write=true|false`.
pub fn list(profile: &Path) -> Result<(), String> {
    for (client, write) in load(profile)? {
        println!("client={client} write={write}");
    }
    Ok(())
}

/// Grants `client` the write tier, after a person at a terminal confirms the name.
///
/// Nothing is granted unless both stdin and stderr are terminals and the line typed into
/// stdin is exactly the client's name.
pub fn allow(profile: &Path, client: &str) -> Result<(), String> {
    if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
        return Err("only a person at a terminal can allow this".to_owned());
    }
    eprint!("Type the client's name to let it create events: ");
    std::io::stderr()
        .flush()
        .map_err(|error| format!("cannot ask on stderr: {error}"))?;
    let mut line = String::new();
    std::io::stdin()
        .read_line(&mut line)
        .map_err(|error| format!("cannot read the answer on stdin: {error}"))?;
    if line.trim_end_matches(['\n', '\r']) != client {
        return Err(format!(
            "the name typed did not match {client}; nothing was granted"
        ));
    }
    set_grant(profile, client, true)?;
    println!("client={client} write=true");
    Ok(())
}

/// Takes the grant back, with no terminal needed.
pub fn revoke(profile: &Path, client: &str) -> Result<(), String> {
    set_grant(profile, client, false)?;
    println!("client={client} write=false");
    Ok(())
}

/// Rewrites the grants file with `client` granted or removed.
///
/// The whole read-modify-write runs under the profile lock, so two commands granting different
/// clients at once keep both grants.
fn set_grant(profile: &Path, client: &str, write: bool) -> Result<(), String> {
    let lock = ProfileLock::acquire(profile)
        .map_err(|error| format!("cannot lock {}: {error}", profile.display()))?;
    let mut grants = load(lock.profile())?;
    if write {
        grants.insert(client.to_owned(), true);
    } else {
        grants.remove(client);
    }
    write_file(lock.profile(), &render_grants(&grants)?)
}

/// Writes the grants file atomically, mode 0600, creating or tightening the profile directory
/// to 0700.
///
/// A staging path that exists is removed first, never opened: `remove_file` does not follow a
/// symlink left there, so the write can never land in the file such a link points at.
fn write_file(profile: &Path, text: &str) -> Result<(), String> {
    let path: PathBuf = profile.join(CLIENTS_FILE);
    whatsup_store::secure_profile_dir(profile)
        .map_err(|error| format!("cannot create {}: {error}", profile.display()))?;
    let mut temporary = path.clone().into_os_string();
    temporary.push(".new");
    let temporary = PathBuf::from(temporary);
    let outcome = (|| -> std::io::Result<()> {
        match fs::remove_file(&temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&temporary)?;
        file.set_permissions(fs::Permissions::from_mode(FILE_MODE))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&temporary, &path)?;
        whatsup_store::sync_parent_dir(&path)
    })();
    match outcome {
        Ok(()) => Ok(()),
        Err(error) => {
            drop(fs::remove_file(&temporary));
            Err(format!("cannot write {}: {error}", path.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::process;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct Temp {
        base: PathBuf,
    }

    impl Temp {
        fn new(name: &str) -> Temp {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let base = std::env::temp_dir()
                .join(format!("whatsup-clients-{name}-{}-{nanos}", process::id()));
            fs::create_dir_all(&base).unwrap();
            Temp { base }
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.base));
        }
    }

    const GRANTED: &str = r#"{"clients": {"opencode": {"write": true}}}"#;

    #[test]
    fn a_grant_needs_the_file_a_client_and_a_true_entry() {
        assert!(write_granted(Some(GRANTED), Some("opencode")));
        // No client: the server cannot be talked into a grant by a request.
        assert!(!write_granted(Some(GRANTED), None));
        // No file.
        assert!(!write_granted(None, Some("opencode")));
        // A different client, including a different case.
        assert!(!write_granted(Some(GRANTED), Some("other")));
        assert!(!write_granted(Some(GRANTED), Some("OpenCode")));
        // Everything malformed is a closed door.
        for text in [
            "",
            "   ",
            "not json",
            "[]",
            "null",
            "{}",
            r#"{"clients": 3}"#,
            r#"{"clients": []}"#,
            r#"{"clients": null}"#,
            r#"{"clients": {"opencode": true}}"#,
            r#"{"clients": {"opencode": {"write": "true"}}}"#,
            r#"{"clients": {"opencode": {}}}"#,
            r#"{"clients": {"opencode": {"write": false}}}"#,
            r#"{"clients": {"opencode": {"write": true, "extra": 1}}}"#,
            r#"{"clients": {"opencode": {"write": true}}, "extra": 1}"#,
            r#"{"clients": {"opencode": {"write": true}}"#,
        ] {
            assert!(
                !write_granted(Some(text), Some("opencode")),
                "{text:?} must not grant"
            );
        }
    }

    #[test]
    fn the_file_shape_round_trips_and_lists_a_client_once() {
        let grants = parse_grants(GRANTED).unwrap();
        assert_eq!(grants.get("opencode"), Some(&true));
        assert_eq!(
            render_grants(&grants).unwrap(),
            "{\n  \"clients\": {\n    \"opencode\": {\n      \"write\": true\n    }\n  }\n}\n"
        );
        let empty = parse_grants(r#"{"clients": {}}"#).unwrap();
        assert!(empty.is_empty());
        assert_eq!(render_grants(&empty).unwrap(), "{\n  \"clients\": {}\n}\n");
        let mut two = Grants::new();
        two.insert("beta".to_owned(), true);
        two.insert("alpha".to_owned(), false);
        let text = render_grants(&two).unwrap();
        assert!(text.find("alpha").unwrap() < text.find("beta").unwrap());
        assert_eq!(parse_grants(&text).unwrap(), two);
    }

    #[test]
    fn a_missing_file_means_no_grants_and_an_unreadable_one_is_an_error() {
        let temp = Temp::new("load");
        let profile = temp.base.join("profile");
        assert!(load(&profile).unwrap().is_empty());
        assert!(permit(&profile, Some("opencode")).is_err());
        assert_eq!(permit(&profile, None).unwrap_err(), NO_CLIENT_REFUSAL);

        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(CLIENTS_FILE), "not json").unwrap();
        let error = load(&profile).unwrap_err();
        assert!(error.contains(CLIENTS_FILE), "{error}");
        assert!(permit(&profile, Some("opencode")).is_err());
    }

    /// A staging path left as a symlink is removed, not opened: the write never lands in the
    /// file the link points at, and the link is not renamed into place as the grants file.
    #[test]
    fn a_write_does_not_follow_a_leftover_staging_symlink() {
        let temp = Temp::new("staging-symlink");
        let profile = temp.base.join("profile");
        fs::create_dir_all(&profile).unwrap();
        let victim = profile.join("victim.json");
        let known = "{\"clients\": {}}\n";
        fs::write(&victim, known).unwrap();
        fs::set_permissions(&victim, fs::Permissions::from_mode(0o644)).unwrap();
        let staging = profile.join("agent-clients.json.new");
        std::os::unix::fs::symlink(&victim, &staging).unwrap();

        set_grant(&profile, "opencode", true).unwrap();

        assert_eq!(
            fs::read_to_string(&victim).unwrap(),
            known,
            "the grants were written through the staging symlink"
        );
        let victim_mode = fs::metadata(&victim).unwrap().permissions().mode() & 0o777;
        assert_eq!(victim_mode, 0o644, "the victim's mode is {victim_mode:o}");
        let file = fs::symlink_metadata(profile.join(CLIENTS_FILE)).unwrap();
        assert!(
            file.file_type().is_file(),
            "the grants file is not a regular file"
        );
        let mode = file.permissions().mode() & 0o777;
        assert_eq!(mode, FILE_MODE, "grants file mode is {mode:o}");
        assert!(
            fs::symlink_metadata(&staging).is_err(),
            "the staging path was left behind"
        );
        assert!(permit(&profile, Some("opencode")).is_ok());
    }

    #[test]
    fn a_grant_is_written_atomic_locked_down_and_read_fresh() {
        let temp = Temp::new("write");
        let profile = temp.base.join("profile");
        set_grant(&profile, "opencode", true).unwrap();
        assert_eq!(
            fs::metadata(&profile).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let file = profile.join(CLIENTS_FILE);
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            FILE_MODE
        );
        assert!(permit(&profile, Some("opencode")).is_ok());
        assert_eq!(
            permit(&profile, Some("other")).unwrap_err(),
            grant_refusal("other")
        );

        // A revoke removes the entry, and the next permit sees it.
        set_grant(&profile, "opencode", false).unwrap();
        assert!(load(&profile).unwrap().is_empty());
        assert!(permit(&profile, Some("opencode")).is_err());
        assert!(!profile.join("agent-clients.json.new").exists());
    }

    /// Eight threads granting eight different clients at once. Each grant is a whole
    /// read-modify-write under the profile lock, so no grant overwrites another's.
    #[test]
    fn concurrent_grants_keep_every_client() {
        const CLIENTS: usize = 8;

        let temp = Temp::new("parallel");
        let profile = temp.base.join("profile");
        let mut handles = Vec::new();
        for index in 0..CLIENTS {
            let profile = profile.clone();
            handles.push(std::thread::spawn(move || {
                set_grant(&profile, &format!("client{index}"), true).unwrap();
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let grants = load(&profile).unwrap();
        assert_eq!(
            grants.len(),
            CLIENTS,
            "a grant overwrote another: {grants:?}"
        );
        for index in 0..CLIENTS {
            assert_eq!(
                grants.get(&format!("client{index}")),
                Some(&true),
                "client{index} lost its grant: {grants:?}"
            );
        }
        assert!(
            !profile.join("agent-clients.json.new").exists(),
            "a staging file survived the grants"
        );
    }
}
