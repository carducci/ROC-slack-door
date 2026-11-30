# What was said while the door was away

## Why

On 2026-11-29 Tamariz, the machine the door runs on, was offline from 13:17Z to 22:12Z. The door
retried `apps.connections.open` every minute, failing on DNS and then on TLS through the network the
machine was on. While it was away, David posted in Slack. Socket Mode keeps nothing for a client that
isn't connected: Slack retries an unacknowledged event a few times over minutes and then drops it. So
David's message never reached the inbox, and Dax never saw it. Michael noticed it, not the team.

There is a second gap. While the door can't reach Slack, `urn:slack:channel:{name}:inbox` answers
with what it holds, usually nothing, so Dax's tick reads `inbox 0`, not `inbox unreadable`. The tick
treats an unreadable inbox as a flag (carducci#507) so that a broken Slack can't hide Michael's
messages, but a disconnected door looks like an empty one.

Found by Michael, 2026-11-29 22:45Z. Designed with Pax the same evening. Merging this change is
Michael's acceptance.

## What Changes

- **Catch up on every connection.** When a Socket Mode connection says `hello`, the door reads each
  declared channel's history after its watermark (`conversations.history`). It also reads the replies
  of every thread with a reply after the watermark (`conversations.replies`), including threads opened
  before it. Each message that is not delivered yet goes through the inbox exactly as if it had been
  heard live, oldest first: the same speakers, the same keys, the same at-most-once.
- **A watermark per channel.** The door keeps the newest message time it has heard or read in each
  channel, durably, in `seen.tsv` in the state directory. A channel with no watermark (the first
  start, or a newly declared channel) is not caught up: its watermark becomes the time of the first
  connection, so turning the door on never floods the inbox with a channel's past.
- **A message is delivered once, however it arrived.** At-most-once is by the event id and also by
  the message's channel and time, so a message heard live and read again by a catch-up lands once.
- **A disconnected door says so.** Once Socket Mode has had no working connection for 2 minutes,
  Sourcing a channel's inbox is refused as unavailable (`slack-disconnected`, naming since when), so
  Dax's tick reads `inbox unreadable`. Deleting a tuple still works. The first connection after a
  start gets the same 2 minutes.

Not in this change: reactions added while the door was away. History shows the reactions on a
message, but not when each was added, so they can't be told apart from reactions already delivered.
A reaction that matters (a #fixme state) is set again by whoever cares. Edits and deletions are
still not heard.

## Impact

- `artifacts/slack`: `SlackTransport` gains `history`; `FakeSlack` serves it; `Inbox` dedups by
  (channel, ts) as well and keeps the watermarks; a catch-up function turns history into events.
- `artifacts/door`: `socket.rs` tells the main loop about each `hello` and each lost connection;
  `main.rs` runs the catch-up on `hello`; `web_api.rs` implements `history` with cursor paging;
  `serve.rs` refuses an inbox Source while disconnected.
- The Slack app needs no new scope: `conversations.replies`, which the door already calls, needs the
  same `channels:history` (and `groups:history` for a private channel) as `conversations.history`.
