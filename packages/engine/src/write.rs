//! Writing. Everything that changes Slack goes through [`Session::write`].

use bslackin_client::{NewMessage, Upload};
use bslackin_config::WriteOp;
use serde::Serialize;

use crate::{Caller, EngineError, MessageAt, Place, Session, policy};

/// A change to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Write {
    /// Post a message.
    Send {
        /// Where.
        to: Place,
        /// mrkdwn text.
        text: String,
        /// Reply in this thread.
        thread_ts: Option<String>,
        /// Also show the reply in the channel.
        broadcast: bool,
    },
    /// Replace a message's text.
    Edit {
        /// Which.
        at: MessageAt,
        /// New text.
        text: String,
    },
    /// Delete a message.
    Delete {
        /// Which.
        at: MessageAt,
    },
    /// Add or remove a reaction.
    React {
        /// On which message.
        at: MessageAt,
        /// Emoji name.
        emoji: String,
        /// Add, or remove.
        add: bool,
    },
    /// Upload a file.
    Upload {
        /// Where.
        to: Place,
        /// File name.
        name: String,
        /// Contents.
        bytes: Vec<u8>,
        /// Text posted with it.
        comment: Option<String>,
        /// Share in this thread.
        thread_ts: Option<String>,
    },
    /// Mark everything up to a message as read.
    MarkRead {
        /// The last read message.
        at: MessageAt,
    },
    /// Set the account's status; empty clears it.
    Status {
        /// Text.
        text: String,
        /// Emoji name.
        emoji: String,
        /// Unix time, 0 for never.
        expires: i64,
    },
}

impl Write {
    /// The operation, for the policy.
    #[must_use]
    pub const fn op(&self) -> WriteOp {
        match self {
            Self::Send { .. } => WriteOp::Send,
            Self::Edit { .. } => WriteOp::Edit,
            Self::Delete { .. } => WriteOp::Delete,
            Self::React { .. } => WriteOp::React,
            Self::Upload { .. } => WriteOp::Upload,
            Self::MarkRead { .. } => WriteOp::MarkRead,
            Self::Status { .. } => WriteOp::Status,
        }
    }

    /// The conversation it changes.
    #[must_use]
    pub const fn place(&self) -> Option<&Place> {
        match self {
            Self::Send { to, .. } | Self::Upload { to, .. } => Some(to),
            Self::Edit { at, .. }
            | Self::Delete { at }
            | Self::React { at, .. }
            | Self::MarkRead { at } => Some(&at.place),
            Self::Status { .. } => None,
        }
    }
}

/// How to write.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WriteOptions {
    /// Only say what would happen.
    pub dry_run: bool,
    /// Needed to delete.
    pub confirmed: bool,
}

/// What happened, or would.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WriteResult {
    /// The operation.
    pub operation: &'static str,
    /// Whether nothing was changed.
    pub dry_run: bool,
    /// Whether the policy allows it.
    pub allowed: bool,
    /// Why not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The conversation, as `#name` or `@handle`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// The message posted or changed, as `<channel ID>:<ts>`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<String>,
    /// The uploaded file.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The text sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

impl Session {
    /// Make a change, or with `dry_run` say what it would be.
    ///
    /// # Errors
    ///
    /// * [`EngineError::Policy`] if the policy refuses, or a delete is not
    ///   confirmed
    /// * [`EngineError::Invalid`] if there is nothing to send
    /// * [`EngineError::Client`] if Slack fails; on a network failure the
    ///   change may still have been made
    pub async fn write(
        &self,
        write: Write,
        options: WriteOptions,
    ) -> Result<WriteResult, EngineError> {
        let op = write.op();
        if let Write::Send { text, .. } | Write::Edit { text, .. } = &write
            && text.trim().is_empty()
        {
            return Err(EngineError::Invalid("the message is empty".to_owned()));
        }
        let refused = match self.caller {
            Caller::Headless => policy::check(&self.policy, op, write.place()).err(),
            Caller::Interactive => None,
        };
        let mut result = WriteResult {
            operation: op.name(),
            dry_run: options.dry_run,
            allowed: refused.is_none(),
            reason: refused.clone(),
            target: write.place().map(|p| p.label.clone()),
            r#ref: None,
            file: None,
            text: None,
        };
        match &write {
            Write::Send { text, .. } | Write::Edit { text, .. } | Write::Status { text, .. } => {
                result.text = Some(text.clone());
            }
            Write::Upload { comment, .. } => result.text.clone_from(comment),
            Write::Delete { .. } | Write::React { .. } | Write::MarkRead { .. } => {}
        }
        if let Write::Edit { at, .. }
        | Write::Delete { at }
        | Write::React { at, .. }
        | Write::MarkRead { at } = &write
        {
            result.r#ref = Some(format!("{}:{}", at.channel, at.ts));
        }
        if options.dry_run {
            return Ok(result);
        }
        if let Some(reason) = refused {
            return Err(EngineError::Policy(reason));
        }
        if op == WriteOp::Delete && !options.confirmed {
            return Err(EngineError::Policy(
                "deleting cannot be undone; pass --yes to confirm".to_owned(),
            ));
        }
        self.apply(write, &mut result).await?;
        Ok(result)
    }

    async fn apply(&self, write: Write, result: &mut WriteResult) -> Result<(), EngineError> {
        match write {
            Write::Send {
                to,
                text,
                thread_ts,
                broadcast,
            } => {
                let channel = self.open_place(&to).await?;
                let message = NewMessage {
                    channel,
                    text,
                    thread_ts,
                    broadcast,
                };
                let ts = self.client.post(&message).await?;
                result.r#ref = Some(format!("{}:{ts}", message.channel));
            }
            Write::Edit { at, text } => self.client.edit(&at.channel, &at.ts, &text).await?,
            Write::Delete { at } => self.client.delete(&at.channel, &at.ts).await?,
            Write::React { at, emoji, add } => {
                self.client
                    .react(&at.channel, &at.ts, emoji.trim_matches(':'), add)
                    .await?;
            }
            Write::Upload {
                to,
                name,
                bytes,
                comment,
                thread_ts,
            } => {
                let upload = Upload {
                    channel: self.open_place(&to).await?,
                    name,
                    bytes,
                    comment,
                    thread_ts,
                };
                result.file = Some(self.client.upload(upload).await?);
            }
            Write::MarkRead { at } => self.client.mark(&at.channel, &at.ts).await?,
            Write::Status {
                text,
                emoji,
                expires,
            } => {
                let name = emoji.trim_matches(':');
                let emoji = if name.is_empty() {
                    String::new()
                } else {
                    format!(":{name}:")
                };
                self.client.set_status(&text, &emoji, expires).await?;
            }
        }
        Ok(())
    }

    /// The conversation's ID, opening a DM if needed.
    async fn open_place(&self, place: &Place) -> Result<String, EngineError> {
        match (&place.id, &place.user) {
            (Some(id), _) => Ok(id.clone()),
            (None, Some(user)) => Ok(self.client.open_dm(user).await?),
            (None, None) => Err(EngineError::NotFound(format!("{} has no ID", place.label))),
        }
    }
}
