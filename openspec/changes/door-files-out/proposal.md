# Files out: posting a file into a thread

## Why

The door can receive files (`channel-files`) but can't send one. Michael added `files:write` to the
Slack app on 2026-11-21 so Dax can show people things in a thread (a screenshot of a fix, a mockup,
a PDF report) instead of pasting links (`ikigai-slack#430`). Until the door serves an upload, Dax's
instructions tell it to link the artifact.

Planned with Michael in a Pax session, 2026-11-30 (pax-explore on `ikigai-slack#430`). Builds on
`channel-files`, which is archived into `openspec/specs/files`.

## What Changes

- **A thread takes files.** Writing bytes to `urn:slack:channel:{name}:thread:{key}:file` stores
  them by their content, checks their type and size from the bytes, uploads them into the thread,
  and answers the file's address, `urn:slack:channel:{name}:file:b3:{hex}`.
- **A kept file can be posted by its hash.** The same write with `b3={hex}` and no bytes posts a
  file the door already holds in that channel. A file path is never accepted.
- **The same bytes in the same thread post once.** A second write of identical bytes to a thread
  posts nothing and answers the same address, so a retried call can't post duplicates.
- **The name is for display only.** An optional `name=` is the filename Slack shows; without it the
  door names the file from its hash and type (`d4cdbfb9.png`). The address stays the identity.
- **The first file opens the thread**, as the first text post does today.
- **Posting has its own capability**, `urn:cap:slack:channel:{name}:file:post`, separate from
  posting text, reading files and deleting them. The door serves it for every channel; a grant
  decides who holds it.
- **Outgoing files have their own limit**, separate from what a channel accepts from people:
  images and PDF up to 10 MB by default. `#gonk-chat` takes no files from people, and Dax can still
  post a mockup there.

## Resource map

| set | name | kind | how |
|---|---|---|---|
| a thread's files | `urn:slack:channel:{name}:thread:{key}:file` | sink | new: bytes on stdin, or `b3={hex}`; answers the file's address |
| a channel's files | `urn:slack:channel:{name}:file:b3:{hex}` | atom | exists (`channel-files`); a posted file is indexed here too, so it reads back the same way |
| posted files | the door's record of (thread, hash) → Slack file id | space | new, in the state directory; it makes the post idempotent |
| capability | `urn:cap:slack:channel:{name}:file:post` | grant | new |

The upload itself is code: Slack's external upload is two calls (`files.getUploadURLExternal`, a
PUT of the bytes, `files.completeUploadExternal` with the channel and thread `ts`), which no
composition of the door's existing resources can make.

## Impact

- Artifacts: `slack`, `door`
- Modified specs: `files` (posting, its capability, the idempotence), `configuration` (the outgoing
  limit).
- The sniffer learns PDF (`%PDF-`); it knows only the four image types today.
- Slack scope `files:write` is already on the app (Michael, 2026-11-21).
- Disk on Tamariz: posted files are kept under the door's state directory with received ones, and
  the same retention applies.

## Variances

None.

## Out of scope

- Posting at the top level of a channel, outside a thread.
- Types other than images and PDF.
- Deleting a posted file from Slack.
- A caption on the upload (`initial_comment`): text goes through the thread's existing sink.
- The "did not answer with a contract" warning every `dax-slack` call prints: the door's resource
  descriptions, a fix of its own.

## Before it starts

Nothing: `files:write` is on the Slack app.

After it merges: Michael deploys the door; Pax grants Dax `file:post` on `gonk-chat` and `fixme` and
adds the posting lines to Dax's instructions (the text is in design.md).

## Builds on

None (`channel-files` is merged and archived).
