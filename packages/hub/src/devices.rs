//! The computers a team hub lets in.

use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::{HubError, hash, random};

/// One computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    /// A short name for revoking it.
    pub id: String,
    /// Whose it is.
    pub user: String,
    /// Unix time.
    pub since: u64,
    /// SHA-256 of its token; the token itself is not kept.
    hash: String,
}

/// The file that lists them. Read anew each time, so that revoking works from
/// another process while the hub runs.
#[derive(Debug, Clone)]
pub struct Devices {
    path: PathBuf,
}

impl Devices {
    /// The list in `directory`.
    #[must_use]
    pub fn new(directory: &Path) -> Self {
        Self {
            path: directory.join("devices.json"),
        }
    }

    /// Every computer.
    ///
    /// # Errors
    ///
    /// * [`HubError::Io`] if the file cannot be read
    pub fn list(&self) -> Result<Vec<Device>, HubError> {
        match std::fs::read(&self.path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|e| HubError::Io(format!("{}: {e}", self.path.display()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(self.failed(&e)),
        }
    }

    /// Let a computer of `user` in; returns it and its token.
    ///
    /// # Errors
    ///
    /// * [`HubError::Io`] if the file cannot be written
    pub fn add(&self, user: &str) -> Result<(Device, String), HubError> {
        let token = random()?;
        let hash = hash(&token);
        let device = Device {
            id: hash
                .chars()
                .filter(char::is_ascii_alphanumeric)
                .take(8)
                .collect(),
            user: user.to_owned(),
            since: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
            hash,
        };
        self.change(|devices| devices.push(device.clone()))?;
        Ok((device, token))
    }

    /// The computer a token belongs to.
    ///
    /// # Errors
    ///
    /// * As [`Devices::list`]
    pub fn find(&self, token: &str) -> Result<Option<Device>, HubError> {
        let hash = hash(token);
        Ok(self.list()?.into_iter().find(|d| d.hash == hash))
    }

    /// Whether `device` is still let in.
    ///
    /// # Errors
    ///
    /// * As [`Devices::list`]
    pub fn has(&self, device: &Device) -> Result<bool, HubError> {
        Ok(self.list()?.contains(device))
    }

    /// Shut out a computer by its ID, or all of a person's by theirs. Returns
    /// how many.
    ///
    /// # Errors
    ///
    /// * [`HubError::Io`] if the file cannot be written
    pub fn revoke(&self, id: &str) -> Result<usize, HubError> {
        let mut gone = 0;
        self.change(|devices| {
            let before = devices.len();
            devices.retain(|d| d.id != id && d.user != id);
            gone = before - devices.len();
        })?;
        Ok(gone)
    }

    fn change(&self, change: impl FnOnce(&mut Vec<Device>)) -> Result<(), HubError> {
        let failed = |e: std::io::Error| self.failed(&e);
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(failed)?;
        }
        // Held until the end, against another process changing it too.
        let lock = File::create(self.path.with_extension("lock")).map_err(failed)?;
        lock.lock().map_err(failed)?;
        let mut devices = self.list()?;
        change(&mut devices);
        let text = serde_json::to_vec_pretty(&devices).map_err(|e| HubError::Io(e.to_string()))?;
        write_private(&self.path, &text).map_err(failed)
    }

    fn failed(&self, error: &std::io::Error) -> HubError {
        HubError::Io(format!("{}: {error}", self.path.display()))
    }
}

/// Replace a file with one only its owner can read.
///
/// # Errors
///
/// * If it cannot be written
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let partial = path.with_extension("partial");
    let _ = std::fs::remove_file(&partial);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&partial)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&partial, path)
}
