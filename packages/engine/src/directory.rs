//! The metadata cache: who and what exists, never messages.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;

use bslackin_client::models::{Conversation, Identity, User};
use serde::{Deserialize, Serialize};

use crate::text::Names;

/// Bump when the format changes; older caches are discarded.
const VERSION: u32 = 1;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Directory {
    version: u32,
    pub me: Option<Identity>,
    pub users: BTreeMap<String, User>,
    /// When the full list was read (Unix time).
    pub users_at: i64,
    /// Conversations the user is in.
    pub conversations: BTreeMap<String, Conversation>,
    pub conversations_at: i64,
    /// Other conversations that were looked up.
    pub others: BTreeMap<String, Conversation>,
}

impl Directory {
    pub fn load(path: &Path) -> Self {
        std::fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Self>(&bytes).ok())
            .filter(|directory| directory.version == VERSION)
            .unwrap_or_default()
    }

    /// Save for the owner's eyes only. Failing costs only speed.
    pub fn save(&mut self, path: &Path) {
        self.version = VERSION;
        if let Err(e) = self.try_save(path) {
            log::warn!("cannot save the cache {}: {e}", path.display());
        }
    }

    fn try_save(&self, path: &Path) -> std::io::Result<()> {
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        // A name of its own, so concurrent processes never share one.
        let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let mut file = options.open(&temporary)?;
        file.write_all(&serde_json::to_vec(self)?)?;
        std::fs::rename(&temporary, path)
    }

    pub fn conversation(&self, id: &str) -> Option<&Conversation> {
        self.conversations.get(id).or_else(|| self.others.get(id))
    }

    pub fn by_name(&self, name: &str) -> Option<&Conversation> {
        self.conversations
            .values()
            .chain(self.others.values())
            .find(|c| c.name.as_deref() == Some(name))
    }

    pub fn dm_with(&self, user: &str) -> Option<&Conversation> {
        self.conversations
            .values()
            .chain(self.others.values())
            .find(|c| c.is_im && c.user.as_deref() == Some(user))
    }

    /// `#name` or `@handle`.
    pub fn label(&self, conversation: &Conversation) -> String {
        if conversation.is_im {
            let user = conversation.user.as_deref().unwrap_or(&conversation.id);
            return format!("@{}", self.handle(user));
        }
        conversation
            .name
            .as_ref()
            .map_or_else(|| conversation.id.clone(), |name| format!("#{name}"))
    }

    /// The label of a conversation ID, or the ID itself.
    pub fn label_of(&self, id: &str) -> String {
        self.conversation(id)
            .map_or_else(|| id.to_owned(), |c| self.label(c))
    }

    /// A person's handle, or their ID when unknown.
    pub fn handle(&self, id: &str) -> String {
        self.users
            .get(id)
            .map_or_else(|| id.to_owned(), |u| u.name.clone())
    }
}

impl Names for Directory {
    fn user(&self, id: &str) -> Option<String> {
        self.users.get(id).map(|u| u.label().to_owned())
    }

    fn channel(&self, id: &str) -> Option<String> {
        self.conversation(id).and_then(|c| c.name.clone())
    }
}
