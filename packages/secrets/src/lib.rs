#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Secret storage for `bslackin` profiles.
//!
//! Each profile stores its user token, and optionally an app-level token and a
//! team hub's token, in one backend:
//!
//! * [`KeychainStore`]: the OS credential store (service `bslackin`,
//!   account `<profile>/<kind>`).
//! * [`VaultStore`]: an application-owned sshenv vault (age encryption with
//!   an SSH identity, optionally device-sealed).
//! * [`EnvStore`]: read-only environment variables, for CI.
//! * [`MemoryStore`]: in-memory, for tests.
//!
//! Secrets are returned as [`Secret`] (zeroized on drop, redacted `Debug`).

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Mutex, PoisonError};

use bslackin_config_models::SecretBackend;
use zeroize::Zeroizing;

/// Keychain service name.
pub const SERVICE: &str = "bslackin";

/// Which secret of a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum SecretKind {
    /// The user token: JSON from sign-in, or a bare `xoxp-` token.
    User,
    /// The app-level token (`xapp-`), for live events.
    App,
    /// What a team hub knows this computer by.
    Hub,
}

impl SecretKind {
    /// Every kind.
    pub const ALL: [Self; 3] = [Self::User, Self::App, Self::Hub];

    /// Stable storage name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::User => "user-token",
            Self::App => "app-token",
            Self::Hub => "hub-token",
        }
    }

    /// Environment variable consulted by [`EnvStore`].
    #[must_use]
    pub const fn env_var(self) -> &'static str {
        match self {
            Self::User => "BSLACKIN_USER_TOKEN",
            Self::App => "BSLACKIN_APP_TOKEN",
            Self::Hub => "BSLACKIN_HUB_TOKEN",
        }
    }
}

/// A secret value: zeroized on drop, never printed.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Wrap a value.
    #[must_use]
    pub fn new(value: impl Into<String>) -> Self {
        Self(Zeroizing::new(value.into()))
    }

    /// Expose the value. Never log it.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// A secret-store failure.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The OS keychain failed.
    #[error("keychain error: {0}")]
    Keychain(String),
    /// The sshenv vault failed.
    #[error("vault error: {0}")]
    Vault(String),
    /// The backend is read-only.
    #[error("the {0} secret store is read-only")]
    ReadOnly(&'static str),
}

/// A place to keep profile secrets.
pub trait SecretStore: Send + Sync {
    /// The backend's label.
    fn label(&self) -> &'static str;

    /// Read a secret.
    ///
    /// # Errors
    ///
    /// * [`SecretError`] if the backend fails (a missing secret is `Ok(None)`)
    fn get(&self, profile: &str, kind: SecretKind) -> Result<Option<Secret>, SecretError>;

    /// Store a secret.
    ///
    /// # Errors
    ///
    /// * [`SecretError`] if the backend fails or is read-only
    fn set(&self, profile: &str, kind: SecretKind, value: &Secret) -> Result<(), SecretError>;

    /// Delete a secret; returns whether it existed.
    ///
    /// # Errors
    ///
    /// * [`SecretError`] if the backend fails or is read-only
    fn delete(&self, profile: &str, kind: SecretKind) -> Result<bool, SecretError>;

    /// Delete every secret of a profile.
    ///
    /// # Errors
    ///
    /// * [`SecretError`] if the backend fails or is read-only
    fn delete_profile(&self, profile: &str) -> Result<(), SecretError> {
        for kind in SecretKind::ALL {
            self.delete(profile, kind)?;
        }
        Ok(())
    }
}

/// Open the store for a backend. `config_dir` hosts the vault file.
#[must_use]
pub fn open(
    backend: SecretBackend,
    config_dir: &std::path::Path,
) -> std::sync::Arc<dyn SecretStore> {
    match backend {
        SecretBackend::Keychain => std::sync::Arc::new(KeychainStore),
        SecretBackend::Vault => std::sync::Arc::new(VaultStore::new(config_dir.join("vault"))),
        SecretBackend::Env => std::sync::Arc::new(EnvStore),
    }
}

/// The OS credential store.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeychainStore;

impl KeychainStore {
    fn entry(profile: &str, kind: SecretKind) -> Result<keyring::Entry, SecretError> {
        keyring::Entry::new(SERVICE, &format!("{profile}/{}", kind.name()))
            .map_err(|e| SecretError::Keychain(e.to_string()))
    }
}

impl SecretStore for KeychainStore {
    fn label(&self) -> &'static str {
        "OS keychain"
    }

    fn get(&self, profile: &str, kind: SecretKind) -> Result<Option<Secret>, SecretError> {
        match Self::entry(profile, kind)?.get_password() {
            Ok(value) => Ok(Some(Secret::new(value))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(SecretError::Keychain(e.to_string())),
        }
    }

    fn set(&self, profile: &str, kind: SecretKind, value: &Secret) -> Result<(), SecretError> {
        Self::entry(profile, kind)?
            .set_password(value.expose())
            .map_err(|e| SecretError::Keychain(e.to_string()))
    }

    fn delete(&self, profile: &str, kind: SecretKind) -> Result<bool, SecretError> {
        match Self::entry(profile, kind)?.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::Error::NoEntry) => Ok(false),
            Err(e) => Err(SecretError::Keychain(e.to_string())),
        }
    }
}

/// An application-owned sshenv vault.
pub struct VaultStore {
    vault: sshenv_vault::app::AppVault,
}

impl fmt::Debug for VaultStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VaultStore")
            .field("path", &self.vault.path())
            .finish()
    }
}

impl VaultStore {
    /// A vault at `path` (created on first write), device-sealed when the
    /// platform supports it.
    #[must_use]
    pub fn new(path: PathBuf) -> Self {
        use sshenv_vault::app::{
            AppDeviceSealOptions, AppDeviceSealPolicy, AppVault, AppVaultConfig,
        };
        let seal = AppDeviceSealOptions::from_settings(
            AppDeviceSealPolicy::Preferred,
            None,
            None,
            None,
            None,
        );
        Self {
            vault: AppVault::new(AppVaultConfig::new(SERVICE, path).with_device_seal(seal)),
        }
    }
}

fn vault_err(e: impl fmt::Display) -> SecretError {
    SecretError::Vault(e.to_string())
}

impl SecretStore for VaultStore {
    fn label(&self) -> &'static str {
        "sshenv vault"
    }

    fn get(&self, profile: &str, kind: SecretKind) -> Result<Option<Secret>, SecretError> {
        Ok(self
            .vault
            .get(profile, kind.name())
            .map_err(vault_err)?
            .map(|v| Secret::new(v.as_str())))
    }

    fn set(&self, profile: &str, kind: SecretKind, value: &Secret) -> Result<(), SecretError> {
        self.vault
            .set(
                profile,
                kind.name(),
                Zeroizing::new(value.expose().to_owned()),
            )
            .map(|_| ())
            .map_err(vault_err)
    }

    fn delete(&self, profile: &str, kind: SecretKind) -> Result<bool, SecretError> {
        self.vault.unset(profile, kind.name()).map_err(vault_err)
    }
}

/// Read-only environment variables.
#[derive(Debug, Clone, Copy, Default)]
pub struct EnvStore;

impl SecretStore for EnvStore {
    fn label(&self) -> &'static str {
        "environment"
    }

    fn get(&self, _profile: &str, kind: SecretKind) -> Result<Option<Secret>, SecretError> {
        Ok(std::env::var(kind.env_var())
            .ok()
            .filter(|v| !v.is_empty())
            .map(Secret::new))
    }

    fn set(&self, _profile: &str, _kind: SecretKind, _value: &Secret) -> Result<(), SecretError> {
        Err(SecretError::ReadOnly("environment"))
    }

    fn delete(&self, _profile: &str, _kind: SecretKind) -> Result<bool, SecretError> {
        Err(SecretError::ReadOnly("environment"))
    }
}

/// In-memory secrets (tests).
#[derive(Debug, Default)]
pub struct MemoryStore {
    values: Mutex<BTreeMap<(String, SecretKind), Secret>>,
}

impl SecretStore for MemoryStore {
    fn label(&self) -> &'static str {
        "memory"
    }

    fn get(&self, profile: &str, kind: SecretKind) -> Result<Option<Secret>, SecretError> {
        Ok(self
            .values
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&(profile.to_owned(), kind))
            .cloned())
    }

    fn set(&self, profile: &str, kind: SecretKind, value: &Secret) -> Result<(), SecretError> {
        self.values
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert((profile.to_owned(), kind), value.clone());
        Ok(())
    }

    fn delete(&self, profile: &str, kind: SecretKind) -> Result<bool, SecretError> {
        Ok(self
            .values
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&(profile.to_owned(), kind))
            .is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let store = MemoryStore::default();
        assert!(store.get("p", SecretKind::User).unwrap().is_none());
        store.set("p", SecretKind::User, &Secret::new("k")).unwrap();
        assert_eq!(
            store.get("p", SecretKind::User).unwrap().unwrap().expose(),
            "k"
        );
        store.delete_profile("p").unwrap();
        assert!(store.get("p", SecretKind::User).unwrap().is_none());
    }

    #[test]
    fn secret_debug_redacted() {
        assert!(!format!("{:?}", Secret::new("hunter2")).contains("hunter2"));
    }

    #[test]
    fn env_store_is_read_only() {
        assert!(
            EnvStore
                .set("p", SecretKind::User, &Secret::new("x"))
                .is_err()
        );
    }
}
