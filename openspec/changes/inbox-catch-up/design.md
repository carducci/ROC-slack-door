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

For each declared channel, at most 1000 messages read, history and replies together:

1. `conversations.history` with `oldest` = now minus 7 days, never earlier, and `latest` = the
   channel's resume point when it has one, following `next_cursor`. Slack answers the newest messages
   first. A top-level message after the watermark is a candidate. A message whose `latest_reply` is
   after the watermark is a thread with new replies, possibly opened before the watermark.
2. After each page, for each such thread in it, newest first, `conversations.replies` with `oldest` =
   the watermark. Each reply after the watermark is a candidate. A thread's replies are one read,
   taken whole, so the last read may pass the bound.

So what a catch-up leaves unread when it reaches the bound is always older than what it read. If
that includes top-level messages after the watermark, or a thread it found but did not read, it keeps
a resume point in `seen.tsv` (two more columns on the channel's line): `from`, the `latest` the next
catch-up reads before, and `top`, the newest message this stretch read. The watermark stays short of
the oldest unread message, held against live messages too, until the next connection reads the older
gap. Once that read reaches back to the watermark, the watermark moves to `top`, and the reads left
go to what was said after it. If the bound stops the read of history older than the watermark (the
search for older threads with new replies), nothing missed at the top level is unread, so there is no
resume point. The catch-up keeps a scan point instead (`scan` and two more columns): `from`, where
the scan stopped, and `after`, the watermark it scanned for replies after. The door logs one line,
`roc-slack-door: the thread scan of <channel> stopped at the bound of 1000 reads; ...`. The next
catch-up reads history only down to the watermark, then scans on before `from` for threads with a
reply after `after`, with the reads left, and moves the scan point to where it stops, until the scan
reaches 7 days ago and the scan point is cleared. So a reply in a thread opened before the watermark
lands on a later connection, however busy the week behind it. The watermark is not held for what
the scan has not reached: no reply there is known.

A candidate becomes an `Event::Message` with the id `catchup:<channel>:<ts>`, its channel, user, `ts`,
`thread_ts` (for a reply; none for a top-level message), text and files. It goes through
`Inbox::deliver_to`, which applies the speakers, the keys and at-most-once as it does for a live
event. A message with a subtype other than `file_share` is skipped, as `socket.rs` skips it. Every
candidate read is delivered, oldest first; the watermark moves with each one only up to the oldest
message the catch-up knows it left unread. The bound of 1000 is per channel and per catch-up.
Reaching it with missed messages unread is logged.

A Slack throttle (`RateLimited`) or an unreachable Slack stops the catch-up of that channel as the
bound does: what was read is delivered, the watermark stays short of what was not, a resume point is
kept when older messages are unread, and it is logged. The next `hello` tries again.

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
- Decided (Dax, ikigai-slack#474, Michael 2026-11-30): history is read with a resume point (`latest`).
  Slack returns the most recent messages first, so a hard bound of 1000 reads without a resume point
  would lose the older missed messages. A connection that stops at the bound keeps the older gap's
  resume point and the next connection reads that gap. No missed message is lost.
- The thread scan below the watermark keeps a scan point when the bound stops it (review 2 of PR
  #171, ledger item 474): without one, every connection spent its 1000 reads on the same newest
  history, and a reply in a thread opened further back was never read.
