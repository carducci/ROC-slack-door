## Purpose

Artifacts: `slack`, `door`

How the door keeps, names, serves and deletes the files posted in a channel.

## Requirements

### Requirement: A speaker's post with files lands in the inbox

A message by one of a channel's speakers that carries files (Slack's `file_share`) SHALL be
written to the channel's inbox as one tuple with the key, person, time and text, as any message,
plus one entry per file: either its resource name, or the reason it was refused. A message with
files in a channel that accepts none SHALL land with each file refused as `files-not-accepted`.
Edits and deletions MUST still not be delivered.

#### Scenario: A screenshot and a line

- **WHEN** David, a speaker of `fixme`, posts "cosmetic: the save button overlaps the footer" with one PNG screenshot
- **THEN** one tuple with that text and one file named `urn:slack:channel:fixme:file:b3:` followed by the PNG's BLAKE3 digest is in `urn:slack:channel:fixme:inbox`

#### Scenario: A file in a channel that takes none

- **WHEN** a speaker of `gonk-chat`, which lists no file types, posts a message with a PNG
- **THEN** one tuple with the text is in the inbox, and its one file is refused as `files-not-accepted`

### Requirement: A file is kept by its content

The door SHALL download each accepted file with its bot token and store the bytes once, under
their BLAKE3 content address (`b3:` and 64 hex digits), at
`objects/{first two hex}/{next two hex}/{rest}` under the state directory, through a
capability-gated, jailed file store. A file whose content is already stored MUST NOT be
written again. Stored bytes MUST NOT change.

#### Scenario: The same screenshot twice

- **WHEN** David posts the same PNG in two messages
- **THEN** both tuples name the same file, and one object is stored

### Requirement: A file's type comes from its bytes

The door SHALL decide a file's media type by sniffing its bytes, and MUST ignore the filename
and the type Slack reports. A file whose sniffed type the channel doesn't accept MUST be
refused as `file-type-refused`, and one larger than the channel's limit as `file-too-large`,
before it is stored. A file Slack can't serve SHALL be noted as `file-unavailable`, and the
message still lands.

#### Scenario: A renamed executable

- **WHEN** David posts a file named `screenshot.png` whose bytes are a Windows executable
- **THEN** the file is refused as `file-type-refused`, and nothing is stored

#### Scenario: Too large

- **WHEN** a 12 MB PNG is posted in `fixme`, whose limit is 10 MB
- **THEN** the file is refused as `file-too-large`, and nothing is stored

### Requirement: Reading a file returns its bytes

Sourcing `urn:slack:channel:{name}:file:b3:{hex}` SHALL return the stored bytes with their
sniffed media type, and SHALL be cacheable without expiry, because the content can't change.
A name the channel never received MUST be refused as `no-file`, even when another channel holds
the same bytes. A malformed address MUST be refused as `bad-file`.

#### Scenario: Reading the screenshot

- **WHEN** a caller holding `urn:cap:slack:channel:fixme:file:read` reads the file from David's post
- **THEN** it gets the PNG's bytes as `image/png`

#### Scenario: The same bytes, another channel

- **WHEN** a caller reads `urn:slack:channel:gonk-chat:file:b3:<digest>` for bytes that only `fixme` received
- **THEN** it is refused as `no-file`

### Requirement: Deleting a file removes its name

Deleting `urn:slack:channel:{name}:file:b3:{hex}` SHALL remove that channel's name for the
bytes, and SHALL remove the stored object once no channel names it. Deleting a name that isn't
there SHALL succeed and change nothing.

#### Scenario: Retention removes a screenshot

- **WHEN** the retention chore deletes the file from David's post, and no other channel received those bytes
- **THEN** reading it is refused as `no-file`, and its object is gone

### Requirement: File capabilities are separate

Reading a file SHALL require `urn:cap:slack:channel:{name}:file:read`, and deleting one
`urn:cap:slack:channel:{name}:file:delete`. Neither MUST admit posting, reacting or reading the
inbox, and `…:read` MUST NOT admit reading files.

#### Scenario: A triage worker looks and can't post

- **WHEN** a caller holding only `urn:cap:slack:channel:fixme:file:read` writes to a thread in `fixme`
- **THEN** it is refused for lack of `urn:cap:slack:channel:fixme:post`

### Requirement: Writing bytes to a thread's files posts them

Writing bytes to `urn:slack:channel:{name}:thread:{key}:file` SHALL keep them by their content,
as a received file is kept, index them under the channel, upload them into the thread with
Slack's external upload, and answer the file's address `urn:slack:channel:{name}:file:b3:{hex}`.
A key with no thread yet SHALL open one with the file, as a first text post does.

#### Scenario: A mockup into a thread

- **WHEN** Dax writes the bytes of a PNG to `urn:slack:channel:fixme:thread:mago-1680:file`
- **THEN** the PNG appears as a reply in that thread, and the answer is `urn:slack:channel:fixme:file:b3:{hex}` with the PNG's BLAKE3 hash

#### Scenario: A file opens a thread

- **WHEN** Dax writes a PNG to a key in `gonk-chat` that has no thread yet
- **THEN** the PNG is posted as a new message in `gonk-chat`, and a later text write to that key replies under it

#### Scenario: The posted file reads back

- **WHEN** a caller holding `urn:cap:slack:channel:fixme:file:read` sources the address the post answered
- **THEN** it gets the same bytes, with the type sniffed from them

### Requirement: A kept file is posted by its hash

A write to `…:thread:{key}:file` with the argument `b3={hex}` and no bytes SHALL post the file the
channel already holds under that hash. A hash the channel doesn't hold SHALL be refused with
`no-file`, and a write with both bytes and `b3=` with `bad-file`. A file path SHALL never be
accepted as a source of bytes.

#### Scenario: Posting David's screenshot into another thread

- **WHEN** Dax writes to `urn:slack:channel:fixme:thread:mago-1700:file` with `b3=` the hash of a screenshot `fixme` already holds
- **THEN** that screenshot is posted in the thread, and the answer is its address

#### Scenario: A hash the channel doesn't hold

- **WHEN** the `b3=` hash names no file in `fixme`
- **THEN** the write is refused with `no-file`, and nothing is posted

### Requirement: The same bytes in the same thread post once

The door SHALL record each file it posts by thread and hash. A write of a hash already posted in
that thread SHALL post nothing and answer the same address. The record SHALL survive a restart.
The same bytes in another thread SHALL be posted there.

#### Scenario: A retried post

- **WHEN** Dax writes the same PNG to the same thread twice, with a door restart between
- **THEN** Slack has one upload in the thread, and both writes answer the same address

#### Scenario: Another thread

- **WHEN** Dax writes that PNG to a second thread
- **THEN** it is posted in the second thread too

### Requirement: A posted file's name is for display

A write MAY carry `name=`, the filename Slack shows. Without it the door SHALL name the file from the
first eight hex digits of its hash and the extension of its sniffed type (`d4cdbfb9.png`). A name
SHALL never decide the type: a name that doesn't end in its sniffed type's extension SHALL be shown
with that extension added. A name with a path separator, a control character or a bidirectional
control SHALL be refused with `bad-name`.

#### Scenario: A named mockup

- **WHEN** Dax posts a PNG with `name=mockup.png`
- **THEN** Slack shows `mockup.png`, and the answer is the hash address

#### Scenario: No name

- **WHEN** Dax posts a PDF with no `name=`
- **THEN** Slack shows `<first eight hex digits>.pdf`

#### Scenario: A name whose extension isn't the type

- **WHEN** Dax posts bytes the door sniffs as a PDF with `name=invoice.html`
- **THEN** Slack shows `invoice.html.pdf`

#### Scenario: A name that reorders itself

- **WHEN** Dax posts a PNG with a name holding U+202E RIGHT-TO-LEFT OVERRIDE
- **THEN** the write is refused with `bad-name`, and nothing is posted

### Requirement: An outgoing file's type and size come from its bytes

The door SHALL sniff each outgoing file and refuse one whose type isn't in the outgoing types with
`file-type-refused`, and one over the outgoing limit with `file-too-large`, before anything is
kept or uploaded. The sniffer SHALL know PDF by its `%PDF-` signature.

#### Scenario: A renamed executable

- **WHEN** Dax writes an ELF binary with `name=report.pdf`
- **THEN** the write is refused with `file-type-refused`, and nothing is kept or posted

#### Scenario: Too large

- **WHEN** Dax writes an 11 MB PNG under the default limit
- **THEN** the write is refused with `file-too-large`

### Requirement: Posting a file has its own capability

Writing to `…:thread:{key}:file` SHALL require `urn:cap:slack:channel:{name}:file:post`. It MUST NOT
admit posting text, reacting, reading the inbox, or reading or deleting files, and none of those
capabilities MUST admit posting a file.

#### Scenario: A text poster can't post files

- **WHEN** a caller holding only `urn:cap:slack:channel:gonk-chat:post` writes a PNG to a thread's files in `gonk-chat`
- **THEN** it is refused for lack of `urn:cap:slack:channel:gonk-chat:file:post`

#### Scenario: A file poster can't post text

- **WHEN** a caller holding only `urn:cap:slack:channel:gonk-chat:file:post` writes text to a thread in `gonk-chat`
- **THEN** it is refused for lack of `urn:cap:slack:channel:gonk-chat:post`

#### Scenario: Another channel

- **WHEN** a caller holding `urn:cap:slack:channel:gonk-chat:file:post` writes a PNG to a thread's files in `fixme`
- **THEN** it is refused
