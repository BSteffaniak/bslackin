//! Command-line arguments.

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};

/// Slack from your terminal, for people and agents.
///
/// Without a command, opens the terminal UI.
///
/// Conversations are named `#channel`, `@person`, by ID, or by Slack link.
/// Messages are named by Slack link or `<channel>:<ts>` (the `ref` field in
/// JSON output).
///
/// Exit codes: 0 success, 1 failure, 2 bad input, 3 not signed in, 4 refused
/// by the write policy or unconfirmed, 5 not found, 6 rate limited or
/// unreachable.
#[derive(Debug, Parser)]
#[command(name = "bslackin", version, about)]
pub struct Cli {
    /// Profile to use (defaults to the configured default).
    #[arg(short, long, global = true, env = "BSLACKIN_PROFILE")]
    pub profile: Option<String>,
    /// Print JSON, and errors as JSON on stderr.
    #[arg(long, global = true)]
    pub json: bool,
    /// Log more to stderr (-v, -vv).
    #[arg(short, long, global = true, action = clap::ArgAction::Count)]
    pub verbose: u8,
    /// The command; without one the terminal UI opens.
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// List conversations.
    Channels(ChannelsArgs),
    /// Read a conversation's latest messages, oldest first.
    History(HistoryArgs),
    /// Read a thread, given any of its messages.
    Thread(ThreadArgs),
    /// Search messages with Slack's syntax (`from:@ann in:#general`).
    Search(SearchArgs),
    /// Read unread messages, direct messages first.
    Unread(UnreadArgs),
    /// Find people.
    Users {
        /// Part of a name or handle.
        query: Option<String>,
    },
    /// Print the link to a message.
    Permalink {
        /// The message.
        message: String,
    },
    /// Download shared files.
    #[command(subcommand)]
    Files(FilesCommand),
    /// Print events as they happen, one JSON object per line.
    Listen {
        /// Only this conversation (repeatable).
        #[arg(long = "in", value_name = "CONVERSATION")]
        places: Vec<String>,
    },

    /// Serve Slack tools to an AI client over MCP (stdin and stdout).
    Mcp,

    /// Post a message.
    Send(SendArgs),
    /// Reply in a thread.
    Reply(ReplyArgs),
    /// Send a direct message.
    Dm {
        /// The person.
        person: String,
        /// The text; `-` reads stdin.
        text: String,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Replace the text of one of your messages.
    Edit {
        /// The message.
        message: String,
        /// The new text; `-` reads stdin.
        text: String,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Delete one of your messages.
    Delete {
        /// The message.
        message: String,
        /// Confirm.
        #[arg(short, long)]
        yes: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Add a reaction.
    React {
        /// The message.
        message: String,
        /// The emoji's name.
        emoji: String,
        /// Remove it instead.
        #[arg(long)]
        remove: bool,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Share a file.
    Upload(UploadArgs),
    /// Mark a conversation as read up to a message.
    MarkRead {
        /// The last read message.
        message: String,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Set or clear your status.
    #[command(subcommand)]
    Status(StatusCommand),

    /// Sign in with your browser.
    Login(LoginArgs),
    /// Sign in with a teammate's join code, then open the terminal UI.
    Join {
        /// The code from `bslackin invite`. It is not a secret.
        code: String,
        /// How to sign in.
        #[command(flatten)]
        how: JoinArgs,
    },
    /// Print the command teammates run to join.
    Invite,
    /// Share live updates with teammates from a server.
    #[command(subcommand)]
    Hub(HubCommand),
    /// Remove a profile and its tokens from this machine.
    Logout {
        /// Also revoke the token at Slack, signing out other machines too.
        #[arg(long)]
        revoke: bool,
    },
    /// Show who is signed in.
    Whoami,
    /// Show or change what agents may write.
    #[command(subcommand)]
    Policy(PolicyCommand),
    /// Manage profiles.
    #[command(subcommand)]
    Profile(ProfileCommand),
    /// Print the Slack app's manifest.
    Manifest,
    /// Print the configuration file's path.
    ConfigPath,
    /// Print every key of the terminal UI, as `[keys]` in config.toml.
    #[cfg(feature = "tui")]
    Keys,
}

/// Flags of every write.
#[derive(Debug, Clone, Copy, Args)]
pub struct WriteArgs {
    /// Only show what would happen, and whether the policy allows it.
    #[arg(long)]
    pub dry_run: bool,
}

/// `channels`.
#[derive(Debug, Args)]
pub struct ChannelsArgs {
    /// Part of a name.
    pub query: Option<String>,
    /// Only these kinds (repeatable).
    #[arg(short, long = "kind", value_enum)]
    pub kinds: Vec<Kind>,
    /// Include public channels you are not in.
    #[arg(short, long)]
    pub all: bool,
}

/// Kinds of conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Kind {
    /// Public channels.
    Public,
    /// Private channels.
    Private,
    /// Direct messages.
    Im,
    /// Group direct messages.
    Mpim,
}

/// Which messages.
#[derive(Debug, Args)]
pub struct RangeArgs {
    /// At most this many messages.
    #[arg(short = 'n', long, default_value_t = 50)]
    pub limit: usize,
    /// After this time: `2h`, `3d`, a date, RFC 3339 or a message's ts.
    #[arg(long)]
    pub after: Option<String>,
    /// Before this time.
    #[arg(long)]
    pub before: Option<String>,
    /// Continue from an earlier result's `next_cursor`.
    #[arg(long)]
    pub cursor: Option<String>,
}

/// `history`.
#[derive(Debug, Args)]
pub struct HistoryArgs {
    /// The conversation.
    pub conversation: String,
    #[command(flatten)]
    pub range: RangeArgs,
}

/// `thread`.
#[derive(Debug, Args)]
pub struct ThreadArgs {
    /// Any message in the thread.
    pub message: String,
    #[command(flatten)]
    pub range: RangeArgs,
}

/// `search`.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// The query.
    pub query: String,
    /// Results per page (at most 100).
    #[arg(short = 'n', long, default_value_t = 20)]
    pub limit: usize,
    /// The page.
    #[arg(long, default_value_t = 1)]
    pub page: u64,
    /// Newest first instead of best match first.
    #[arg(long)]
    pub newest: bool,
}

/// `unread`.
#[derive(Debug, Args)]
pub struct UnreadArgs {
    /// Only this conversation (repeatable).
    #[arg(long = "in", value_name = "CONVERSATION")]
    pub places: Vec<String>,
    /// Check at most this many conversations. Slack allows about 50 a minute.
    #[arg(short = 'n', long, default_value_t = 40)]
    pub limit: usize,
}

/// `files`.
#[derive(Debug, Subcommand)]
pub enum FilesCommand {
    /// Download a file.
    Get {
        /// The file's ID (`F…`).
        id: String,
        /// Where to save it: a file or an existing folder.
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Replace an existing file.
        #[arg(short, long)]
        force: bool,
    },
}

/// `send`.
#[derive(Debug, Args)]
pub struct SendArgs {
    /// The conversation.
    pub conversation: String,
    /// The text, in Slack's mrkdwn; `-` reads stdin. Mention with `<@ID>`.
    pub text: String,
    #[command(flatten)]
    pub write: WriteArgs,
}

/// `reply`.
#[derive(Debug, Args)]
pub struct ReplyArgs {
    /// Any message in the thread, or the message to start one on.
    pub message: String,
    /// The text; `-` reads stdin.
    pub text: String,
    /// Also show the reply in the channel.
    #[arg(long)]
    pub broadcast: bool,
    #[command(flatten)]
    pub write: WriteArgs,
}

/// `upload`.
#[derive(Debug, Args)]
pub struct UploadArgs {
    /// The file.
    pub path: PathBuf,
    /// The conversation, or a message to share it in that thread.
    #[arg(long)]
    pub to: String,
    /// Text to post with it.
    #[arg(short, long)]
    pub message: Option<String>,
    #[command(flatten)]
    pub write: WriteArgs,
}

/// `status`.
#[derive(Debug, Subcommand)]
pub enum StatusCommand {
    /// Set your status.
    Set {
        /// The text.
        text: String,
        /// The emoji's name.
        #[arg(short, long, default_value = "speech_balloon")]
        emoji: String,
        /// Clear it after this long (`30m`, `2h`, `1d`).
        #[arg(long = "for", value_name = "DURATION")]
        duration: Option<String>,
        #[command(flatten)]
        write: WriteArgs,
    },
    /// Clear your status.
    Clear {
        #[command(flatten)]
        write: WriteArgs,
    },
}

/// Flags of `join`.
#[derive(Debug, Args)]
pub struct JoinArgs {
    /// Do not open a browser: print the address, then paste where it leads
    /// (over SSH).
    #[arg(long)]
    pub no_browser: bool,
    /// Where to keep tokens.
    #[arg(long, value_enum)]
    pub store: Option<Store>,
}

/// `hub` commands.
#[derive(Debug, Subcommand)]
pub enum HubCommand {
    /// Run the hub. Needs the app-level token in `BSLACKIN_APP_TOKEN`, or in
    /// the profile.
    Serve {
        /// The `https://` address people reach it at.
        #[arg(long)]
        url: String,
        /// Where to listen; a proxy in front adds HTTPS.
        #[arg(long, default_value = "127.0.0.1:8787")]
        listen: String,
        /// Where its data is.
        #[command(flatten)]
        place: HubPlace,
    },
    /// Get live updates on this computer from a hub.
    Connect {
        /// Its `https://` address.
        url: String,
    },
    /// Stop using the hub on this computer.
    Disconnect,
    /// On the server: list the computers it lets in.
    Devices {
        /// Where its data is.
        #[command(flatten)]
        place: HubPlace,
    },
    /// On the server: shut out a computer, or all of a person's.
    Revoke {
        /// A computer's ID from `hub devices`, or a user ID.
        id: String,
        /// Where its data is.
        #[command(flatten)]
        place: HubPlace,
    },
}

/// Where a hub keeps its data.
#[derive(Debug, Args)]
pub struct HubPlace {
    /// Directory for the list of computers it lets in.
    #[arg(long, value_name = "DIRECTORY")]
    pub data: Option<std::path::PathBuf>,
}

/// `login`.
#[derive(Debug, Default, Args)]
pub struct LoginArgs {
    /// The Slack app's client ID. A teammate who has set bslackin up can
    /// share theirs; it is not a secret.
    #[arg(long, env = "BSLACKIN_CLIENT_ID")]
    pub client_id: Option<String>,
    /// Do not open a browser: print the address, then paste where it leads
    /// (over SSH).
    #[arg(long)]
    pub no_browser: bool,
    /// Paste a User OAuth Token from the app's settings instead.
    #[arg(long, conflicts_with_all = ["client_id", "no_browser"])]
    pub token: bool,
    /// Only add the app-level token, for live events.
    #[arg(long, conflicts_with_all = ["client_id", "no_browser", "token"])]
    pub app_token: bool,
    /// Where to keep tokens.
    #[arg(long, value_enum)]
    pub store: Option<Store>,
}

/// Secret stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Store {
    /// The OS keychain.
    Keychain,
    /// An sshenv vault.
    Vault,
}

/// `policy`.
#[derive(Debug, Subcommand)]
pub enum PolicyCommand {
    /// Show the policy.
    Show,
    /// Replace the policy. Asks for confirmation at the terminal.
    Set {
        /// Refuse every write.
        #[arg(long, conflicts_with_all = ["write", "channels", "operations"])]
        read_only: bool,
        /// Allow writes.
        #[arg(long, required_unless_present = "read_only")]
        write: bool,
        /// Only to this conversation: `#name`, `@handle` or ID (repeatable).
        #[arg(long = "in", value_name = "CONVERSATION")]
        channels: Vec<String>,
        /// Only this operation (repeatable).
        #[arg(long = "allow", value_name = "OPERATION", value_enum)]
        operations: Vec<Operation>,
    },
}

/// Write operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Operation {
    /// Post messages and replies.
    Send,
    /// Edit messages.
    Edit,
    /// Delete messages.
    Delete,
    /// Add and remove reactions.
    React,
    /// Upload files.
    Upload,
    /// Mark conversations as read.
    MarkRead,
    /// Change your status.
    Status,
}

/// `profile`.
#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// List profiles.
    List,
    /// Set the default profile.
    Use {
        /// Profile name.
        name: String,
    },
}
