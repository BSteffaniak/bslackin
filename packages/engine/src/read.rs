//! Reading.

use std::path::Path;

use bslackin_client::HistoryQuery;
use bslackin_client::models::{Conversation, File, Message};

use crate::view::{
    self, ChannelView, HistoryView, SearchView, UnreadChannel, UnreadView, UserView,
};
use crate::{EngineError, MessageAt, Place, Session, text};

/// Slack's recommended page size.
const PAGE: usize = 200;
/// Unread messages fetched per conversation.
const UNREAD_PAGE: usize = 50;
/// Largest thumbnail fetched, in bytes.
const MAX_THUMBNAIL: usize = 8 * 1024 * 1024;

/// How far a conversation has been read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReadState {
    /// The last read message's ts.
    pub last_read: Option<String>,
    /// Unread messages by others (at most one page is counted).
    pub unread: usize,
    /// There are more than `unread`.
    pub more: bool,
    /// How many of them mention the signed-in user or everyone.
    pub mentions: usize,
}

/// Which messages to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryOptions {
    /// At most this many.
    pub limit: usize,
    /// After this timestamp.
    pub after: Option<String>,
    /// Before this timestamp.
    pub before: Option<String>,
    /// Continue an earlier read.
    pub cursor: Option<String>,
}

/// Which conversations to list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChannelFilter {
    /// Name contains this, ignoring case.
    pub query: Option<String>,
    /// `public`, `private`, `im`, `mpim`; empty for all.
    pub kinds: Vec<String>,
    /// Include public channels the user is not in.
    pub all: bool,
}

/// What to check for unread messages.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UnreadOptions {
    /// Only these conversations; empty for all.
    pub places: Vec<Place>,
    /// Check at most this many. Each costs one or two requests.
    pub limit: usize,
}

impl Session {
    /// Conversations, by name.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack fails
    pub async fn channels(&self, filter: &ChannelFilter) -> Result<Vec<ChannelView>, EngineError> {
        drop(self.directory().await?);
        let directory = if filter.all {
            self.all_conversations("public_channel").await?
        } else {
            self.directory().await?
        };
        let query = filter
            .query
            .as_ref()
            .map(|q| q.trim_start_matches(['#', '@']).to_lowercase());
        let others = directory.others.values().filter(|_| filter.all);
        let mut found: Vec<ChannelView> = directory
            .conversations
            .values()
            .chain(others)
            .map(|c| view::channel(c, directory.label(c)))
            .filter(|c| filter.kinds.is_empty() || filter.kinds.iter().any(|k| k == c.kind))
            .filter(|c| {
                query
                    .as_ref()
                    .is_none_or(|q| c.name.to_lowercase().contains(q))
            })
            .collect();
        drop(directory);
        found.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(found)
    }

    /// Active people, by handle.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack fails
    pub async fn people(&self, query: Option<&str>) -> Result<Vec<UserView>, EngineError> {
        let query = query.map(|q| q.trim_start_matches('@').to_lowercase());
        let directory = self.directory().await?;
        let mut found: Vec<UserView> = directory
            .users
            .values()
            .filter(|u| !u.deleted)
            .map(view::user)
            .filter(|u| {
                query.as_ref().is_none_or(|q| {
                    [
                        Some(&u.id),
                        Some(&u.handle),
                        Some(&u.name),
                        u.real_name.as_ref(),
                    ]
                    .into_iter()
                    .flatten()
                    .any(|field| field.to_lowercase().contains(q))
                })
            })
            .collect();
        drop(directory);
        found.sort_by(|a, b| a.handle.cmp(&b.handle));
        Ok(found)
    }

    /// A conversation's most recent messages, oldest first.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack fails
    pub async fn history(
        &self,
        place: &Place,
        options: &HistoryOptions,
    ) -> Result<HistoryView, EngineError> {
        let Some(channel) = &place.id else {
            return Ok(HistoryView::default());
        };
        let (mut messages, next_cursor) = self.pages(channel, None, options).await?;
        messages.reverse();
        self.history_view(channel, messages, next_cursor).await
    }

    /// A thread, parent first. `at` may be the parent or any reply.
    ///
    /// # Errors
    ///
    /// * [`EngineError::NotFound`] if the message does not exist
    /// * [`EngineError::Client`] if Slack fails
    pub async fn thread(
        &self,
        at: &MessageAt,
        options: &HistoryOptions,
    ) -> Result<HistoryView, EngineError> {
        let root = at.thread_ts.as_ref().unwrap_or(&at.ts);
        let (mut messages, mut next) = self.pages(&at.channel, Some(root), options).await?;
        // Asked about a reply, Slack returns just that reply.
        let parent = messages
            .first()
            .and_then(|m| m.thread_ts.clone())
            .filter(|parent| parent != root && options.cursor.is_none());
        if let Some(parent) = parent {
            (messages, next) = self.pages(&at.channel, Some(&parent), options).await?;
        }
        self.history_view(&at.channel, messages, next).await
    }

    /// The parent of the thread a message is in, or the message itself.
    ///
    /// Slack accepts a reply's timestamp as a thread but then loses the
    /// message, so replies must always name the parent.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if the message does not exist or Slack fails
    pub async fn thread_root(&self, at: &MessageAt) -> Result<String, EngineError> {
        if let Some(root) = &at.thread_ts {
            return Ok(root.clone());
        }
        let query = HistoryQuery {
            limit: 1,
            ..HistoryQuery::default()
        };
        let page = self.client.replies(&at.channel, &at.ts, &query).await?;
        Ok(page
            .items
            .into_iter()
            .next()
            .and_then(|m| m.thread_ts)
            .unwrap_or_else(|| at.ts.clone()))
    }

    async fn history_view(
        &self,
        channel: &str,
        messages: Vec<Message>,
        next_cursor: Option<String>,
    ) -> Result<HistoryView, EngineError> {
        let messages: Vec<_> = messages
            .into_iter()
            .map(|m| (channel.to_owned(), m))
            .collect();
        Ok(HistoryView {
            messages: self.present(&messages).await?,
            next_cursor,
        })
    }

    async fn pages(
        &self,
        channel: &str,
        thread: Option<&str>,
        options: &HistoryOptions,
    ) -> Result<(Vec<Message>, Option<String>), EngineError> {
        let limit = options.limit.max(1);
        let mut messages: Vec<Message> = Vec::new();
        let mut cursor = options.cursor.clone();
        loop {
            let query = HistoryQuery {
                oldest: options.after.clone(),
                latest: options.before.clone(),
                inclusive: false,
                limit: (limit - messages.len()).min(PAGE),
                cursor: cursor.clone(),
            };
            let page = match thread {
                Some(ts) => self.client.replies(channel, ts, &query).await?,
                None => self.client.history(channel, &query).await?,
            };
            // Slack repeats a thread's parent on every page.
            messages.extend(
                page.items
                    .into_iter()
                    .filter(|m| cursor.is_none() || thread != Some(m.ts.as_str())),
            );
            let advanced = page.next_cursor != cursor;
            cursor = page.next_cursor;
            if messages.len() >= limit || cursor.is_none() || !advanced {
                return Ok((messages, cursor));
            }
        }
    }

    /// Search messages with Slack's syntax (`from:@ann in:#general …`).
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack fails
    pub async fn search(
        &self,
        query: &str,
        count: usize,
        page: u64,
        newest_first: bool,
    ) -> Result<SearchView, EngineError> {
        let found = self.client.search(query, count, page, newest_first).await?;
        let messages: Vec<_> = found
            .messages
            .into_iter()
            .map(|m| (m.channel.clone().unwrap_or_default().id, m))
            .collect();
        // Results can come from channels the user is not in: Slack says
        // their names, so use those instead of bare IDs.
        let mut views = self.present(&messages).await?;
        for (view, (id, message)) in views.iter_mut().zip(&messages) {
            if &view.channel_name == id
                && let Some(name) = message.channel.as_ref().and_then(|c| c.name.as_ref())
            {
                view.channel_name = format!("#{name}");
            }
        }
        Ok(SearchView {
            messages: views,
            total: found.total,
            page: found.page,
            pages: found.pages,
        })
    }

    /// Unread messages, DMs first.
    ///
    /// Slack has no "what is unread" call, so conversations are checked one
    /// by one, up to the limit.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack fails
    pub async fn unread(&self, options: &UnreadOptions) -> Result<UnreadView, EngineError> {
        let me = self.me().await?.user_id;
        let directory = self.directory().await?;
        let mut candidates: Vec<Conversation> = if options.places.is_empty() {
            directory.conversations.values().cloned().collect()
        } else {
            options
                .places
                .iter()
                .filter_map(|p| directory.conversation(p.id.as_deref()?).cloned())
                .collect()
        };
        drop(directory);
        candidates.sort_by_key(|c| (!c.is_im, !c.is_mpim, c.name.clone()));
        let mut result = UnreadView {
            unchecked: candidates.len().saturating_sub(options.limit),
            ..UnreadView::default()
        };
        candidates.truncate(options.limit);
        result.checked = candidates.len();
        for candidate in candidates {
            let (state, messages) = self.unread_in(&candidate.id, &me).await?;
            if messages.is_empty() {
                continue;
            }
            let messages = self.present(&messages).await?;
            result.channels.push(UnreadChannel {
                name: messages[0].channel_name.clone(),
                id: candidate.id,
                unread: messages.len(),
                more: state.more,
                messages,
            });
        }
        Ok(result)
    }

    /// What is new in a conversation since it was last read.
    async fn unread_in(
        &self,
        channel: &str,
        me: &str,
    ) -> Result<(ReadState, Vec<(String, Message)>), EngineError> {
        let details = self.client.conversation(channel).await?;
        let mut state = ReadState {
            last_read: details.last_read,
            ..ReadState::default()
        };
        // Without a cursor (never opened), nothing says what is unread.
        let Some(last_read) = state
            .last_read
            .clone()
            .filter(|_| details.unread_count_display != Some(0))
        else {
            return Ok((state, Vec::new()));
        };
        let query = HistoryQuery {
            oldest: Some(last_read),
            limit: UNREAD_PAGE,
            ..HistoryQuery::default()
        };
        let page = self.client.history(channel, &query).await?;
        let messages: Vec<_> = page
            .items
            .into_iter()
            .rev()
            .filter(|m| m.user.as_deref() != Some(me))
            .filter(|m| !is_membership(m))
            .map(|m| (channel.to_owned(), m))
            .collect();
        state.unread = messages.len();
        state.more = page.next_cursor.is_some();
        state.mentions = messages
            .iter()
            .filter(|(_, m)| text::mentions(&m.text, me))
            .count();
        Ok((state, messages))
    }

    /// How much of a conversation is unread. Costs up to two requests.
    ///
    /// # Errors
    ///
    /// * [`EngineError`] if Slack refuses or cannot be reached
    pub async fn read_state(&self, channel: &str) -> Result<ReadState, EngineError> {
        let me = self.me().await?.user_id;
        Ok(self.unread_in(channel, &me).await?.0)
    }

    /// Whether someone is active in Slack.
    ///
    /// # Errors
    ///
    /// * [`EngineError`] if Slack refuses or cannot be reached
    pub async fn is_active(&self, user: &str) -> Result<bool, EngineError> {
        Ok(self.client.is_active(user).await?)
    }

    /// Names of the workspace's own emoji.
    ///
    /// # Errors
    ///
    /// * [`EngineError`] if Slack refuses or cannot be reached
    pub async fn custom_emoji(&self) -> Result<Vec<String>, EngineError> {
        Ok(self.client.custom_emoji().await?)
    }

    /// A thumbnail Slack hosts.
    ///
    /// # Errors
    ///
    /// * [`EngineError`] if it is not on Slack, too large or unreachable
    pub async fn thumbnail(&self, url: &str) -> Result<Vec<u8>, EngineError> {
        Ok(self.client.fetch(url, MAX_THUMBNAIL).await?)
    }

    /// The link to a message.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack fails
    pub async fn permalink(&self, at: &MessageAt) -> Result<String, EngineError> {
        Ok(self.client.permalink(&at.channel, &at.ts).await?)
    }

    /// A file's details.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Client`] if Slack fails
    pub async fn file(&self, id: &str) -> Result<File, EngineError> {
        Ok(self.client.file(id).await?)
    }

    /// Download a file to `path`, which must not exist unless `overwrite`.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Io`] if the file cannot be written
    /// * [`EngineError::Client`] if Slack fails
    pub async fn download(
        &self,
        file: &File,
        path: &Path,
        overwrite: bool,
    ) -> Result<(), EngineError> {
        use std::io::Write as _;
        let failed = |e: std::io::Error| EngineError::Io(format!("{}: {e}", path.display()));
        if !overwrite && path.exists() {
            return Err(EngineError::Io(format!(
                "{} already exists; use --force to replace it",
                path.display()
            )));
        }
        // Beside the target and renamed at the end, so a failed download
        // leaves neither a partial file nor a clobbered one.
        let mut name = path.file_name().unwrap_or_default().to_owned();
        name.push(format!(".{}.part", std::process::id()));
        let partial = path.with_file_name(name);
        let mut out = std::fs::File::create(&partial).map_err(failed)?;
        let done = self
            .client
            .download(file, &mut |chunk| out.write_all(chunk))
            .await;
        if let Err(e) = done {
            let _ = std::fs::remove_file(&partial);
            return Err(e.into());
        }
        std::fs::rename(&partial, path).map_err(failed)
    }
}

/// Joins and leaves, which nobody needs to catch up on.
fn is_membership(message: &Message) -> bool {
    matches!(
        message.subtype.as_deref(),
        Some("channel_join" | "channel_leave" | "group_join" | "group_leave")
    )
}
