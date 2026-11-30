# Tasks

## 1. Reading what was missed (`slack`)

- [x] 1.1 Add `history(channel, oldest, cursor) -> (Vec<HistoryMessage>, Option<cursor>)` to `SlackTransport` in `artifacts/slack/src/lib.rs` (a `HistoryMessage` carries `ts`, `user`, `thread_ts`, `latest_reply`, `subtype`, `text` and files), give `replies` an `oldest`, and let `FakeSlack` hold a channel's messages and answer both, paged, with a way to answer the next read with a rate limit (What was said while the door was away lands when it comes back)
- [x] 1.2 In `artifacts/slack/src/inbox.rs`, record `msg:<channel>:<ts>` in `delivered.txt` beside each event id, and refuse an event whose id or `msg:` key is recorded; an old `delivered.txt` of ids only still loads; tests: a live event then the same message as `catchup:` delivers once, and the reverse (Each Slack event is delivered at most once)
- [x] 1.3 Keep the per-channel watermarks in `seen.tsv` (temporary file, synced, renamed; only forward), raised by every message the inbox decides on, live or caught up; a channel with no line gets the connection's time and is not caught up; one older than 7 days reads as 7 days ago (Each channel keeps a watermark)
- [x] 1.4 Add the catch-up per design.md, a function over `Inbox`, `Threads` and the transport: top-level messages after the watermark, threads with a reply after it (from a read 7 days back), and their replies after it, oldest first, through `deliver_to`, skipping subtypes other than `file_share`; tests with `FakeSlack` for David posting while the door is away and for a reply in an older thread (What was said while the door was away lands when it comes back)
- [x] 1.5 Bound the catch-up: at most 1000 messages per channel, the rest on the next connection, and no read before 7 days ago; tests for the first start reading no past and a door that was off for a month (Each channel keeps a watermark)
- [x] 1.6 Stop a channel's catch-up on a rate limit or an unreachable Slack, with the watermark at the last delivered message, and resume it on the next connection; a test for a throttled catch-up (A throttled catch-up resumes on the next connection)

## 2. Running it in the door (`door`)

- [x] 2.1 Implement `history`, and `replies`'s `oldest`, in `artifacts/door/src/web_api.rs` as GETs with `next_cursor` paging, and `RateLimited` from a 429's `Retry-After`; tests against a one-answer server, as the existing `replies` test does (What was said while the door was away lands when it comes back)
- [x] 2.2 Have `socket.rs` send the main loop `Connected` on each `hello` and `Lost(time)` on a dropped connection or a failed open (a second channel beside the events, or one enum); in `main.rs`, run the catch-up on `Connected` under the thread-map lock, and write its deliveries through the intray as live ones are (What was said while the door was away lands when it comes back)
- [x] 2.3 Keep `away_since` (the start time until the first `hello`), and in `serve.rs` refuse a Source of `urn:slack:channel:{name}:inbox` as `Error::Unavailable` beginning `slack-disconnected: ` and naming `away_since` in UTC once the door has been away for 120 seconds; a Delete still works; door tests for both scenarios, with an injected clock (An inbox read says when the door can't reach Slack)

## 3. Vectors, the deploy and the archive

- [x] 3.1 Vectors in `openspec/vectors.json` for the scenarios of the four new requirements and the new at-most-once scenario, with runner steps in `artifacts/slack/tests/vectors.rs` such as "the door is away from TIME", "the door connects at TIME", "USER posts TEXT at TIME while the door is away" and "the next history read is rate-limited" (What was said while the door was away lands when it comes back)
- [ ] 3.2 Human, Michael on Tamariz after the change merges: rebuild and restart the door (`cargo build --release` in `~/src/ROC-slack-door`, then `systemctl --user restart roc-slack-door`), then check it. Stop the door's network for 3 minutes and see the tick log `inbox unreadable`; post in `#gonk-chat`; bring the network back and see the message reach Dax
- [ ] 3.3 Archive the change into `openspec/specs/inbox/spec.md` (after 3.2: Dax files the archive task)
