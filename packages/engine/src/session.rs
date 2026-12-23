//! A signed-in profile.

use std::path::PathBuf;
use std::sync::Arc;

use bslackin_client::models::{Identity, Message, User};
use bslackin_client::{SLACK_API, SlackClient};
use bslackin_config::{Config, Policy, Profile, SecretBackend};
use bslackin_secrets::{SecretKind, SecretStore};
use sha2::{Digest as _, Sha256};
use tokio::sync::{Mutex, MutexGuard};

use crate::auth::{ProfileToken, StoredToken};
use crate::directory::Directory;
use crate::{EngineError, MessageAt, Place, Target, now, text, view};

/// How long the lists of people and conversations are trusted.
const USERS_TTL: i64 = 24 * 3600;
const CONVERSATIONS_TTL: i64 = 3600;
/// A name that is not found refreshes lists older than this.
const RETRY_AFTER: i64 = 60;
/// Unknown authors looked up one by one per read.
const MAX_LOOKUPS: usize = 20;
pub const ALL_TYPES: &str = "public_channel,private_channel,mpim,im";

/// Who is asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Caller {
    /// A program or script: the write policy applies.
    Headless,
    /// A person who confirms writes on screen (the TUI).
    Interactive,
}

/// Where bslackin keeps files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Configuration and the vault.
    pub config: PathBuf,
    /// The metadata cache and locks.
    pub cache: PathBuf,
}

impl Paths {
    /// The standard places.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Config`] if there is no home directory
    pub fn standard() -> Result<Self, EngineError> {
        let config = bslackin_config::config_dir()?;
        Ok(Self {
            cache: bslackin_config::cache_dir().unwrap_or_else(|| config.join("cache")),
            config,
        })
    }

    pub(crate) fn directory(&self, key: &str) -> PathBuf {
        self.cache.join(format!("{key}.json"))
    }

    /// Where the process holding the live connection says how to share it.
    pub(crate) fn hub(&self, key: &str) -> PathBuf {
        self.cache.join(format!("{key}.hub"))
    }

    pub(crate) fn lock(&self, key: &str) -> PathBuf {
        self.cache.join(format!("{key}.lock"))
    }
}

/// How to open a session.
#[derive(Debug, Clone)]
pub struct SessionOptions {
    /// The profile; `None` for the default.
    pub profile: Option<String>,
    /// Who is asking.
    pub caller: Caller,
    /// Files.
    pub paths: Paths,
    /// API root.
    pub base: String,
}

impl SessionOptions {
    /// Slack itself, for a headless caller.
    #[must_use]
    pub fn new(paths: Paths) -> Self {
        Self {
            profile: None,
            caller: Caller::Headless,
            paths,
            base: SLACK_API.to_owned(),
        }
    }

    /// As [`SessionOptions::new`], with the standard paths. Tests point it at
    /// a fake Slack on this machine with `BSLACKIN_API_URL`; any other address
    /// is refused, since the token would go there.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Config`] if there is no home directory
    /// * [`EngineError::Invalid`] if the address is not on this machine
    pub fn standard() -> Result<Self, EngineError> {
        let mut options = Self::new(Paths::standard()?);
        if let Ok(url) = std::env::var("BSLACKIN_API_URL") {
            if !is_local_api(&url) {
                return Err(EngineError::Invalid(
                    "BSLACKIN_API_URL is for tests and must be http://127.0.0.1:<port>/api"
                        .to_owned(),
                ));
            }
            options.base = url;
        }
        Ok(options)
    }
}

fn is_local_api(url: &str) -> bool {
    url.strip_prefix("http://127.0.0.1:")
        .and_then(|rest| rest.strip_suffix("/api"))
        .is_some_and(|port| port.parse::<u16>().is_ok())
}

/// A signed-in profile.
pub struct Session {
    pub(crate) client: SlackClient,
    pub(crate) paths: Paths,
    pub(crate) base: String,
    pub(crate) policy: Policy,
    pub(crate) caller: Caller,
    pub(crate) hub: Option<String>,
    name: String,
    pub(crate) store: Arc<dyn SecretStore>,
    cache: PathBuf,
    directory: Mutex<Directory>,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("profile", &self.name)
            .finish_non_exhaustive()
    }
}

fn hash(text: &str) -> String {
    use std::fmt::Write as _;
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().take(6).fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

/// A file-name-safe key that differs for every distinct input.
pub fn key(text: &str) -> String {
    let safe: String = text
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .take(40)
        .collect();
    format!("{safe}-{}", hash(text))
}

impl Session {
    /// Open a profile. Without one, `BSLACKIN_USER_TOKEN` is used, read-only.
    ///
    /// # Errors
    ///
    /// * [`EngineError::NotSignedIn`] if there is no profile or token
    /// * [`EngineError`] if the secret store fails
    pub fn open(config: &Config, options: &SessionOptions) -> Result<Self, EngineError> {
        let environment = Profile {
            secret_store: SecretBackend::Env,
            ..Profile::default()
        };
        let (name, profile) = match config.resolve_profile(options.profile.as_deref()) {
            Some(found) => found,
            None if options.profile.is_none() && config.profiles.is_empty() => {
                ("environment", &environment)
            }
            None => {
                return Err(EngineError::NotSignedIn(
                    options.profile.as_ref().map_or_else(
                        || "several profiles exist; choose one with --profile".to_owned(),
                        |name| format!("no profile named `{name}`; see `bslackin profile list`"),
                    ),
                ));
            }
        };
        let store = bslackin_secrets::open(profile.secret_store, &options.paths.config);
        let name = name.to_owned();
        Self::with_store(&name, profile, store, options.clone())
    }

    /// Open a profile whose tokens are in `store`.
    ///
    /// # Errors
    ///
    /// * As [`Session::open`]
    pub fn with_store(
        name: &str,
        profile: &Profile,
        store: Arc<dyn SecretStore>,
        options: SessionOptions,
    ) -> Result<Self, EngineError> {
        let secret = store.get(name, SecretKind::User)?.ok_or_else(|| {
            EngineError::NotSignedIn("not signed in; run `bslackin login`".to_owned())
        })?;
        let token = StoredToken::parse(secret.expose());
        // A token from the environment may belong to a different account on
        // every run, so it gets a cache of its own.
        let cache_key = if profile.secret_store == SecretBackend::Env {
            format!("environment-{}", hash(&token.access_token))
        } else {
            key(name)
        };
        let cache = options.paths.directory(&cache_key);
        let tokens = ProfileToken {
            store: Arc::clone(&store),
            profile: name.to_owned(),
            client_id: profile.client_id.clone(),
            base: options.base.clone(),
            lock: options.paths.lock(&key(name)),
            current: Mutex::new(token),
        };
        Ok(Self {
            client: SlackClient::new(&options.base, Arc::new(tokens))?,
            directory: Mutex::new(Directory::load(&cache)),
            cache,
            store,
            name: name.to_owned(),
            policy: profile.policy.clone(),
            hub: profile.hub.clone(),
            caller: options.caller,
            base: options.base,
            paths: options.paths,
        })
    }

    /// The profile's name.
    #[must_use]
    pub fn profile(&self) -> &str {
        &self.name
    }

    /// The write policy.
    #[must_use]
    pub const fn policy(&self) -> &Policy {
        &self.policy
    }

    /// The app-level token, for live events.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Secret`] if the store fails
    pub fn app_token(&self) -> Result<Option<bslackin_secrets::Secret>, EngineError> {
        Ok(self.store.get(&self.name, SecretKind::App)?)
    }

    /// Whether live updates are set up, as opposed to polling.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.hub.is_some() || !matches!(self.app_token(), Ok(None))
    }

    /// Ask Slack who is signed in.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack refuses
    pub async fn whoami(&self) -> Result<Identity, EngineError> {
        let identity = self.client.identity().await?;
        let mut directory = self.directory.lock().await;
        if directory.me.as_ref() != Some(&identity) {
            directory.me = Some(identity.clone());
            directory.save(&self.cache);
        }
        drop(directory);
        Ok(identity)
    }

    /// Revoke the token at Slack.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack refuses
    pub async fn revoke(&self) -> Result<(), EngineError> {
        Ok(self.client.revoke().await?)
    }

    /// Who is signed in, from the cache when known.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack refuses
    pub async fn me(&self) -> Result<Identity, EngineError> {
        let known = self.directory.lock().await.me.clone();
        match known {
            Some(identity) => Ok(identity),
            None => self.whoami().await,
        }
    }

    pub(crate) async fn users(
        &self,
        max_age: i64,
    ) -> Result<MutexGuard<'_, Directory>, EngineError> {
        let mut directory = self.directory.lock().await;
        if now() - directory.users_at > max_age {
            let users = self.client.users().await?;
            directory.users = users.into_iter().map(|u| (u.id.clone(), u)).collect();
            directory.users_at = now();
            directory.save(&self.cache);
        }
        Ok(directory)
    }

    /// People and the user's conversations, refreshed when stale.
    pub(crate) async fn directory(&self) -> Result<MutexGuard<'_, Directory>, EngineError> {
        drop(self.users(USERS_TTL).await?);
        self.conversations(CONVERSATIONS_TTL).await
    }

    async fn conversations(&self, max_age: i64) -> Result<MutexGuard<'_, Directory>, EngineError> {
        let mut directory = self.directory.lock().await;
        if now() - directory.conversations_at > max_age {
            let found = self.client.my_conversations(ALL_TYPES).await?;
            directory.conversations = found.into_iter().map(|c| (c.id.clone(), c)).collect();
            directory.conversations_at = now();
            directory.save(&self.cache);
        }
        Ok(directory)
    }

    /// Conversations the user is not in, added to the directory.
    pub(crate) async fn all_conversations(
        &self,
        types: &str,
    ) -> Result<MutexGuard<'_, Directory>, EngineError> {
        let found = self.client.all_conversations(types).await?;
        let mut directory = self.directory.lock().await;
        for conversation in found {
            if !directory.conversations.contains_key(&conversation.id) {
                directory
                    .others
                    .insert(conversation.id.clone(), conversation);
            }
        }
        directory.save(&self.cache);
        Ok(directory)
    }

    /// Look up a conversation.
    ///
    /// # Errors
    ///
    /// * [`EngineError::NotFound`] if nothing matches
    /// * [`EngineError::Invalid`] if the name is ambiguous
    pub async fn place(&self, target: &Target) -> Result<Place, EngineError> {
        match target {
            Target::Message { place, .. } => Box::pin(self.place(place)).await,
            Target::Channel(id) => {
                let mut directory = self.directory().await?;
                if directory.conversation(id).is_none() {
                    let found = self.client.conversation(id).await?;
                    directory.others.insert(id.clone(), found);
                    directory.save(&self.cache);
                }
                let conversation = directory.conversation(id);
                Ok(Place {
                    id: Some(id.clone()),
                    user: conversation
                        .filter(|c| c.is_im)
                        .and_then(|c| c.user.clone()),
                    label: directory.label_of(id),
                })
            }
            Target::Name(name) => self.named(name).await,
            Target::User(id) => self.dm(id).await,
            Target::Handle(handle) => {
                let id = self.person(handle).await?.id;
                self.dm(&id).await
            }
        }
    }

    async fn named(&self, name: &str) -> Result<Place, EngineError> {
        let find = |directory: &Directory| {
            directory.by_name(name).map(|c| Place {
                id: Some(c.id.clone()),
                user: None,
                label: directory.label(c),
            })
        };
        let mut place = find(&*self.directory().await?);
        // Recently joined, then public channels the user is not in.
        if place.is_none() {
            place = find(&*self.conversations(RETRY_AFTER).await?);
        }
        if let Some(place) = place {
            return Ok(place);
        }
        find(&*self.all_conversations("public_channel").await?)
            .ok_or_else(|| EngineError::NotFound(format!("no channel named #{name}")))
    }

    async fn dm(&self, user: &str) -> Result<Place, EngineError> {
        self.learn(std::iter::once(user)).await?;
        let directory = self.directory().await?;
        let place = directory.users.get(user).map(|person| Place {
            id: directory.dm_with(user).map(|c| c.id.clone()),
            user: Some(user.to_owned()),
            label: format!("@{}", person.name),
        });
        drop(directory);
        place.ok_or_else(|| EngineError::NotFound(format!("no person with ID {user}")))
    }

    /// Find one person by ID, handle, or unambiguous name.
    ///
    /// # Errors
    ///
    /// * [`EngineError::NotFound`] if nobody matches
    /// * [`EngineError::Invalid`] if several people do
    pub async fn person(&self, name: &str) -> Result<User, EngineError> {
        let find = |directory: &Directory| -> Result<Option<User>, EngineError> {
            let active = || directory.users.values().filter(|u| !u.deleted);
            // Handles are unique; display names are chosen freely, so they
            // count only when a single person uses one.
            if let Some(user) = active().find(|u| u.name == name || u.id == name) {
                return Ok(Some(user.clone()));
            }
            let wanted = name.to_lowercase();
            let matches: Vec<&User> = active()
                .filter(|u| {
                    u.label().to_lowercase() == wanted
                        || u.profile
                            .real_name
                            .as_ref()
                            .is_some_and(|n| n.to_lowercase() == wanted)
                })
                .collect();
            match matches.as_slice() {
                [] => Ok(None),
                [user] => Ok(Some((*user).clone())),
                several => {
                    let handles: Vec<String> =
                        several.iter().map(|u| format!("@{}", u.name)).collect();
                    Err(EngineError::Invalid(format!(
                        "several people are called {name}: {}",
                        handles.join(", ")
                    )))
                }
            }
        };
        let known = find(&*self.users(USERS_TTL).await?)?;
        if let Some(user) = known {
            return Ok(user);
        }
        find(&*self.users(RETRY_AFTER).await?)?
            .ok_or_else(|| EngineError::NotFound(format!("nobody is called @{name}")))
    }

    /// Look up a message reference.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Invalid`] if `target` names no message
    /// * As [`Session::place`]
    pub async fn message_at(&self, target: &Target) -> Result<MessageAt, EngineError> {
        let Target::Message {
            place,
            ts,
            thread_ts,
        } = target
        else {
            return Err(EngineError::Invalid(
                "that names a conversation, not a message; use a message link or <channel>:<ts>"
                    .to_owned(),
            ));
        };
        let place = self.place(place).await?;
        let channel = place.id.clone().ok_or_else(|| {
            EngineError::NotFound(format!("there is no conversation with {}", place.label))
        })?;
        Ok(MessageAt {
            place,
            channel,
            ts: ts.clone(),
            thread_ts: thread_ts.clone(),
        })
    }

    /// Learn names of people missing from the list (other workspaces).
    pub(crate) async fn learn(
        &self,
        ids: impl Iterator<Item = &str> + Send,
    ) -> Result<(), EngineError> {
        let mut directory = self.users(USERS_TTL).await?;
        let mut missing: Vec<String> = ids
            .filter(|id| id.starts_with(['U', 'W']) && !directory.users.contains_key(*id))
            .map(str::to_owned)
            .collect();
        missing.sort_unstable();
        missing.dedup();
        let mut learned = false;
        for id in missing.into_iter().take(MAX_LOOKUPS) {
            match self.client.user(&id).await {
                Ok(user) => {
                    directory.users.insert(id, user);
                    learned = true;
                }
                // Names are a nicety: show the ID instead.
                Err(e) if !e.is_auth() => log::info!("cannot look up {id}: {e}"),
                Err(e) => return Err(e.into()),
            }
        }
        if learned {
            directory.save(&self.cache);
        }
        drop(directory);
        Ok(())
    }

    /// Present messages, with every name resolved.
    pub(crate) async fn present(
        &self,
        messages: &[(String, Message)],
    ) -> Result<Vec<view::MessageView>, EngineError> {
        let sources: Vec<String> = messages.iter().map(|(_, m)| text::source(m)).collect();
        let authors = messages.iter().filter_map(|(_, m)| m.user.as_deref());
        let mentions = sources.iter().flat_map(|s| text::mentioned(s));
        self.learn(authors.chain(mentions)).await?;
        let directory = self.directory().await?;
        let views = messages
            .iter()
            .map(|(channel, m)| view::message(m, channel, &directory.label_of(channel), &directory))
            .collect();
        drop(directory);
        Ok(views)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_token_can_only_be_sent_to_this_machine() {
        assert!(super::is_local_api("http://127.0.0.1:80/api"));
        for url in [
            "https://evil.example/api",
            "http://127.0.0.1:80@evil.example/api",
            "http://127.0.0.1.evil.example/api",
        ] {
            assert!(!super::is_local_api(url), "{url}");
        }
    }
}
