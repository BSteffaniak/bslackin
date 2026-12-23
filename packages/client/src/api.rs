//! Typed Web API methods.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::http::{form, network};
use crate::models::{Conversation, File, Identity, Message, OAuthTokens, Page, User};
use crate::{ClientError, SlackClient};

/// Largest page Slack serves reliably.
const PAGE: &str = "200";

/// Which part of a conversation to read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HistoryQuery {
    /// Only messages after this timestamp.
    pub oldest: Option<String>,
    /// Only messages before this timestamp.
    pub latest: Option<String>,
    /// Include messages exactly at `oldest` or `latest`.
    pub inclusive: bool,
    /// Page size.
    pub limit: usize,
    /// Continue an earlier page.
    pub cursor: Option<String>,
}

/// A message to post.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewMessage {
    /// Conversation ID.
    pub channel: String,
    /// mrkdwn text.
    pub text: String,
    /// Reply in this thread.
    pub thread_ts: Option<String>,
    /// Also show a thread reply in the channel.
    pub broadcast: bool,
}

/// A file to share.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Upload {
    /// Conversation ID.
    pub channel: String,
    /// File name.
    pub name: String,
    /// Contents.
    pub bytes: Vec<u8>,
    /// Text posted with it.
    pub comment: Option<String>,
    /// Share in this thread.
    pub thread_ts: Option<String>,
}

/// Search results.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SearchPage {
    /// Matches.
    pub messages: Vec<Message>,
    /// All matches, across pages.
    pub total: u64,
    /// This page, from 1.
    pub page: u64,
    /// Number of pages.
    pub pages: u64,
}

fn take<T: DeserializeOwned>(value: &mut Value, key: &str) -> Result<T, ClientError> {
    serde_json::from_value(value[key].take())
        .map_err(|e| ClientError::Protocol(format!("`{key}`: {e}")))
}

fn cursor(value: &Value) -> Option<String> {
    value["response_metadata"]["next_cursor"]
        .as_str()
        .filter(|c| !c.is_empty())
        .map(str::to_owned)
}

impl SlackClient {
    /// Call any method. `args` are form-encoded.
    ///
    /// # Errors
    ///
    /// * [`ClientError`] if Slack refuses or cannot be reached
    pub async fn call(&self, method: &str, args: &[(&str, &str)]) -> Result<Value, ClientError> {
        let token = self.tokens.token().await?;
        self.http.call(method, Some(&token), args).await
    }

    /// Who the token belongs to.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn identity(&self) -> Result<Identity, ClientError> {
        let value = self.call("auth.test", &[]).await?;
        serde_json::from_value(value).map_err(|e| ClientError::Protocol(e.to_string()))
    }

    /// Every page of a cursor-paginated list.
    async fn all<T: DeserializeOwned>(
        &self,
        method: &str,
        key: &str,
        args: &[(&str, &str)],
    ) -> Result<Vec<T>, ClientError> {
        let mut items = Vec::new();
        let mut next = String::new();
        loop {
            let mut args = args.to_vec();
            args.push(("limit", PAGE));
            if !next.is_empty() {
                args.push(("cursor", &next));
            }
            let mut value = self.call(method, &args).await?;
            items.extend(take::<Vec<T>>(&mut value, key)?);
            match cursor(&value) {
                // A repeated cursor would loop forever.
                Some(cursor) if cursor != next => next = cursor,
                _ => return Ok(items),
            }
        }
    }

    /// Conversations the user is in. `types` is Slack's comma-separated list.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn my_conversations(&self, types: &str) -> Result<Vec<Conversation>, ClientError> {
        let args = [("types", types), ("exclude_archived", "true")];
        let mut items: Vec<Conversation> =
            self.all("users.conversations", "channels", &args).await?;
        // The method only lists memberships and leaves the flag out.
        for item in &mut items {
            item.is_member = true;
        }
        Ok(items)
    }

    /// Every conversation visible to the user.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn all_conversations(&self, types: &str) -> Result<Vec<Conversation>, ClientError> {
        let args = [("types", types), ("exclude_archived", "true")];
        self.all("conversations.list", "channels", &args).await
    }

    /// One conversation, with its read cursor.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn conversation(&self, id: &str) -> Result<Conversation, ClientError> {
        let mut value = self.call("conversations.info", &[("channel", id)]).await?;
        take(&mut value, "channel")
    }

    /// Everyone in the workspace.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn users(&self) -> Result<Vec<User>, ClientError> {
        self.all("users.list", "members", &[]).await
    }

    /// One person, including people from connected workspaces.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn user(&self, id: &str) -> Result<User, ClientError> {
        let mut value = self.call("users.info", &[("user", id)]).await?;
        take(&mut value, "user")
    }

    /// Messages of a conversation, newest first.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn history(
        &self,
        channel: &str,
        query: &HistoryQuery,
    ) -> Result<Page<Message>, ClientError> {
        self.messages("conversations.history", &[("channel", channel)], query)
            .await
    }

    /// A thread's messages, parent first, then oldest to newest.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn replies(
        &self,
        channel: &str,
        ts: &str,
        query: &HistoryQuery,
    ) -> Result<Page<Message>, ClientError> {
        let args = [("channel", channel), ("ts", ts)];
        self.messages("conversations.replies", &args, query).await
    }

    async fn messages(
        &self,
        method: &str,
        args: &[(&str, &str)],
        query: &HistoryQuery,
    ) -> Result<Page<Message>, ClientError> {
        let limit = query.limit.clamp(1, 999).to_string();
        let mut args = args.to_vec();
        args.push(("limit", &limit));
        for (name, value) in [
            ("oldest", &query.oldest),
            ("latest", &query.latest),
            ("cursor", &query.cursor),
        ] {
            if let Some(value) = value {
                args.push((name, value));
            }
        }
        if query.inclusive {
            args.push(("inclusive", "true"));
        }
        let mut value = self.call(method, &args).await?;
        Ok(Page {
            next_cursor: cursor(&value),
            items: take(&mut value, "messages")?,
        })
    }

    /// Search messages, with Slack's search modifiers.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn search(
        &self,
        query: &str,
        count: usize,
        page: u64,
        newest_first: bool,
    ) -> Result<SearchPage, ClientError> {
        let count = count.clamp(1, 100).to_string();
        let number = page.max(1).to_string();
        let sort = if newest_first { "timestamp" } else { "score" };
        let mut value = self
            .call(
                "search.messages",
                &[
                    ("query", query),
                    ("count", &count),
                    ("page", &number),
                    ("sort", sort),
                ],
            )
            .await?;
        let results = &mut value["messages"];
        Ok(SearchPage {
            total: results["total"].as_u64().unwrap_or_default(),
            page: results["paging"]["page"].as_u64().unwrap_or(1),
            pages: results["paging"]["pages"].as_u64().unwrap_or(1),
            messages: take(results, "matches")?,
        })
    }

    /// The link to a message.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn permalink(&self, channel: &str, ts: &str) -> Result<String, ClientError> {
        let value = self
            .call(
                "chat.getPermalink",
                &[("channel", channel), ("message_ts", ts)],
            )
            .await?;
        Ok(value["permalink"].as_str().unwrap_or_default().to_owned())
    }

    /// Open (or find) the DM with `user`; returns its ID.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn open_dm(&self, user: &str) -> Result<String, ClientError> {
        let value = self.call("conversations.open", &[("users", user)]).await?;
        value["channel"]["id"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| ClientError::Protocol("conversations.open returned no channel".into()))
    }

    /// Post a message; returns its timestamp.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn post(&self, message: &NewMessage) -> Result<String, ClientError> {
        let mut args = vec![
            ("channel", message.channel.as_str()),
            ("text", message.text.as_str()),
        ];
        if let Some(ts) = &message.thread_ts {
            args.push(("thread_ts", ts));
            if message.broadcast {
                args.push(("reply_broadcast", "true"));
            }
        }
        let value = self.call("chat.postMessage", &args).await?;
        Ok(value["ts"].as_str().unwrap_or_default().to_owned())
    }

    /// Replace a message's text.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn edit(&self, channel: &str, ts: &str, text: &str) -> Result<(), ClientError> {
        let args = [("channel", channel), ("ts", ts), ("text", text)];
        self.call("chat.update", &args).await.map(drop)
    }

    /// Delete a message.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn delete(&self, channel: &str, ts: &str) -> Result<(), ClientError> {
        let args = [("channel", channel), ("ts", ts)];
        self.call("chat.delete", &args).await.map(drop)
    }

    /// Add or remove a reaction. Already being in that state is success.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn react(
        &self,
        channel: &str,
        ts: &str,
        emoji: &str,
        add: bool,
    ) -> Result<(), ClientError> {
        let method = if add {
            "reactions.add"
        } else {
            "reactions.remove"
        };
        let args = [("channel", channel), ("timestamp", ts), ("name", emoji)];
        match self.call(method, &args).await {
            Err(e) if matches!(e.code(), Some("already_reacted" | "no_reaction")) => Ok(()),
            other => other.map(drop),
        }
    }

    /// Move the read cursor to `ts`.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn mark(&self, channel: &str, ts: &str) -> Result<(), ClientError> {
        let args = [("channel", channel), ("ts", ts)];
        self.call("conversations.mark", &args).await.map(drop)
    }

    /// Set the status (empty text and emoji clear it). `expires` is a Unix
    /// time, 0 for never.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn set_status(
        &self,
        text: &str,
        emoji: &str,
        expires: i64,
    ) -> Result<(), ClientError> {
        let profile = json!({
            "status_text": text,
            "status_emoji": emoji,
            "status_expiration": expires,
        })
        .to_string();
        self.call("users.profile.set", &[("profile", &profile)])
            .await
            .map(drop)
    }

    /// A file's details.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn file(&self, id: &str) -> Result<File, ClientError> {
        let mut value = self.call("files.info", &[("file", id)]).await?;
        take(&mut value, "file")
    }

    /// A file's contents, passed to `sink` in pieces.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Protocol`] if the file is not hosted by Slack
    /// * [`ClientError::Local`] with the sink's message if it fails
    pub async fn download(
        &self,
        file: &File,
        sink: &mut (dyn FnMut(&[u8]) -> std::io::Result<()> + Send),
    ) -> Result<(), ClientError> {
        let url = file
            .url_private_download
            .as_ref()
            .or(file.url_private.as_ref())
            .ok_or_else(|| ClientError::Protocol("the file has no download URL".to_owned()))?;
        let token = self.tokens.token().await?;
        let mut response = self.http.download(url, &token).await?;
        while let Some(chunk) = response.chunk().await.map_err(|e| network(&e))? {
            sink(&chunk).map_err(|e| ClientError::Local(e.to_string()))?;
        }
        Ok(())
    }

    /// Upload and share a file; returns its ID.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn upload(&self, upload: Upload) -> Result<String, ClientError> {
        let length = upload.bytes.len().to_string();
        let ticket = self
            .call(
                "files.getUploadURLExternal",
                &[("filename", &upload.name), ("length", &length)],
            )
            .await?;
        let (Some(url), Some(id)) = (ticket["upload_url"].as_str(), ticket["file_id"].as_str())
        else {
            return Err(ClientError::Protocol("no upload URL".to_owned()));
        };
        self.http.upload(url, upload.bytes).await?;
        let files = json!([{ "id": id, "title": upload.name }]).to_string();
        let mut args = vec![("files", files.as_str()), ("channel_id", &upload.channel)];
        if let Some(comment) = &upload.comment {
            args.push(("initial_comment", comment));
        }
        if let Some(ts) = &upload.thread_ts {
            args.push(("thread_ts", ts));
        }
        self.call("files.completeUploadExternal", &args).await?;
        Ok(id.to_owned())
    }

    /// Whether someone is active in Slack.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn is_active(&self, user: &str) -> Result<bool, ClientError> {
        let value = self.call("users.getPresence", &[("user", user)]).await?;
        Ok(value["presence"].as_str() == Some("active"))
    }

    /// Names of the workspace's own emoji.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn custom_emoji(&self) -> Result<Vec<String>, ClientError> {
        let value = self.call("emoji.list", &[]).await?;
        Ok(value["emoji"]
            .as_object()
            .map_or_else(Vec::new, |emoji| emoji.keys().cloned().collect()))
    }

    /// Something Slack hosts, up to `limit` bytes.
    ///
    /// # Errors
    ///
    /// * [`ClientError::Protocol`] if it is larger
    /// * As [`SlackClient::call`]
    pub async fn fetch(&self, url: &str, limit: usize) -> Result<Vec<u8>, ClientError> {
        let token = self.tokens.token().await?;
        let mut response = self.http.download(url, &token).await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| network(&e))? {
            if bytes.len() + chunk.len() > limit {
                return Err(ClientError::Protocol("the file is too large".to_owned()));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }

    /// Revoke the token.
    ///
    /// # Errors
    ///
    /// * As [`SlackClient::call`]
    pub async fn revoke(&self) -> Result<(), ClientError> {
        self.call("auth.revoke", &[]).await.map(drop)
    }
}

/// Where to approve the app: `https://slack.com/oauth/v2/authorize?…`.
#[must_use]
pub fn authorize_url(args: &[(&str, &str)]) -> String {
    format!("https://slack.com/oauth/v2/authorize?{}", form(args))
}

/// Exchange a PKCE code, or refresh a token (`oauth.v2.access`).
///
/// # Errors
///
/// * [`ClientError`] if Slack refuses or cannot be reached
pub async fn oauth_access(base: &str, args: &[(&str, &str)]) -> Result<OAuthTokens, ClientError> {
    let value = crate::http::Http::new(base)?
        .call("oauth.v2.access", None, args)
        .await?;
    // Sign-in nests the user's token; a refresh returns it at the top.
    let source = if value["authed_user"]["access_token"].is_string() {
        &value["authed_user"]
    } else {
        &value
    };
    let access_token = source["access_token"]
        .as_str()
        .ok_or_else(|| ClientError::Protocol("oauth.v2.access returned no user token".into()))?;
    Ok(OAuthTokens {
        access_token: access_token.to_owned(),
        refresh_token: source["refresh_token"].as_str().map(str::to_owned),
        expires_in: source["expires_in"].as_i64(),
        app_id: value["app_id"].as_str().map(str::to_owned),
    })
}
