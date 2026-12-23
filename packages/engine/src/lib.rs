#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

//! What bslackin does, shared by every surface (CLI, TUI, MCP, plugin).
//!
//! A [`Session`] is one signed-in profile. Reads are methods on it; every
//! write is a [`Write`] passed to [`Session::write`], which is the only place
//! that posts to Slack and therefore the only place the policy is enforced.

// For its `tokio` feature: bmux_feeds keeps time with switchy_async, which then
// uses the Tokio runtime everything here runs on.
use switchy_async as _;

mod auth;
mod compose;
mod directory;
mod error;
mod follow;
pub mod invite;
mod live;
pub mod login;
pub mod markup;
pub mod policy;
mod read;
mod session;
pub mod shared;
mod target;
mod team;
pub mod text;
mod view;
pub mod when;
mod write;

pub use bslackin_client::models::Identity;
pub use bslackin_hub as hub;
pub use error::{EngineError, ErrorKind};
pub use follow::{Happening, Open, Pace, View, Viewer};
pub use live::{ListenOptions, LiveEvent, LiveSource, LiveUpdate};
pub use read::{ChannelFilter, HistoryOptions, ReadState, UnreadOptions};
pub use session::{Caller, Paths, Session, SessionOptions};
pub use target::{MessageAt, Place, Target};
pub use view::{
    ChannelView, FileView, HistoryView, MessageView, ReactionView, SearchView, UnreadChannel,
    UnreadView, UserView,
};
pub use write::{Write, WriteOptions, WriteResult};

/// Seconds since the Unix epoch.
#[must_use]
pub fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}
