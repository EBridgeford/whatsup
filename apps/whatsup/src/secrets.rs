//! Account secrets on disk: one JSON file per reference under <profile>/secrets.
//!
//! An account's `secret` is a reference, `file:<plain file name>`, and this is the one
//! module that turns it into a secret and back. The directory is mode 0700 and each file
//! is mode 0600, written to a temporary name and renamed into place so a reader never
//! sees a half-written file.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use whatsup_store::ProfileLock;

/// The prefix every secret reference starts with.
const REFERENCE_PREFIX: &str = "file:";

/// What a Google account needs to refresh its access token.
pub struct GoogleSecret {
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
}

/// The secret directory of one profile.
pub struct Secrets {
    profile: PathBuf,
    dir: PathBuf,
}

impl Secrets {
    pub fn new(profile: &Path) -> Secrets {
        Secrets {
            profile: profile.to_path_buf(),
            dir: profile.join("secrets"),
        }
    }

    /// The reference an account added under `account_name` stores its secret under.
    pub fn reference_for(account_name: &str) -> String {
        format!("{REFERENCE_PREFIX}{account_name}.json")
    }

    /// The plain file name a reference names, or the sentence refusing it.
    ///
    /// Only `file:<plain file name>` is a reference this build understands: one name with
    /// no `/` and no `..`, so it can never address anything outside the secrets directory.
    fn file_name(reference: &str) -> Result<&str, String> {
        let refuse =
            || format!("the secret reference {reference:?} is not file:<name>; refusing it");
        let name = reference
            .strip_prefix(REFERENCE_PREFIX)
            .ok_or_else(refuse)?;
        if name.is_empty() || name.contains('/') || name.contains("..") || name == "." {
            return Err(refuse());
        }
        Ok(name)
    }

    fn path(&self, reference: &str) -> Result<PathBuf, String> {
        Ok(self.dir.join(Self::file_name(reference)?))
    }

    /// The staging path a write renames from, and a removal cleans up: the target plus `.new`.
    fn staging_path(target: &Path) -> PathBuf {
        let mut staging = target.as_os_str().to_owned();
        staging.push(".new");
        PathBuf::from(staging)
    }

    /// The parsed secret of one reference.
    pub fn read(&self, reference: &str) -> Result<Value, String> {
        let path = self.path(reference)?;
        let text = fs::read_to_string(&path).map_err(|error| {
            format!(
                "cannot read the secret {reference:?} at {}: {error}",
                path.display()
            )
        })?;
        serde_json::from_str(&text)
            .map_err(|error| format!("{} is not readable JSON: {error}", path.display()))
    }

    /// Writes one secret atomically, mode 0600 in a mode 0700 directory.
    ///
    /// Runs under the caller's profile lock, so a secret and the account that references it
    /// are always changed by the same hold. This is the first writer a new profile usually
    /// sees, so it is also where the profile directory itself is created or tightened to 0700.
    pub fn write(&self, lock: &ProfileLock, reference: &str, value: &Value) -> Result<(), String> {
        let target = self.path(reference)?;
        whatsup_store::secure_profile_dir(lock.profile())
            .map_err(|error| format!("cannot create {}: {error}", lock.profile().display()))?;
        // Created at 0700 in one step rather than created at the umask and tightened after, so
        // the directory never exists wider than its contents need.
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)
            .map_err(|error| format!("cannot create {}: {error}", self.dir.display()))?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("cannot lock down {}: {error}", self.dir.display()))?;
        let temporary = Self::staging_path(&target);
        match fs::remove_file(&temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("cannot replace {}: {error}", temporary.display()));
            }
        }
        let text = serde_json::to_string_pretty(value)
            .map_err(|error| format!("cannot encode the secret {reference:?}: {error}"))?;
        {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temporary)
                .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
            file.write_all(text.as_bytes())
                .and_then(|()| file.write_all(b"\n"))
                .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
            file.sync_all()
                .map_err(|error| format!("cannot write {}: {error}", temporary.display()))?;
        }
        fs::rename(&temporary, &target)
            .map_err(|error| format!("cannot install {}: {error}", target.display()))?;
        whatsup_store::sync_parent_dir(&target)
            .map_err(|error| format!("cannot sync {}: {error}", self.dir.display()))
    }

    /// Removes one secret and any staging file a crashed write left behind.
    ///
    /// Runs under the caller's profile lock. Both names are attempted even when the first
    /// fails; the first real error is the one reported.
    pub fn remove(&self, _lock: &ProfileLock, reference: &str) -> Result<(), String> {
        let path = self.path(reference)?;
        let staging = Self::staging_path(&path);
        let mut first_error: Option<String> = None;
        let mut removed = false;
        for file in [&path, &staging] {
            match fs::remove_file(file) {
                Ok(()) => removed = true,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    first_error.get_or_insert_with(|| {
                        format!("cannot remove {}: {error}", file.display())
                    });
                }
            }
        }
        if removed && let Err(error) = whatsup_store::sync_parent_dir(&path) {
            first_error
                .get_or_insert_with(|| format!("cannot sync {}: {error}", self.dir.display()));
        }
        match first_error {
            Some(sentence) => Err(sentence),
            None => Ok(()),
        }
    }

    pub fn google(&self, reference: &str) -> Result<GoogleSecret, String> {
        let value = self.read(reference)?;
        Ok(GoogleSecret {
            client_id: field(&value, "client_id", reference)?,
            client_secret: field(&value, "client_secret", reference)?,
            refresh_token: field(&value, "refresh_token", reference)?,
        })
    }

    pub fn write_google(
        &self,
        lock: &ProfileLock,
        reference: &str,
        secret: &GoogleSecret,
    ) -> Result<(), String> {
        self.write(
            lock,
            reference,
            &json!({
                "client_id": secret.client_id,
                "client_secret": secret.client_secret,
                "refresh_token": secret.refresh_token,
            }),
        )
    }

    /// Replaces the refresh token of a Google secret, keeping the client credentials.
    ///
    /// Takes the profile lock itself for its short read-modify-write: sync calls it without
    /// one, and holding a lock before calling it would deadlock.
    pub fn update_google_refresh_token(
        &self,
        reference: &str,
        refresh_token: &str,
    ) -> Result<(), String> {
        let lock = ProfileLock::acquire(&self.profile)
            .map_err(|error| format!("cannot lock {}: {error}", self.profile.display()))?;
        let mut secret = self.google(reference)?;
        secret.refresh_token = refresh_token.to_owned();
        self.write_google(&lock, reference, &secret)
    }

    pub fn password(&self, reference: &str) -> Result<String, String> {
        field(&self.read(reference)?, "password", reference)
    }

    pub fn write_password(
        &self,
        lock: &ProfileLock,
        reference: &str,
        password: &str,
    ) -> Result<(), String> {
        self.write(lock, reference, &json!({"password": password}))
    }
}

fn field(value: &Value, name: &str, reference: &str) -> Result<String, String> {
    value
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            format!(
                "the secret at {reference:?} has no usable {name}; run `whatsup account add` again"
            )
        })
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
                .join(format!("whatsup-secrets-{name}-{}-{nanos}", process::id()));
            fs::create_dir_all(&base).unwrap();
            Temp { base }
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            drop(fs::remove_dir_all(&self.base));
        }
    }

    #[test]
    fn a_google_secret_round_trips_through_its_reference_with_the_documented_modes() {
        let temp = Temp::new("google");
        let secrets = Secrets::new(&temp.base);
        let reference = Secrets::reference_for("work");
        assert_eq!(reference, "file:work.json");
        let lock = ProfileLock::acquire(&temp.base).unwrap();
        secrets
            .write_google(
                &lock,
                &reference,
                &GoogleSecret {
                    client_id: "id.apps.example.com".to_owned(),
                    client_secret: "client-secret".to_owned(),
                    refresh_token: "rt-1".to_owned(),
                },
            )
            .unwrap();
        drop(lock);
        let dir = temp.base.join("secrets");
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        let file = dir.join("work.json");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let secret = secrets.google(&reference).unwrap();
        assert_eq!(secret.client_id, "id.apps.example.com");
        assert_eq!(secret.client_secret, "client-secret");
        assert_eq!(secret.refresh_token, "rt-1");

        secrets
            .update_google_refresh_token(&reference, "rt-2")
            .unwrap();
        let secret = secrets.google(&reference).unwrap();
        assert_eq!(secret.refresh_token, "rt-2");
        assert_eq!(secret.client_secret, "client-secret");

        // The profile itself is private too, and the secrets directory is 0700 as the write
        // creates it; a wider one is tightened by the next write rather than left alone.
        assert_eq!(
            fs::metadata(&temp.base).unwrap().permissions().mode() & 0o777,
            0o700
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        secrets
            .update_google_refresh_token(&reference, "rt-3")
            .unwrap();
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(secrets.google(&reference).unwrap().refresh_token, "rt-3");

        // The temporary name is gone after the rename.
        assert!(!dir.join("work.json.new").exists());
    }

    #[test]
    fn a_missing_secret_is_a_sentence_and_removal_is_idempotent() {
        let temp = Temp::new("missing");
        let secrets = Secrets::new(&temp.base);
        let reference = Secrets::reference_for("work");
        assert!(!temp.base.join("secrets").join("work.json").exists());
        let error = secrets.password(&reference).unwrap_err();
        assert!(error.contains("file:work.json"), "{error}");
        let lock = ProfileLock::acquire(&temp.base).unwrap();
        secrets.remove(&lock, &reference).unwrap();
        secrets
            .write_password(&lock, &reference, "hunter2")
            .unwrap();
        let file = temp.base.join("secrets").join("work.json");
        assert!(file.exists());
        assert_eq!(secrets.password(&reference).unwrap(), "hunter2");
        secrets.remove(&lock, &reference).unwrap();
        assert!(!file.exists());
    }

    /// A crashed write leaves `NAME.json.new`, which holds the secret in plain text: removing
    /// the account must not leave it behind.
    #[test]
    fn removing_a_secret_removes_a_leftover_staging_file_too() {
        let temp = Temp::new("staging-remove");
        let secrets = Secrets::new(&temp.base);
        let reference = Secrets::reference_for("work");
        let lock = ProfileLock::acquire(&temp.base).unwrap();
        secrets
            .write_password(&lock, &reference, "hunter2")
            .unwrap();
        let dir = temp.base.join("secrets");
        let file = dir.join("work.json");
        let staging = dir.join("work.json.new");
        fs::write(&staging, "{\"password\": \"leftover\"}").unwrap();
        assert!(file.exists() && staging.exists());

        secrets.remove(&lock, &reference).unwrap();
        assert!(!file.exists(), "the secret survived its removal");
        assert!(!staging.exists(), "the staging file outlived the account");
    }

    #[test]
    fn removing_when_only_a_staging_file_is_left_removes_it() {
        let temp = Temp::new("staging-only");
        let secrets = Secrets::new(&temp.base);
        let reference = Secrets::reference_for("work");
        let dir = temp.base.join("secrets");
        fs::create_dir_all(&dir).unwrap();
        let staging = dir.join("work.json.new");
        fs::write(&staging, "{\"refresh_token\": \"leftover\"}").unwrap();

        let lock = ProfileLock::acquire(&temp.base).unwrap();
        secrets.remove(&lock, &reference).unwrap();
        assert!(!staging.exists(), "the staging file survived the removal");
    }

    #[test]
    fn only_plain_file_references_are_accepted() {
        for good in ["file:work.json", "file:a", "file:work.2026.json"] {
            assert_eq!(
                Secrets::file_name(good),
                Ok(good.trim_start_matches("file:")),
                "{good}"
            );
        }
        for bad in [
            "",
            "work.json",
            "file:",
            "file:../escape.json",
            "file:sub/work.json",
            "file:/etc/passwd",
            "file:..",
            "file:a..b",
            "FILE:work.json",
        ] {
            assert!(
                Secrets::file_name(bad).is_err(),
                "{bad:?} should be refused"
            );
        }
    }

    #[test]
    fn every_operation_refuses_an_unusable_reference_before_touching_disk() {
        let temp = Temp::new("refuse");
        let secrets = Secrets::new(&temp.base);
        let lock = ProfileLock::acquire(&temp.base).unwrap();
        for bad in ["", "work.json", "file:../work.json", "file:sub/work.json"] {
            assert!(secrets.read(bad).is_err(), "{bad:?}");
            assert!(
                secrets
                    .write(&lock, bad, &json!({"password": "x"}))
                    .is_err(),
                "{bad:?}"
            );
            assert!(secrets.remove(&lock, bad).is_err(), "{bad:?}");
            assert!(secrets.password(bad).is_err(), "{bad:?}");
            assert!(secrets.google(bad).is_err(), "{bad:?}");
        }
        assert!(!temp.base.join("secrets").exists());
    }
}
