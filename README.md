# ROC-slack-door

A module for [ikigai](https://github.com/ikigai-rs), maintained by Michael Carducci. It isn't
part of the ikigai-rs project; parts that prove themselves will be offered there.

Slack conversations as resources, the resource-oriented (ROC) way. A program names a
conversation, writes to it, reads it back, and finds people's replies waiting in an inbox; it
does all of that with the same five verbs it uses for everything else. Channel ids, message
timestamps, Socket Mode envelopes, retries, and rate limits stay behind the names, so a program
written against them can move to another chat system by swapping the door underneath it.

> **Status: built, not yet run against Slack.** The first change,
> [`slack-resources`](openspec/changes/archive/2026-10-19-slack-resources/proposal.md), says what
> this does. The library, the door, and the Unix socket are in `main`; the live connection
> and the first mount from another kernel are still to be checked by hand.

## The resources (proposed)

| Name | Verbs | What it is |
|---|---|---|
| `urn:slack:channel:{name}:thread:{key}` | source, sink, exists | A conversation, named by a key the caller chooses. The first write opens it as a new message in the channel; later writes reply in the thread. Reading returns the conversation as JSON, with no Slack ids in it. |
| `urn:slack:channel:{name}:thread:{key}:file` | sink, gated by `urn:cap:slack:channel:{name}:file:post` | Posts an image, a PDF or an MP4 into the thread, from the bytes written or from `b3=` a file the channel holds, and answers the file's `urn:slack:channel:{name}:file:b3:{hex}`. The same bytes in the same thread post once. |
| `urn:slack:channel:{name}:thread:{key}:reaction:{reaction}` | sink, delete | A reaction on the thread's opening message (`white_check_mark`, for example). |
| `urn:slack:channel:{name}:inbox` ([ikigai-intray](https://crates.io/crates/ikigai-intray)) | Source and Delete, gated by `urn:cap:slack:channel:{name}:read`; every other verb, Sink included, is refused | Where replies and reactions from a channel's speakers land, tagged with the thread's key. A speaker's message that starts a new conversation is recorded as a thread and lands under a key the door mints (`m-` and its time, e.g. `m-1700000000-000001`), so a reply goes under it. |

Three capabilities gate the verbs, each scoped to the channel it acts in:
`urn:cap:slack:channel:{name}:read` (a thread, and the inbox), `urn:cap:slack:channel:{name}:post`
and `urn:cap:slack:channel:{name}:react`. A host can let one caller read and another post, and
let a caller post in one channel and not in another.

The specs say exactly what each resource does:
[threads](openspec/specs/threads/spec.md),
[reactions](openspec/specs/reactions/spec.md),
[inbox](openspec/specs/inbox/spec.md), and
[configuration](openspec/specs/configuration/spec.md).
The [`channel-resources`](openspec/changes/archive/2026-11-21-channel-resources/proposal.md) change
that wrote them is archived.

## Two pieces

- **`artifacts/slack`** is the library crate, `roc-slack-door`. It holds the space, its endpoints, and their
  descriptions, written against a `SlackTransport` trait; every scenario runs against a fake
  transport, with no network.
- **`artifacts/door`** is the binary, the program `roc-slack-door` (package
  `roc-slack-door-server`). It holds the Socket Mode connection (outbound only, so the
  machine running it needs no public URL), reads its configuration, writes the inbox, and serves
  the space over a Unix socket or QUIC for another kernel to mount.

The tokens, the workspace, the channel, the allowed people, and the bot's name belong to
whoever runs the door; they arrive as configuration. Nothing in this repository names one.

## Running the door

Every value below is a placeholder. Use your own, and keep the tokens out of the repository,
out of the shell history, and out of any file another user can read.

### 1. Create the Slack app

Create a Slack app from a manifest in your workspace, with these settings:

```yaml
display_information:
  name: <bot name>
features:
  bot_user:
    display_name: <bot name>
oauth_config:
  scopes:
    bot:
      - chat:write
      - files:read
      - files:write
      - groups:history
      - reactions:read
      - reactions:write
settings:
  event_subscriptions:
    bot_events:
      - message.groups
      - reaction_added
  socket_mode_enabled: true
```

`files:read` lets the door download the files a speaker posts, and `files:write` lets it upload
the files a caller posts into a thread. An app installed before either was added needs the scope
added and the app reinstalled; the bot token is checked then to still work.

Reading a kept file takes `urn:cap:slack:channel:<name>:file:read`, deleting one takes
`urn:cap:slack:channel:<name>:file:delete`, and posting one into a thread takes
`urn:cap:slack:channel:<name>:file:post`. Each is separate from the others and from posting text
(`…:post`), so a caller holding only one of them cannot do another: grant `file:post` only for the
channels a caller may post files in.

Install the app to the workspace. Then make a private channel for the door, and invite the bot
to it (`/invite @<bot name>`).

### 2. Collect the two tokens and the ids

- **Bot token** (`xoxb-…`): the app's *OAuth & Permissions* page, after installing.
- **App-level token** (`xapp-…`): *Basic Information*, *App-Level Tokens*, with the
  `connections:write` scope.
- **Channel ids** (`C0000000000`): each channel's details, at the bottom. Invite the bot to
  every channel the door serves.
- **Speakers** (`U0000000000`, comma separated): each channel's allowed people, from each
  person's profile, *More*, *Copy member ID*.

### 3. Configure the door

Write `KEY=VALUE` lines to a file only you can read (`chmod 600`):

```sh
SLACK_BOT_TOKEN=xoxb-<your bot token>
SLACK_APP_TOKEN=xapp-<your app-level token>
SLACK_CHANNELS=gonk-chat,fixme
SLACK_CHANNEL_GONK_CHAT_ID=C0000000000
SLACK_CHANNEL_GONK_CHAT_SPEAKERS=U0000000000,U0000000001
SLACK_CHANNEL_FIXME_ID=C0000000001
SLACK_CHANNEL_FIXME_SPEAKERS=U0000000002
SLACK_CHANNEL_FIXME_FILE_TYPES=image/png,image/jpeg,image/gif,image/webp
SLACK_CHANNEL_FIXME_FILE_MAX_BYTES=10485760
ROC_STATE_DIR=/home/<you>/.local/state/roc-slack-door
```

`SLACK_CHANNELS` lists the channels by the names you give them (1 to 40 lowercase letters,
digits and `-`); those names are what appear in the resources, as
`urn:slack:channel:gonk-chat:thread:<key>`. For each name, `SLACK_CHANNEL_<NAME>_ID` is its Slack
channel id and `SLACK_CHANNEL_<NAME>_SPEAKERS` the people whose messages reach its inbox, with
the name in capitals and `-` as `_`. Environment variables of the same names override the file.
The door refuses to start and names whatever is missing or wrong: a token, the state directory,
no channel, a name that is invalid or repeated, a channel with no id or no speakers. It also
refuses the retired `SLACK_CHANNEL`, `SLACK_ALLOWED_USERS` and `ROC_INBOX_SPACE`, naming what
replaces each.

A channel accepts no files unless it lists them. `SLACK_CHANNEL_<NAME>_FILE_TYPES` is a comma
separated list of media types (the door must be able to detect each from a file's bytes:
`image/png`, `image/jpeg`, `image/gif`, `image/webp`), and `SLACK_CHANNEL_<NAME>_FILE_MAX_BYTES`
the size limit, a positive number. A list with no limit, or a type the door can't detect, stops the
start and names the channel. The door decides a file's type from its bytes and ignores the name and
the type Slack reports; a file of another type, or over the limit, is refused and not stored. Files
are kept once, by content, under `objects/` in the state directory, and read at
`urn:slack:channel:<name>:file:b3:<hex>` with `urn:cap:slack:channel:<name>:file:read`.

What the door posts is set apart from what a channel accepts from people, once for every channel:

```sh
SLACK_POST_FILE_TYPES=image/png,image/jpeg,image/gif,image/webp,application/pdf,video/mp4
SLACK_POST_FILE_MAX_BYTES=10485760
```

Those are the defaults, images, PDF and MP4 up to 10 MB, and hold when the lines are left out; a
channel that lists no file types, such as `gonk-chat` above, still takes files posted into its
threads. An MP4 is known by its `ftyp` box and an MP4 brand (`isom`, `iso2`, `iso4`–`iso6`,
`mp41`, `mp42`, `avc1`); QuickTime, M4A audio and HEIC images share the box and are refused. A host
that doesn't want video posted lists the types without `video/mp4`. A type the door can't detect
(only those six), or a limit that isn't a positive number of bytes, stops the start and names the
setting. A caller holding
`urn:cap:slack:channel:<name>:file:post` posts a file into a thread by writing its bytes to
`urn:slack:channel:<name>:thread:<key>:file`, or `b3=<hex>` with no bytes for a file the channel
already holds; `name=<shown-name>` is the filename Slack shows, and only that, with the sniffed
type's extension added when it doesn't end in it (`invoice.html` holding a PDF shows as
`invoice.html.pdf`). The door checks the
type and size from the bytes, keeps the file like a received one, uploads it (a key with no thread
opens one) and answers `urn:slack:channel:<name>:file:b3:<hex>`. The same bytes in the same thread
post once: each post is recorded in `files/<name>.posted.tsv` in the state directory.

### 4. Run it as a user service

Build the binary (`cargo build --release -p roc-slack-door-server`), then put it under systemd:

```ini
# ~/.config/systemd/user/roc-slack-door.service
[Unit]
Description=roc-slack-door: Slack conversations as ikigai resources

[Service]
ExecStart=%h/src/ROC-slack-door/target/release/roc-slack-door --config %h/.config/roc-slack-door/door.env
Restart=on-failure
RestartSec=5

[Install]
WantedBy=default.target
```

```sh
systemctl --user daemon-reload
systemctl --user enable --now roc-slack-door
journalctl --user -u roc-slack-door -f
```

The door writes its socket to `door.sock` in the state directory. The log should say
`serving …/door.sock`; a `connection lost` line with `invalid_auth` means a token is wrong.

### 5. Mount it from another kernel

Another ikigai kernel mounts the socket once, under an alias prefix:

```sh
ikigai --mount "urn:sd:=<state dir>/door.sock"
```

Then it names the resources through the alias: `urn:sd:slack:channel:<name>:thread:<key>` for a
thread, `urn:sd:slack:channel:<name>:inbox` for that channel's inbox, and
`urn:sd:slack:channel:<name>:thread:<key>:reaction:<reaction>` for a reaction. One alias mount
serves every channel, because `--mount` strips its prefix (`urn:slack:channel:<name>:thread:x`
would reach the door as `urn:channel:<name>:thread:x`, which it does not serve). The door does not
serve `urn:space:{name}` at all: each inbox is reached only at its channel name, under that
channel's `read` capability, so mount nothing under `urn:space:`.

Only the machine that runs the door should hold the socket; the socket is not a network
address, and it is not exposed beyond that machine.

## The spec is the tests

What this does is written in `openspec/`. Every `#### Scenario:` there has an entry in
`openspec/vectors.json`, the tests run every entry, and `tests/test_specs_and_vectors.py` fails
when a scenario has no vector or a vector names no scenario. The documentation can't drift from
the code without CI saying so.

A change in behavior starts as a folder under `openspec/changes/`: its scenarios first, then
their vectors, then the code. When the change is done, it is archived into `openspec/specs/`.

## Working on it

[`AGENTS.md`](AGENTS.md) holds the rules every person and agent here works by. Work is claimed
on a [gonk](https://github.com/ikigai-rs/ikigai-gonk) ledger before anyone writes; every change
goes through a pull request with green CI; every commit uses
[Arlo's Commit Notation](https://github.com/RefactoringCombos/ArlosCommitNotation) and is a
microcommit. Pull requests are merged with a merge commit or rebased, never squashed, so the
microcommits reach `main` intact.

```sh
python3 scripts/test.py             # every test, as CI runs them
python3 tools/gonk.py next          # what is ready on this repository's ledger
```

The repository was generated by
[ikigai-gonk-starter](https://github.com/ikigai-rs/ikigai-gonk-starter)'s `tools/new.py`.

## Licence

Dual-licensed under [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), at your option.
