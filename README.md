# bslackin

Slack from your terminal, for people and agents. bslackin acts as you, through
a Slack app that belongs to your workspace.

The command line works today. A full-screen interface built on
[bmux](https://github.com/BSteffaniak/bmux), a Bcode plugin and an MCP server
are planned.

## Install

```sh
cargo install --path packages/bslackin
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

Over SSH, add `--no-browser`. For live events, also run
`bslackin login --app-token`. That token carries the events of everyone who
uses the app, so keep it to yourself.

Tokens are kept in the OS keychain, or in an sshenv vault with `--store vault`.
In CI, set `BSLACKIN_USER_TOKEN` (and `BSLACKIN_APP_TOKEN`).

## Use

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
bslackin. Copy or link it into your agent's skills folder.

**Agents can only read until you say otherwise.** The policy applies to every
command, yours included:

```sh
bslackin policy set --write --in '#bot-playground' --in @ann --allow send --allow react
bslackin policy set --read-only
```

`--dry-run` shows what a write would do and whether the policy allows it.
The policy keeps agents within the limits you chose, but it is not a sandbox:
a program that can edit bslackin's configuration file can change it.

## What is stored

People and conversation names are cached so commands start quickly. Messages
are never written to disk.

## Limits

- `unread` checks conversations one at a time, because Slack has no call for
  all unread messages. Slack allows about 50 checks a minute.
- Without an app-level token, or while another bslackin is listening, `listen`
  polls the conversations you name and reports only new messages.

## Development

```sh
direnv allow   # or: nix develop
cargo nextest run --no-fail-fast
```

See [AGENTS.md](AGENTS.md) for conventions and required checks.

## License

[MPL-2.0](LICENSE)
