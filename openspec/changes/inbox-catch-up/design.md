# Design: catching up after the door was away

## The watermark

`seen.tsv` in the state directory holds one line per declared channel: the channel's Slack id, a tab,
and the newest message `ts` the door has heard live or read in a catch-up. It is written the way
`threads.tsv` is (a temporary file, synced, renamed), after each delivery batch, not per event. A
message heard live raises it as well, so a short drop catches up only the gap. The watermark only
moves forward.

On a `hello`, a channel with no line gets one with the current time and catches up nothing. A
watermark more than 7 days old is read as 7 days ago, so a door that was off for a month delivers
its last week, never its whole past.

## What a catch-up reads

For each declared channel, oldest first:

1. `conversations.history` with `oldest` = now minus 7 days, never earlier, following `next_cursor`, at
   most 1000 messages. A top-level message after the watermark is a candidate. A message whose
   `latest_reply` is after the watermark is a thread with new replies, possibly opened before the
   watermark.
2. For each such thread, `conversations.replies` with `oldest` = the watermark. Each reply after the
   watermark is a candidate.

A candidate becomes an `Event::Message` with the id `catchup:<channel>:<ts>`, its channel, user, `ts`,
`thread_ts` (for a reply; none for a top-level message), text and files. It goes through
`Inbox::deliver_to`, which applies the speakers, the keys and at-most-once as it does for a live
event. A message with a subtype other than `file_share` is skipped, as `socket.rs` skips it. The
bound of 1000 is per channel and per catch-up. Reaching it is logged, and the watermark moves to the
newest message delivered, so the next connection reads the rest.

A Slack throttle (`RateLimited`) or an unreachable Slack stops the catch-up of that channel, leaves
its watermark where the last delivered message put it, and is logged. The next `hello` tries again.

## At most once by message

`delivered.txt` gains lines of the form `msg:<channel>:<ts>` beside the event ids. `deliver_to`
refuses an event whose id or whose `msg:` key is recorded, and records both before it returns the
delivery. A live event carries its own id and also gets a `msg:` key. Old `delivered.txt` files hold
only event ids and still load.

## Telling the inbox the door is away

`socket.rs` sends the main loop `Connected` on each `hello` and `Lost(time)` when a connection drops
or an open fails. The door keeps `connected_since` or `away_since`; `away_since` starts as the start
time. The kernel's inbox Source checks it: once the door has been away for 120 seconds, it answers
`Error::Unavailable` with a message that begins `slack-disconnected: ` and names `away_since` in UTC.
The tick's read then fails, which the tick already reports as `inbox unreadable`.

## Why not a socket buffer or the Events API

The Events API over HTTP retries for about an hour and needs a public address, which the door was
built to avoid. Neither replays nine hours. History is the only source that covers any gap, and the
door already holds the scopes it needs.

## Decisions

- Decided (Dax, ikigai-slack#474): history is read from now - 7 days, never earlier, per task 1.5 and
  the spec. A reply in a thread whose opening message is older than that isn't caught up.
