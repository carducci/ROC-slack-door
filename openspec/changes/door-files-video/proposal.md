# Files out: an MP4 video

## Why

Michael wants a short narrated before/after video of each visible #fixme fix posted in the
requester's thread when the fix reaches QA (`carducci#2080`, epic `fixme-demo-videos`, planned with
Pax on 2026-12-20). On 2026-12-20 a spike produced one for `mago#1726`: 72 seconds, 1024x1060
H.264 with AAC audio, 2.6 MB. David watched it and asked for more ("Very nice! I like her calming
voice").

The door posts images and PDF (`door-files-out`, shipped in PR 174), but not video. Michael decided
the video goes into the thread itself, at least to start, with links only if uploads get to be too
much.

## What Changes

- **The sniffer knows MP4.** An outgoing file whose bytes begin with an ISO base media `ftyp` box
  with an MP4 brand is `video/mp4`. QuickTime, audio-only M4A and HEIC images, which share the box,
  are not.
- **MP4 is an outgoing type by default.** It is added to the defaults of `SLACK_POST_FILE_TYPES`,
  so images, PDF and MP4 go out up to the same 10 MB limit. A host can still list fewer.
- **A posted MP4 is named `.mp4`** when no name is given (`d4cdbfb9.mp4`).
- What a channel accepts from people doesn't change. Intake stays images only.

## Resource map

| set | name | kind | how |
|---|---|---|---|
| a thread's files | `urn:slack:channel:{name}:thread:{key}:file` | sink | exists (`door-files-out`); accepts `video/mp4` now |
| the outgoing types | `SLACK_POST_FILE_TYPES` | setting | exists; its default gains `video/mp4` |

Corridors: none new. Sealed names: none. No new atom. The only code is the sniffer's signature
check, which is a pure function of the leading bytes. No composition can read the bytes.

## Impact

- Artifacts: `slack`, `door`
- Modified specs: `files` (the outgoing types), `configuration` (the default list).
- Slack: `files:write` is already on the app. Slack plays an uploaded MP4 inline.
- Disk: posted videos are kept under the door's state directory, like other posted files, with the
  same retention. A 2–5 MB video per demo is the expected size.

## Variances

None.

## Out of scope

- Other video types (WebM, MOV) and audio files.
- A larger limit for video. The spike's video was a quarter of the 10 MB limit.
- Links instead of uploads.

## Before it starts

Nothing: `files:write` is on the Slack app.

## Builds on

None. (`door-files-out` is shipped and archived in this PR.)
