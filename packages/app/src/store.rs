//! What the TUI remembers between runs: layout, theme, and per profile the
//! favorites and recent conversations. Never messages or drafts.

use std::collections::BTreeMap;
use std::path::PathBuf;

use bmux_tui_components::panel_layout::PanelSnapshot;
use serde::{Deserialize, Serialize};

use crate::panes::PaneId;

/// The state file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct StateFile {
    /// Theme chosen in the app.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
    /// The assistant's model, as `provider/model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The hint about live updates was shown.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub live_hint: bool,
    /// Per profile.
    pub profiles: BTreeMap<String, Remembered>,
    /// The panes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layout: Option<PanelSnapshot<PaneId>>,
}

/// One profile's.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Remembered {
    /// Conversations pinned in the sidebar.
    pub favorites: Vec<String>,
    /// Conversations opened lately, newest first.
    pub recent: Vec<String>,
}

/// The state file and its contents.
#[derive(Debug, Default)]
pub struct Store {
    path: Option<PathBuf>,
    /// The contents.
    pub file: StateFile,
}

impl Store {
    /// Read `path` (nothing is remembered without one, as in tests).
    #[must_use]
    pub fn open(path: Option<PathBuf>) -> Self {
        let file = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .and_then(|text| toml::from_str(&text).ok())
            .unwrap_or_default();
        Self { path, file }
    }

    /// Change and save the file (best effort).
    pub fn change(&mut self, change: impl FnOnce(&mut StateFile)) {
        change(&mut self.file);
        let Some(path) = &self.path else { return };
        let written = toml::to_string(&self.file)
            .map_err(std::io::Error::other)
            .and_then(|text| {
                if let Some(directory) = path.parent() {
                    std::fs::create_dir_all(directory)?;
                }
                // Another bslackin may be reading it.
                let partial = path.with_extension("partial");
                std::fs::write(&partial, text)?;
                std::fs::rename(&partial, path)
            });
        if let Err(e) = written {
            log::warn!("cannot save {}: {e}", path.display());
        }
    }
}
