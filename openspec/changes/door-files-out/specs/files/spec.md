## ADDED Requirements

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
