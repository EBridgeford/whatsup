//! Account secrets on disk: one JSON file per account under <profile>/secrets.
//!
//! The directory is mode 0700 and each file is mode 0600, written to a temporary name
//! and renamed into place so a reader never sees a half-written file.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// What a Google account needs to refresh its access token.
pub struct GoogleSecret {
    pub client_id: String,
    pub client_secret: String,
    pub refresh_token: String,
}

/// The secret directory of one profile.
pub struct Secrets {
    dir: PathBuf,
}

impl Secrets {
    pub fn new(profile: &Path) -> Secrets {
        Secrets {
            dir: profile.join("secrets"),
        }
    }

    fn path(&self, account: &str) -> PathBuf {
        self.dir.join(format!("{account}.json"))
    }

    /// The parsed secret of one account.
    pub fn read(&self, account: &str) -> Result<Value, String> {
        let path = self.path(account);
        let text = fs::read_to_string(&path)
            .map_err(|error| format!("cannot read {}: {error}", path.display()))?;
        serde_json::from_str(&text)
            .map_err(|error| format!("{} is not readable JSON: {error}", path.display()))
    }

    /// Writes one account's secret atomically, mode 0600 in a mode 0700 directory.
    pub fn write(&self, account: &str, value: &Value) -> Result<(), String> {
        fs::create_dir_all(&self.dir)
            .map_err(|error| format!("cannot create {}: {error}", self.dir.display()))?;
        fs::set_permissions(&self.dir, fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("cannot lock down {}: {error}", self.dir.display()))?;
        let target = self.path(account);
        let mut temporary = target.clone().into_os_string();
        temporary.push(".new");
        let temporary = PathBuf::from(temporary);
        match fs::remove_file(&temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!("cannot replace {}: {error}", temporary.display()));
            }
        }
        let text = serde_json::to_string_pretty(value)
            .map_err(|error| format!("cannot encode the secret for {account}: {error}"))?;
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
            .map_err(|error| format!("cannot install {}: {error}", target.display()))
    }

    /// Removes one account's secret, if there is one.
    pub fn remove(&self, account: &str) -> Result<(), String> {
        let path = self.path(account);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
        }
    }

    pub fn google(&self, account: &str) -> Result<GoogleSecret, String> {
        let value = self.read(account)?;
        Ok(GoogleSecret {
            client_id: field(&value, "client_id", account)?,
            client_secret: field(&value, "client_secret", account)?,
            refresh_token: field(&value, "refresh_token", account)?,
        })
    }

    pub fn write_google(&self, account: &str, secret: &GoogleSecret) -> Result<(), String> {
        self.write(
            account,
            &json!({
                "client_id": secret.client_id,
                "client_secret": secret.client_secret,
                "refresh_token": secret.refresh_token,
            }),
        )
    }

    /// Replaces the refresh token of a Google account, keeping the client credentials.
    pub fn update_google_refresh_token(
        &self,
        account: &str,
        refresh_token: &str,
    ) -> Result<(), String> {
        let mut secret = self.google(account)?;
        secret.refresh_token = refresh_token.to_owned();
        self.write_google(account, &secret)
    }

    pub fn password(&self, account: &str) -> Result<String, String> {
        field(&self.read(account)?, "password", account)
    }

    pub fn write_password(&self, account: &str, password: &str) -> Result<(), String> {
        self.write(account, &json!({"password": password}))
    }
}

fn field(value: &Value, name: &str, account: &str) -> Result<String, String> {
    value
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| {
            format!(
                "the secret for {account} has no usable {name}; run `whatsup account add` again"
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
    fn a_google_secret_round_trips_with_the_documented_modes() {
        let temp = Temp::new("google");
        let secrets = Secrets::new(&temp.base);
        secrets
            .write_google(
                "work",
                &GoogleSecret {
                    client_id: "id.apps.example.com".to_owned(),
                    client_secret: "client-secret".to_owned(),
                    refresh_token: "rt-1".to_owned(),
                },
            )
            .unwrap();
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
        let secret = secrets.google("work").unwrap();
        assert_eq!(secret.client_id, "id.apps.example.com");
        assert_eq!(secret.client_secret, "client-secret");
        assert_eq!(secret.refresh_token, "rt-1");

        secrets.update_google_refresh_token("work", "rt-2").unwrap();
        let secret = secrets.google("work").unwrap();
        assert_eq!(secret.refresh_token, "rt-2");
        assert_eq!(secret.client_secret, "client-secret");

        // The temporary name is gone after the rename.
        assert!(!dir.join("work.json.new").exists());
    }

    #[test]
    fn a_missing_secret_is_a_sentence_and_removal_is_idempotent() {
        let temp = Temp::new("missing");
        let secrets = Secrets::new(&temp.base);
        assert!(!temp.base.join("secrets").join("work.json").exists());
        let error = secrets.password("work").unwrap_err();
        assert!(error.contains("work"), "{error}");
        secrets.remove("work").unwrap();
        secrets.write_password("personal", "hunter2").unwrap();
        let file = temp.base.join("secrets").join("personal.json");
        assert!(file.exists());
        assert_eq!(secrets.password("personal").unwrap(), "hunter2");
        secrets.remove("personal").unwrap();
        assert!(!file.exists());
    }
}
