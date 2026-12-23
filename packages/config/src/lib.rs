#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! Locating, loading, and saving the `bslackin` configuration.
//!
//! Resolution order for the file path:
//! 1. `BSLACKIN_CONFIG` (a file path)
//! 2. `BSLACKIN_CONFIG_DIR/config.toml`
//! 3. `$XDG_CONFIG_HOME/bslackin/config.toml`, else `~/.config/bslackin/config.toml`

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

pub use bslackin_config_models::*;

/// A configuration error.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The file could not be read or written.
    #[error("{path}: {source}")]
    Io {
        /// The path.
        path: PathBuf,
        /// The cause.
        #[source]
        source: io::Error,
    },
    /// The file is not valid TOML for this schema.
    #[error("{path}: {source}")]
    Parse {
        /// The path.
        path: PathBuf,
        /// The cause.
        #[source]
        source: toml::de::Error,
    },
    /// Serialization failed.
    #[error("cannot serialize configuration: {0}")]
    Serialize(#[from] toml::ser::Error),
    /// No usable configuration directory.
    #[error("cannot determine a configuration directory; set BSLACKIN_CONFIG_DIR")]
    NoConfigDir,
}

/// The configuration directory (holds `config.toml` and the vault).
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if no directory can be determined
pub fn config_dir() -> Result<PathBuf, ConfigError> {
    if let Some(dir) = std::env::var_os("BSLACKIN_CONFIG_DIR") {
        return Ok(PathBuf::from(dir));
    }
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        return Ok(PathBuf::from(xdg).join("bslackin"));
    }
    dirs::home_dir()
        .map(|d| d.join(".config").join("bslackin"))
        .ok_or(ConfigError::NoConfigDir)
}

/// The configuration file path.
///
/// # Errors
///
/// * [`ConfigError::NoConfigDir`] if no directory can be determined
pub fn config_path() -> Result<PathBuf, ConfigError> {
    if let Some(file) = std::env::var_os("BSLACKIN_CONFIG") {
        return Ok(PathBuf::from(file));
    }
    Ok(config_dir()?.join("config.toml"))
}

/// Metadata cache: users and channels, never messages.
#[must_use]
pub fn cache_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("BSLACKIN_CACHE_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    dirs::cache_dir().map(|d| d.join("bslackin"))
}

/// Where UI state and logs live: `BSLACKIN_STATE_DIR`, else
/// `$XDG_STATE_HOME/bslackin`, else `~/.local/state/bslackin`.
#[must_use]
pub fn state_dir() -> Option<PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
    if let Some(dir) = set("BSLACKIN_STATE_DIR") {
        return Some(PathBuf::from(dir));
    }
    set("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|home| home.join(".local/state")))
        .map(|dir| dir.join("bslackin"))
}

/// Load the configuration at the default path (missing file = empty config).
///
/// # Errors
///
/// * [`ConfigError`] if the file exists but cannot be read or parsed
pub fn load() -> Result<Config, ConfigError> {
    load_from(&config_path()?)
}

/// Load from a specific path (missing file = empty config).
///
/// # Errors
///
/// * [`ConfigError`] if the file exists but cannot be read or parsed
pub fn load_from(path: &Path) -> Result<Config, ConfigError> {
    match fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(source) => Err(ConfigError::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Save to the default path (atomically).
///
/// # Errors
///
/// * [`ConfigError`] if the file cannot be written
pub fn save(config: &Config) -> Result<PathBuf, ConfigError> {
    let path = config_path()?;
    save_to(config, &path)?;
    Ok(path)
}

/// Save to a specific path: write a temp file, then rename.
///
/// # Errors
///
/// * [`ConfigError`] if the file cannot be written
pub fn save_to(config: &Config, path: &Path) -> Result<(), ConfigError> {
    let io_err = |source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io_err)?;
    }
    let text = format!(
        "# bslackin configuration. Secrets are never stored here.\n{}",
        toml::to_string_pretty(config)?
    );
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, text).map_err(io_err)?;
    fs::rename(&tmp, path).map_err(io_err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_empty_and_save_round_trips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/config.toml");
        assert_eq!(load_from(&path).unwrap(), Config::default());
        let mut config = Config::default();
        config.profiles.insert("work".into(), Profile::default());
        save_to(&config, &path).unwrap();
        assert_eq!(load_from(&path).unwrap(), config);
    }

    #[test]
    fn parse_errors_name_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "profiles = 3").unwrap();
        let err = load_from(&path).unwrap_err().to_string();
        assert!(err.contains("config.toml"), "{err}");
    }
}
