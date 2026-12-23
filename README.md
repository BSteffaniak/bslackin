# bslackin

Slack from your terminal, for people and agents. bslackin acts as you, through
a Slack app that belongs to your workspace.

- `bslackin` opens a full-screen Slack client built on
  [bmux](https://github.com/BSteffaniak/bmux), with a docked assistant.
- `bslackin <command>` reads and writes Slack from scripts and agents.
- `bslackin mcp` and the [Bcode](https://github.com/BSteffaniak/bcode) plugin
  give the same tools to AI clients.

## Install

```sh
cargo install --path packages/bslackin
```

Bcode, which runs the assistant, is built in, so a first build takes a while.
To use an installed Bcode instead, or to build only the command line:

```sh
cargo install --path packages/bslackin --no-default-features --features assistant
cargo install --path packages/bslackin --no-default-features
```

## Sign in

```sh
bslackin login
```

The first person in a workspace is walked through creating the Slack app:
bslackin opens Slack's page with everything filled in, and you paste back the
app's client ID. Your workspace may require an admin to approve the app.

After that, teammates need one command. The client ID is not a secret:

```sh
bslackin login --client-id 1234567890.1234567890
```

Over SSH, add `--no-browser`. After creating the app, sign-in also walks you
through the app-level token that live updates need; Slack only gives it out on
the app's settings page. Without it bslackin polls. Add it later with
`bslackin login --app-token`. That token carries the events of everyone who
uses the app, so keep it to yourself.

Tokens are kept in the OS keychain, or in an sshenv vault with `--store vault`.
In CI, set `BSLACKIN_USER_TOKEN` (and `BSLACKIN_APP_TOKEN`).

## Terminal UI

Run `bslackin`. The first time, it signs you in.

| Key | |
|---|---|
| `ctrl-k` | Jump to a channel or person |
| `alt-down` | Next unread conversation |
| `esc`, then `j`/`k` | Browse messages |
| `t` `r` `e` `d` | Reply in a thread, react, edit, delete |
| `up` in an empty message | Edit your last message |
| `@` `#` `:` | Complete people, channels and emoji |
| `ctrl-s` | Search Slack |
| `ctrl-o` | Assistant |
| `ctrl-p`, `?` | Commands, every key |

The mouse works everywhere: click reactions, links and threads, drag pane
borders, scroll. Images show in terminals with Kitty, iTerm2 or Sixel graphics,
and as colored blocks elsewhere.

**The assistant** sees the open conversation and can read the rest of Slack.
It can summarize a thread, tell you what you missed, or draft a reply into
your composer. Anything it wants to send, change or delete is shown to you
first and happens only after you press `y`. What it reads goes to the AI model
you chose in Bcode.

Settings are in the file `bslackin config-path` prints:

```toml
[ui]
theme = "aubergine"    # ctrl-p, "theme" previews them all
images = true
mark-read = true       # when you have seen the newest message

[keys]                 # `bslackin keys` prints every key
"search" = ["/", "ctrl+f"]
```

## Command line

```sh
bslackin unread                                  # what you missed, DMs first
bslackin history '#general' -n 20 --after 2h
bslackin thread 'https://acme.slack.com/archives/C…/p…'
bslackin search 'from:@ann deploy' --newest
bslackin send '#general' 'Deploy finished :tada:'
git log -5 --oneline | bslackin reply '#general:1718000000.123456' -
bslackin react '#general:1718000000.123456' eyes
bslackin upload report.pdf --to '#general' -m 'Q3 numbers'
bslackin listen --in '#general'                  # one JSON object per line
```

Every command takes `--json`. `bslackin --help` lists the exit codes.

## Agents

[`skills/bslackin/SKILL.md`](skills/bslackin/SKILL.md) teaches agents to use
bslackin on the command line. Copy or link it into your agent's skills folder.

MCP clients can run bslackin as a server instead. For Claude Code:

```sh
claude mcp add slack -- bslackin mcp
```

The Bcode plugin is `packages/bcode_plugin`. From a Bcode checkout:

```sh
scripts/stage-plugin.py ../bslackin/packages/bcode_plugin ~/.config/bcode/plugins --release
```

Reading works right away. Bcode keeps a plugin's writing tools off until you
enable them in `bcode.toml`, and then asks before each one:

```toml
[agent.build.tools]
"slack.write" = true
```

**Agents can only read until you say otherwise.** The policy applies to every
command, the MCP server and the Bcode plugin, but not to the terminal UI:

```sh
bslackin policy set --write --in '#bot-playground' --in @ann --allow send --allow react
bslackin policy set --read-only
```

`--dry-run` shows what a write would do and whether the policy allows it.
The policy keeps agents within the limits you chose, but it is not a sandbox:
a program that can edit bslackin's configuration file can change it.

## What is stored

People and conversation names are cached so commands start quickly. Messages
are never written to disk by bslackin. The terminal UI also remembers your
theme, layout, favorites and recent conversations, but not unsent drafts.

Conversations with the assistant are the exception: Bcode saves them like any
other Bcode conversation, including the messages the assistant read.

## Limits

- `unread` checks conversations one at a time, because Slack has no call for
  all unread messages. Slack allows about 50 checks a minute.
- Without an app-level token, or while another bslackin is listening, `listen`
  polls the conversations you name and reports only new messages. The terminal
  UI then checks the open conversation every 5 seconds and the others in turn.

## Development

```sh
direnv allow   # or: nix develop
cargo nextest run --no-fail-fast
```

See [AGENTS.md](AGENTS.md) for conventions and required checks.

## License

[MPL-2.0](LICENSE)
