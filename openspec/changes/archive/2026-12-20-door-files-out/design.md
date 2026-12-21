# Design: files out

## Context

`channel-files` (archived 2026-11-30) gave the door an object store keyed by BLAKE3
(`objects/xx/yy/<rest>`), a per-channel index (`files/{channel}.tsv`), a sniffer narrowed to four
image types, and `…:file:read` and `…:file:delete`. Threads (`threads` spec) map a caller's key to
a Slack `ts`, and the first write to a key opens the thread. This change adds the outgoing
direction on the same store and the same names.

## Decisions

### D1. The sink is the thread's `:file`, and it answers the hash address

`sink urn:slack:channel:{name}:thread:{key}:file`, bytes on stdin. The answer is the channel file's
address, so the caller learns the identity it can read back, link or post again.
- *Alternative rejected:* a sink on the channel's `:file` set naming the thread in an argument.
  The thread is where the file lands; putting it in the IRI keeps one resource per place, as text
  posting does.

### D2. Identity is the content hash (Michael, 2026-11-30)

The bytes are kept with `ContentId::of` before the upload, and indexed under the channel, so a
posted file and a received file are the same kind of thing and read back the same way.

### D3. Bytes from stdin or `b3=`, never a path (Michael, 2026-11-30, Pax's lean)

`b3={hex}` posts a file the channel already holds: the door reads its own store, so nothing
outside the state directory becomes readable through it. A path argument was rejected because the
door would read whatever the caller names, widening what a `file:post` grant reaches.

### D4. Posting is idempotent by (thread, hash) (Michael, 2026-11-30)

A per-channel record, `files/{channel}.posted.tsv` (`key`, `hex`, Slack file id, time), written
after `files.completeUploadExternal` succeeds and before the answer. A write whose (key, hex) is
in the record posts nothing. A retried tick (Dax's ticks retry on a failed read) can't post
twice. A crash between Slack's completion and the record's write can still post twice once; that
window is accepted and named here.
- *Alternative rejected:* asking Slack whether the thread already has the file. That costs a
  history read per post and depends on Slack's file listing, which is rate-limited.

### D5. The name is display only (Michael, 2026-11-30, Pax's lean)

Optional `name=`; default `<hex[0..8]>.<ext>` from the sniffed type (`png`, `jpg`, `gif`, `webp`,
`pdf`). A name never decides the type (the `files` spec's "type comes from the bytes"), and one
with `/`, `\` or a control character is refused, so a name can't smuggle a path into Slack's UI.
Slack takes a file's type and download name from its filename, so a name not ending in the sniffed
type's extension is given it (`invoice.html` holding a PDF is shown `invoice.html.pdf`, `.jpeg`
counts for a JPEG), and one holding a Unicode `Bidi_Control` is refused too, since it reorders what
is shown (PR #174 review 2).

### D6. Outgoing limits are their own setting (Michael, 2026-11-30)

`SLACK_POST_FILE_TYPES` and `SLACK_POST_FILE_MAX_BYTES`, door-wide, defaulting to images and PDF up
to 10 MB. A channel's `…_FILE_TYPES` is what it accepts *from people*; `gonk-chat` declares none
and must still take Dax's mockups. Checked before anything is kept, so a refused file leaves no
object behind.

### D7. The sniffer learns PDF

`ikigai-sniff` already answers `application/pdf`; `sniff.rs` narrows to `SNIFFABLE`. Add
`application/pdf` to what the outgoing check accepts, without adding it to what a channel may list
for intake unless the host lists it (the intake check reads the channel's own list, unchanged).

### D8. The upload is Slack's external upload

`files.getUploadURLExternal` (filename, length) → PUT the bytes to the returned URL →
`files.completeUploadExternal` (`files=[{id, title}]`, `channel_id`, `thread_ts`). It needs
`files:write`, which the app holds. A Slack error or a transport failure is `unavailable`, as for
text posts (`configuration`: "Slack's transient failures are unavailable"), and leaves no record,
so the next write tries again.

### D9. The capability

`urn:cap:slack:channel:{name}:file:post`, served for every declared channel. Separate from `:post`
(text), `:file:read` and `:file:delete`, in both directions. Who holds it is the grant's business:
for Dax, `gonk-chat` and `fixme` only (D10).

## After it merges (Pax, with Michael)

### D10. Dax's grant and instructions

Pax adds `urn:cap:slack:channel:gonk-chat:file:post` and `urn:cap:slack:channel:fixme:file:post` to
Dax's grant on the door, and replaces the line "Sending files … isn't served by the door yet; …
link the artifact instead" in Dax's kickoff with:

> - Post a file (an image or a PDF, up to 10 MB) into a thread: bytes on stdin, it answers the file's address:
>     dax-slack -c 'sink urn:sd:slack:channel:<channel>:thread:<key>:file name=<shown-name>' < <file>
>   A file the channel already holds goes by its hash: `… :file b3=<hex>' < /dev/null`. The same file in the
>   same thread posts once. Text goes separately, through the thread itself.

## Sensors

| requirement | sensor |
|---|---|
| Writing bytes to a thread's files posts them | door tests against the fake Slack: the two upload calls, the PUT, the answer's hash |
| A kept file is posted by its hash | test: `b3=` of a held file posts it; an unheld hash is `no-file` |
| The same bytes in the same thread post once | test: two writes, one upload, with the record reloaded between (the restart) |
| A posted file's name is for display | tests: `name=` passes through; default name; the sniffed extension added; `bad-name` for `/`, a control character and a bidirectional control |
| An outgoing file's type and size come from its bytes | tests: an ELF named `.pdf` refused; limit + 1 byte refused; nothing kept for either |
| Posting a file has its own capability | tests: each of the three refusals in the spec |
| The host sets what files may go out | config tests: defaults; an undetectable type stops the start |

## Open

None.
