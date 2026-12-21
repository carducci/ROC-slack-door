# Tasks

Builds on `door-files-out` (archived): the outgoing sniffer, `POSTABLE`, the thread's file sink.

## 1. The sniffer (`slack`)

- [x] 1.1 `sniff_post` answers `video/mp4` for an `ftyp` box at byte 4 with an allowed brand (design D1), and `None` for other brands and truncated boxes; `sniff` still answers `None` for it (unit) (An outgoing file's type and size come from its bytes)
- [x] 1.2 `POSTABLE` gains `video/mp4`; `post::extension` names it `mp4` (unit) (A posted file's name is for display)

## 2. The defaults (`door`)

- [x] 2.1 The unset `SLACK_POST_FILE_TYPES` includes `video/mp4`, and a host list without it refuses an MP4 (unit) (The host sets what files may go out)

## 3. Verify

- [x] 3.1 Tests for every scenario in this change's specs against the fake Slack, including an MP4 posted into a thread with no name, and the 12 MB video refused
- [ ] 3.2 The README runbook's outgoing types list MP4
- [ ] 3.3 `python3 scripts/test.py` passes, and `openspec validate door-files-video --strict`
