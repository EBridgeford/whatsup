//! The accounts file: who the profile syncs, kept beside the cache rather than in it.
//!
//! A profile is a cache and a feed ([`crate::Store`]); the accounts themselves live in
//! `accounts.json`, a small JSON file written atomically and readable without a database.
//! Nothing here reads accounts out of a database, old or new: a profile whose database was
//! replaced keeps its accounts because they were never in it.
//!
//! The file never holds a secret value, only the reference the secrets module turns into one.

use std::path::{Path, PathBuf};

use crate::Error;

/// The accounts file name inside a profile directory.
pub const ACCOUNTS_FILE: &str = "accounts.json";

/// The file's own mode: only its owner may read the account list.
const FILE_MODE: u32 = 0o600;

/// Which protocol an account speaks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AccountKind {
    Google,
    Caldav,
}

impl AccountKind {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountKind::Google => "google",
            AccountKind::Caldav => "caldav",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "google" => Some(AccountKind::Google),
            "caldav" => Some(AccountKind::Caldav),
            _ => None,
        }
    }
}

/// What this build may do with an account's calendars.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Read the account's calendars and events; never change anything upstream.
    ReadOnly,
    /// Read, and also create events upstream.
    Modify,
}

impl Access {
    pub fn as_str(self) -> &'static str {
        match self {
            Access::ReadOnly => "read-only",
            Access::Modify => "modify",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "read-only" => Some(Access::ReadOnly),
            "modify" => Some(Access::Modify),
            _ => None,
        }
    }
}

/// One configured account, as the accounts file holds it.
///
/// [`Account::secret`] is a reference — `file:<name>.json` — never the secret itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub kind: AccountKind,
    pub url: String,
    pub username: String,
    pub access: Access,
    pub secret: String,
}

/// The six fields every account carries, and no others.
const FIELDS: [&str; 6] = ["name", "kind", "url", "username", "access", "secret"];

/// Parse the accounts file's text.
///
/// The shape is exactly one object holding an `accounts` array of objects with the six fields of
/// [`Account`]. Unknown fields, a missing field, an unknown kind or access and a repeated name are
/// refused, each with one sentence saying what is wrong.
pub fn parse_accounts(text: &str) -> Result<Vec<Account>, String> {
    let root = serde_json::from_str::<serde_json::Value>(text)
        .map_err(|err| format!("the accounts file is not valid JSON: {err}"))?;
    let serde_json::Value::Object(mut root) = root else {
        return Err("the accounts file is not a JSON object with an \"accounts\" array".to_owned());
    };
    let list = root
        .remove("accounts")
        .ok_or_else(|| "the accounts file has no \"accounts\" array".to_owned())?;
    if let Some(key) = root.keys().next() {
        return Err(format!("the accounts file has an unknown field \"{key}\""));
    }
    let serde_json::Value::Array(items) = list else {
        return Err("the accounts file has no \"accounts\" array".to_owned());
    };

    let mut accounts: Vec<Account> = Vec::with_capacity(items.len());
    for (position, item) in items.into_iter().enumerate() {
        let index = position + 1;
        let serde_json::Value::Object(fields) = item else {
            return Err(format!(
                "the accounts file's entry {index} is not a JSON object"
            ));
        };
        if let Some(key) = fields.keys().find(|key| !FIELDS.contains(&key.as_str())) {
            return Err(format!(
                "the accounts file's entry {index} has an unknown field \"{key}\""
            ));
        }
        let name = text_field(&fields, index, "name")?;
        let kind = text_field(&fields, index, "kind")?;
        let url = text_field(&fields, index, "url")?;
        let username = text_field(&fields, index, "username")?;
        let access = text_field(&fields, index, "access")?;
        let secret = text_field(&fields, index, "secret")?;
        let kind = AccountKind::parse(&kind).ok_or_else(|| {
            format!(
                "the accounts file's account \"{name}\" has an unknown kind \"{kind}\" \
                 (expected \"google\" or \"caldav\")"
            )
        })?;
        let access = Access::parse(&access).ok_or_else(|| {
            format!(
                "the accounts file's account \"{name}\" has an unknown access \"{access}\" \
                 (expected \"read-only\" or \"modify\")"
            )
        })?;
        if accounts.iter().any(|existing| existing.name == name) {
            return Err(format!("the accounts file names two accounts \"{name}\""));
        }
        accounts.push(Account {
            name,
            kind,
            url,
            username,
            access,
            secret,
        });
    }
    Ok(accounts)
}

/// One string field of one entry, or the sentence saying why it is unusable.
fn text_field(
    fields: &serde_json::Map<String, serde_json::Value>,
    index: usize,
    field: &str,
) -> Result<String, String> {
    match fields.get(field) {
        Some(serde_json::Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(format!(
            "the accounts file's entry {index} has a \"{field}\" that is not a string"
        )),
        None => Err(format!(
            "the accounts file's entry {index} has no \"{field}\""
        )),
    }
}

/// Render accounts as the file's text: sorted by name, one account per object.
///
/// The output is deterministic, so an unchanged account list always writes the same bytes.
pub fn render_accounts(accounts: &[Account]) -> String {
    if accounts.is_empty() {
        return "{\n  \"accounts\": []\n}\n".to_owned();
    }
    let mut sorted = accounts.iter().collect::<Vec<_>>();
    sorted.sort_by(|left, right| left.name.cmp(&right.name));

    let mut out = String::from("{\n  \"accounts\": [");
    for (position, account) in sorted.iter().enumerate() {
        if position > 0 {
            out.push(',');
        }
        out.push_str("\n    {\n");
        for (index, (field, value)) in [
            ("name", account.name.as_str()),
            ("kind", account.kind.as_str()),
            ("url", account.url.as_str()),
            ("username", account.username.as_str()),
            ("access", account.access.as_str()),
            ("secret", account.secret.as_str()),
        ]
        .into_iter()
        .enumerate()
        {
            let comma = if index + 1 == FIELDS.len() { "" } else { "," };
            out.push_str(&format!(
                "      {}: {}{comma}\n",
                quote(field),
                quote(value)
            ));
        }
        out.push_str("    }");
    }
    out.push_str("\n  ]\n}\n");
    out
}

/// One JSON string literal.
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Read the profile's accounts, in file order.
///
/// A missing file means no accounts. This never creates the profile, the file or anything else,
/// and it never looks at the database. It takes no [`ProfileLock`]: every write replaces the
/// file with an atomic rename, so a reader sees the old list or the new one and nothing between.
pub fn load_accounts(profile: &Path) -> Result<Vec<Account>, Error> {
    let path = profile.join(ACCOUNTS_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(Error::Invalid(format!(
                "{}: the accounts file could not be read: {err}",
                path.display()
            )));
        }
    };
    parse_accounts(&text)
        .map_err(|sentence| Error::Invalid(format!("{}: {sentence}", path.display())))
}

/// Exclusive hold on a profile while its accounts file, grants file or a secret is changed.
///
/// The hold is an advisory lock on the profile directory itself, taken by the shell once per
/// command and passed down by reference. Nothing is created on disk for it and it lives as
/// long as this value: dropping it releases the lock.
///
/// A `flock`-style lock belongs to the open file, so acquiring a second `ProfileLock` for the
/// same profile in the same thread while holding one deadlocks. Whoever takes one hands it
/// down; nothing that receives a `&ProfileLock` acquires another.
#[derive(Debug)]
pub struct ProfileLock {
    /// The open profile directory that holds the lock. Closing it releases the lock, so it is
    /// kept for as long as this value lives.
    _dir: std::fs::File,
    /// The profile this hold is on.
    profile: PathBuf,
}

impl ProfileLock {
    /// Creates the profile directory (0700, via the existing `secure_profile_dir`) if needed,
    /// opens it and blocks until this process holds the exclusive lock. Released on drop.
    pub fn acquire(profile: &Path) -> Result<ProfileLock, Error> {
        crate::secure_profile_dir(profile).map_err(|err| {
            Error::Invalid(format!(
                "{}: the profile directory could not be created: {err}",
                profile.display()
            ))
        })?;
        let dir = std::fs::File::open(profile).map_err(|err| {
            Error::Invalid(format!(
                "{}: the profile directory could not be opened to lock it: {err}",
                profile.display()
            ))
        })?;
        dir.lock().map_err(|err| {
            Error::Invalid(format!(
                "{}: the profile directory could not be locked: {err}",
                profile.display()
            ))
        })?;
        Ok(ProfileLock {
            _dir: dir,
            profile: profile.to_path_buf(),
        })
    }

    /// The profile directory this hold is on.
    pub fn profile(&self) -> &Path {
        &self.profile
    }
}

/// Insert `account` into the locked profile's accounts, replacing the one of the same name.
///
/// The write is atomic (a fresh file is synced and renamed over the old one), the file is mode
/// 0600 and the profile directory is created, or is tightened, to 0700.
pub fn put_account(lock: &ProfileLock, account: &Account) -> Result<(), Error> {
    let profile = lock.profile();
    let mut accounts = load_accounts(profile)?;
    match accounts
        .iter_mut()
        .find(|existing| existing.name == account.name)
    {
        Some(existing) => *existing = account.clone(),
        None => accounts.push(account.clone()),
    }
    write_accounts(profile, &accounts)
}

/// Remove the account named `name` from the locked profile, returning what was there.
///
/// A name the file does not hold returns `None` and leaves the file untouched.
pub fn drop_account(lock: &ProfileLock, name: &str) -> Result<Option<Account>, Error> {
    let profile = lock.profile();
    let mut accounts = load_accounts(profile)?;
    let Some(position) = accounts.iter().position(|account| account.name == name) else {
        return Ok(None);
    };
    let removed = accounts.remove(position);
    write_accounts(profile, &accounts)?;
    Ok(Some(removed))
}

/// Render and atomically replace the accounts file.
fn write_accounts(profile: &Path, accounts: &[Account]) -> Result<(), Error> {
    let path = profile.join(ACCOUNTS_FILE);
    crate::secure_profile_dir(profile)
        .and_then(|()| write_atomically(&path, &render_accounts(accounts)))
        .map_err(|err| {
            Error::Invalid(format!(
                "{}: the accounts file could not be written: {err}",
                path.display()
            ))
        })
}

/// Write `text` to `path` through a synced 0600 sibling, then rename it into place.
///
/// A staging path that exists is removed first, never opened: `remove_file` does not follow a
/// symlink left there, so the write can never land in the file such a link points at.
fn write_atomically(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

    let mut temp_name = path.as_os_str().to_owned();
    temp_name.push(".new");
    let temp = PathBuf::from(temp_name);
    let outcome = (|| -> std::io::Result<()> {
        match std::fs::remove_file(&temp) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(FILE_MODE)
            .open(&temp)?;
        file.set_permissions(std::fs::Permissions::from_mode(FILE_MODE))?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        crate::sync_parent_dir(path)
    })();
    if outcome.is_err() {
        std::fs::remove_file(&temp).ok();
    }
    outcome
}
