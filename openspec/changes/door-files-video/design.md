# Design: door-files-video

## Context

`artifacts/slack/src/sniff.rs` decides outgoing types: `sniff_post` checks `%PDF-`, then the four
image signatures through `ikigai-sniff`. `POSTABLE` lists the outgoing types, and
`post::default_post_accepts` makes the default from it. `post::extension` names a file with no
name. This change adds one signature, one list entry and one extension.

## Decisions

### D1. MP4 is known by its `ftyp` box and a brand allowlist

An ISO base media file begins with a box: 4 bytes of size, then `ftyp`, then a 4-byte major brand.
`sniff_post` answers `video/mp4` when bytes 4..8 are `ftyp` and bytes 8..12 are one of `isom`,
`iso2`, `iso4`, `iso5`, `iso6`, `mp41`, `mp42` or `avc1`. ffmpeg's `libx264` + `+faststart` output,
which the demo worker makes, is `isom`.

*Alternative rejected:* any `ftyp` box. QuickTime (`qt  `), audio-only `M4A ` and HEIC (`heic`,
`mif1`) share the box. HEIC is an image Slack shows differently, and MOV may carry codecs Slack
won't play inline. An allowlist refuses what we didn't mean to send.

*Alternative rejected:* checking it in `ikigai-sniff`. That crate is upstream, and the door already
keeps its own checks for WebP and PDF until upstream has them. The same pattern applies here.

### D2. The default list gains `video/mp4`; the limit stays 10 MB

Michael decided on 2026-12-20 that the video goes into the thread. The spike's video was 2.6 MB for
72 seconds at CRF 23 (`carducci#2080`). A host that doesn't want video sets `SLACK_POST_FILE_TYPES`
without it.

*Alternative rejected:* a separate video limit. Nothing needs it yet. The demo worker keeps its
videos under the limit by its own encoding settings.

### D3. Intake stays images only

`SNIFFABLE` (what a channel may list for people's files) doesn't change. A person's MP4 in `fixme`
is still not kept. Only `POSTABLE` grows.

## Sensors

- `sniff.rs` unit tests: each allowed brand is `video/mp4`; `qt  `, `M4A `, `heic`, a truncated box
  and a bare `ftyp` with no brand are `None`; `sniff` (intake) answers `None` for an MP4;
  `every_outgoing_type_it_confirms_is_postable` covers the MP4.
- The fake-Slack post test: an MP4 posts into a thread and answers its hash address; with no name,
  Slack is given `<8 hex>.mp4`.
- The configuration test: unset settings include `video/mp4`; a host list without it refuses an
  MP4.

## Open

None.
