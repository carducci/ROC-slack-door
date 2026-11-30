## Purpose

Artifacts: `slack`, `door`

What allowed people say in the configured channel that the door delivers, and at most once.

## Requirements

### Requirement: An allowed person's reply lands in the inbox

A message posted by one of a channel's speakers as a reply in a thread the door knows in that
channel SHALL be written to `urn:slack:channel:{name}:inbox` as one tuple carrying the thread's
key, the author's Slack user id, the time in UTC and the text. Reading the thread afterwards
SHALL include the message: the thread's resource is cut when the message lands, so a cached
read is never served stale.

#### Scenario: A reply arrives

- **WHEN** a speaker of `gonk-chat` replies "Use the fine-grained token" in its thread for `carducci-54`
- **THEN** one tuple with key `carducci-54`, that person and that text is in `urn:slack:channel:gonk-chat:inbox`

### Requirement: Only allowed people, in the configured channel, are delivered

The door MUST NOT deliver a message from anyone who is not a speaker of the channel it was
posted in, from any bot (including itself), or from any channel the host did not declare. A
speaker of one channel MUST NOT be delivered from another channel where they are not a speaker.

#### Scenario: A stranger's reply is ignored

- **WHEN** a person who is not a speaker of `gonk-chat` replies in its thread for `carducci-54`
- **THEN** nothing is written to any inbox

#### Scenario: The door's own posts are not delivered

- **WHEN** the door posts a reply in a thread
- **THEN** nothing is written to any inbox

#### Scenario: A speaker of one channel in another

- **WHEN** `U2`, a speaker of `fixme` only, posts in `gonk-chat`
- **THEN** nothing is written to any inbox

### Requirement: An allowed person's reaction lands in the inbox

A reaction added by one of a channel's speakers to the opening message of a thread the door
knows in that channel SHALL be written to that channel's inbox as a tuple carrying the key, the
person and the reaction's name.

#### Scenario: A thumbs-up arrives

- **WHEN** a speaker of `gonk-chat` adds `+1` to the opening message of its thread for `carducci-54`
- **THEN** one tuple with key `carducci-54`, that person and reaction `+1` is in `urn:slack:channel:gonk-chat:inbox`

### Requirement: Each Slack event is delivered at most once

Slack redelivers an event it thinks was not acknowledged, and a catch-up reads again what may have
been heard live. The door SHALL write each event to the inbox at most once by the event's id, and
each message at most once by its channel and its time, across restarts.

#### Scenario: A redelivered event

- **WHEN** Slack delivers the same reply event twice
- **THEN** one tuple is in the inbox

#### Scenario: A message heard live and read again by a catch-up

- **WHEN** a reply is heard live, the connection drops before the watermark is saved, and the next catch-up reads the same reply
- **THEN** one tuple is in the inbox

### Requirement: A speaker's top-level message opens a thread

A top-level message by one of a channel's speakers SHALL be recorded as a thread under a key the
door mints (`m-` followed by the message's time, e.g. `m-1700000000-000001`), durably, and
written to the channel's inbox carrying that key. A reply in a thread the door does not know,
started by someone who is not a speaker, SHALL be written with no key.

#### Scenario: David starts a conversation

- **WHEN** `U2`, a speaker of `fixme`, posts "bug: the save button overlaps the footer" as a new message
- **THEN** one tuple with a minted key, that person and that text is in `urn:slack:channel:fixme:inbox`, and writing to that key in `fixme` replies under David's message

### Requirement: Reading an inbox needs the channel's capability

Sourcing `urn:slack:channel:{name}:inbox` SHALL list that channel's undelivered tuples, and
deleting one SHALL take it, both requiring `urn:cap:slack:channel:{name}:read` and nothing else:
a caller holding only that capability can do both. No other name reaches a channel's inbox, and
every other verb on it, a Sink included, SHALL be refused under any capability, so a caller
never writes a tuple into an inbox.

#### Scenario: Reading another channel's inbox

- **WHEN** a caller holding only `urn:cap:slack:channel:fixme:read` reads `urn:slack:channel:gonk-chat:inbox`
- **THEN** it is refused for lack of `urn:cap:slack:channel:gonk-chat:read`

#### Scenario: The read capability alone reads and takes

- **WHEN** a caller holding only `urn:cap:slack:channel:gonk-chat:read` sources, then deletes, `urn:slack:channel:gonk-chat:inbox`
- **THEN** both succeed, and `urn:slack:channel:fixme:inbox` stays refused for lack of `urn:cap:slack:channel:fixme:read`

#### Scenario: A caller does not write an inbox

- **WHEN** a caller holding `urn:cap:slack:channel:gonk-chat:read`, or `…:post`, or every capability, sinks to `urn:slack:channel:gonk-chat:inbox`
- **THEN** it is refused and no tuple is written

### Requirement: What was said while the door was away lands when it comes back

On every Socket Mode connection, once Slack says `hello`, the door SHALL read each declared channel's
messages after that channel's watermark, including replies in threads opened before it. It SHALL
write each one not delivered yet to the channel's inbox, oldest first, as if it had been heard live:
the same speakers, the same keys. A message with a subtype other than `file_share` SHALL NOT be
delivered.

#### Scenario: David posts while the door is away

- **GIVEN** the door's watermark for `fixme` is 13:16Z and the door lost its connection at 13:17Z
- **WHEN** `U2`, a speaker of `fixme`, posts "bug: the save button overlaps the footer" at 15:00Z, and the door connects again at 22:12Z
- **THEN** after the `hello`, one tuple with a minted key, `U2` and that text is in `urn:slack:channel:fixme:inbox`, and the watermark for `fixme` is that message's time

#### Scenario: A reply in an older thread while the door is away

- **GIVEN** the door opened the thread `carducci-54` in `gonk-chat` two days ago, and its watermark is 13:16Z
- **WHEN** an allowed person replies "Use the fine-grained token" in that thread at 14:00Z, while the door is away
- **THEN** after the next `hello`, one tuple with the key `carducci-54` and that text is in the inbox

### Requirement: Each channel keeps a watermark

A channel's watermark SHALL be the newest message time the door has heard or read in it, kept
durably across restarts, and SHALL only move forward. A channel with no watermark SHALL NOT be caught
up: its watermark SHALL become the time of the connection. A watermark older than 7 days SHALL be
read as 7 days ago. A catch-up SHALL read at most 1000 messages per channel; the rest is read on the
next connection.

#### Scenario: The first start reads no past

- **GIVEN** a state directory with no watermark for `fixme`, and a channel with a year of messages
- **WHEN** the door connects
- **THEN** nothing is written to the inbox, and the watermark for `fixme` is the time of the connection

#### Scenario: A door that was off for a month

- **GIVEN** the watermark for `gonk-chat` is 30 days old
- **WHEN** the door connects
- **THEN** only messages from the last 7 days are read

### Requirement: A throttled catch-up resumes on the next connection

When Slack throttles the door or can't be reached during a catch-up, the door SHALL stop catching up
that channel, keep the watermark of the last message it delivered, and try again on the next
connection.

#### Scenario: Slack throttles a catch-up

- **WHEN** Slack answers a catch-up read with a rate limit after the door has delivered two of five missed messages
- **THEN** two tuples are in the inbox, the watermark is the second message's time, and the next connection delivers the other three

### Requirement: An inbox read says when the door can't reach Slack

Once the door has had no working Socket Mode connection for 120 seconds, Sourcing
`urn:slack:channel:{name}:inbox` SHALL be refused as unavailable, with a message that begins
`slack-disconnected: ` and names, in UTC, since when the door has been away. This includes the time
after a start until the first `hello`. Deleting a tuple from an inbox SHALL still work. Once a
connection says `hello`, Sourcing SHALL answer the inbox again.

#### Scenario: The machine is offline

- **WHEN** the door's connection drops at 13:17Z and a caller Sources `urn:slack:channel:gonk-chat:inbox` at 13:20Z
- **THEN** it is refused as unavailable, `slack-disconnected: since 2026-11-29T13:17:00Z`

#### Scenario: A short drop is not reported

- **WHEN** the connection drops and a `hello` comes 30 seconds later
- **THEN** a Source of the inbox during those 30 seconds answers the inbox
