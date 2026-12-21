## Purpose

Artifacts: `slack`, `door`

What the door reads from its host, what it refuses to do without, and which capability each verb needs.

## Requirements

### Requirement: The host configures the door

The door SHALL take its bot token, its app-level token, its state directory and its channels
from the host (a configuration file the host names, with environment variables overriding it),
and MUST refuse to start, naming what is missing, when any of them is absent. The library crate
MUST NOT read the environment or any file for them: the door passes them in.

#### Scenario: A missing token stops the start

- **WHEN** the door starts with no app-level token configured
- **THEN** it refuses to start, naming the app-level token

### Requirement: Secrets never leave the door

The tokens MUST NOT appear in any representation, description (`Meta`), log line or error the
door produces.

#### Scenario: Describing a thread

- **WHEN** a caller asks for the description of `urn:slack:channel:gonk-chat:thread:carducci-54`
- **THEN** the answer contains neither token

#### Scenario: Describing a channel, a reaction and an inbox

- **WHEN** a caller asks for the description of `urn:slack:channel:gonk-chat`, of `urn:slack:channel:gonk-chat:thread:carducci-54:reaction:tada` and of `urn:slack:channel:gonk-chat:inbox`
- **THEN** each answer describes that resource and contains neither token

### Requirement: Capabilities gate the verbs

Each verb SHALL require a capability scoped to the channel it acts in:
`urn:cap:slack:channel:{name}:read` to read a thread or the inbox, `…:post` to write to the
channel or a thread, and `…:react` to add or remove a reaction. A request without the
capability MUST be refused before Slack is called. A capability for one channel MUST NOT
admit a request in another.

#### Scenario: Posting without the capability

- **WHEN** a caller holding only `urn:cap:slack:channel:gonk-chat:read` writes to an open thread in `gonk-chat`
- **THEN** it is refused for lack of `urn:cap:slack:channel:gonk-chat:post`, and nothing is posted

#### Scenario: A capability for another channel

- **WHEN** a caller holding only `urn:cap:slack:channel:gonk-chat:post` writes to `urn:slack:channel:fixme:thread:fixme-1`
- **THEN** it is refused for lack of `urn:cap:slack:channel:fixme:post`, and nothing is posted

### Requirement: Slack's transient failures are unavailable, not errors

A rate limit or a Slack outage SHALL be answered as unavailable, carrying Slack's retry-after
when it gives one, so a caller's retry and circuit-breaker overlays apply; an invalid token or a
missing permission SHALL be answered as an error naming it.

#### Scenario: Rate limited

- **WHEN** Slack answers a post with a rate limit and a retry-after of 30 seconds
- **THEN** the write is answered as unavailable with a retry-after of 30 seconds

### Requirement: The host declares the channels

The configuration SHALL list the channels the door serves, each by a name of its own (1 to 40
lowercase letters, digits and `-`, starting with a lowercase letter or digit, because a
capability scope that starts with `-` is an exclusion nobody holds) with its Slack channel id and the Slack user ids of its
speakers. The door MUST refuse to start when no channel is declared, when a name is invalid or
declared twice, or when a channel has no id or no speakers, naming the channel. It MUST refuse to
start when a channel's id is not a Slack channel id. The value is first trimmed of leading and
trailing white space (space, tab, no-break space and the rest of Unicode white space); what
remains MUST be one or more upper-case letters and digits, and nothing else (so no empty id, and
no space, tab, newline, other control character, no-break or zero-width character, punctuation or
lower-case letter inside it), naming the channel and its setting. A name that is not declared SHALL be refused as `no-channel`, without calling
Slack.

#### Scenario: Two channels

- **WHEN** the host declares `gonk-chat` with speaker `U1` and `fixme` with speaker `U2`
- **THEN** the door serves `urn:slack:channel:gonk-chat` and `urn:slack:channel:fixme`, and no other channel

#### Scenario: A channel with no speakers stops the start

- **WHEN** the host declares `fixme` with an id and no speakers
- **THEN** the door refuses to start, naming `fixme`

#### Scenario: A channel id that is not a Slack channel id stops the start

- **WHEN** the host declares `fixme` with an id that, once trimmed of leading and trailing white space, holds a space, a tab, a newline, a no-break or zero-width character, punctuation or a lower-case letter inside it, or is empty
- **THEN** the door refuses to start, naming `fixme` and `SLACK_CHANNEL_FIXME_ID`, and nothing is posted

#### Scenario: A Slack channel id starts

- **WHEN** the host declares `fixme` with the id `C0123ABCD`
- **THEN** the door starts, and the channel is served under `fixme`

#### Scenario: An undeclared channel

- **WHEN** a caller writes to `urn:slack:channel:random:thread:x`
- **THEN** it is refused as `no-channel`, and nothing is posted

#### Scenario: A channel name starting with a dash stops the start

- **WHEN** the host declares a channel named `-ops`
- **THEN** the door refuses to start, naming `-ops` and `SLACK_CHANNELS`

### Requirement: A channel lists the files it accepts

A channel's configuration MAY list the media types it accepts and a size limit in bytes. A
channel with no list SHALL accept no files. A listed channel with no size limit MUST be refused
at start, naming the channel. The door SHALL refuse to start when a listed type is not one
`ikigai-sniff` can detect, naming the type.

#### Scenario: Images only

- **WHEN** the host lists `image/png`, `image/jpeg`, `image/gif` and `image/webp` with a 10 MB limit for `fixme`
- **THEN** `fixme` accepts those four types up to 10 MB, and `gonk-chat` accepts none

### Requirement: The host sets what files may go out

The host MAY set the media types the door posts (`SLACK_POST_FILE_TYPES`) and a size limit in bytes
(`SLACK_POST_FILE_MAX_BYTES`), for every channel. Unset, they SHALL be `image/png`, `image/jpeg`,
`image/gif`, `image/webp` and `application/pdf`, up to 10,485,760 bytes. They SHALL be independent
of what a channel accepts from people. A listed type the sniffer can't detect, or a limit that
isn't a positive number of bytes, MUST stop the start, naming the setting.

#### Scenario: The defaults

- **WHEN** neither setting is in `door.env`, and `gonk-chat` lists no file types
- **THEN** the door posts images and PDF up to 10 MB to threads in `gonk-chat` and `fixme`

#### Scenario: A type the sniffer can't detect

- **WHEN** `SLACK_POST_FILE_TYPES` lists `application/zip`
- **THEN** the door refuses to start, naming `SLACK_POST_FILE_TYPES` and `application/zip`
