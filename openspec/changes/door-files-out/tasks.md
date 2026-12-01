# Tasks

Builds on `channel-files` (archived): the object store, the per-channel index and the sniffer.

## 1. Settings and the sniffer (`door`, `slack`)

- [x] 1.1 Parse `SLACK_POST_FILE_TYPES` and `SLACK_POST_FILE_MAX_BYTES` with the defaults, refusing a start on an undetectable type or a bad limit, naming the setting (The host sets what files may go out)
- [x] 1.2 Let the outgoing check accept `application/pdf` by its `%PDF-` signature, leaving each channel's intake list as it is (An outgoing file's type and size come from its bytes)

## 2. The upload (`slack`)

- [x] 2.1 Add the external upload to the Slack transport: `files.getUploadURLExternal`, the PUT, `files.completeUploadExternal` with `channel_id` and `thread_ts`; failures are `unavailable`; the fake Slack records the calls (Writing bytes to a thread's files posts them)
- [ ] 2.2 The posted record `files/{channel}.posted.tsv`, written after Slack's completion, read at start (The same bytes in the same thread post once)

## 3. The resource (`door`, `slack`)

- [ ] 3.1 Serve `sink urn:slack:channel:{name}:thread:{key}:file`: sniff and check the limit, keep and index, open the thread if the key has none, upload, record, answer the hash address; with its description (`Meta`) (Writing bytes to a thread's files posts them)
- [ ] 3.2 `b3={hex}` posts a held file; `no-file` for an unheld hash, `bad-file` for bytes and `b3=` together (A kept file is posted by its hash)
- [ ] 3.3 `name=` with the default name and `bad-name` (A posted file's name is for display)
- [ ] 3.4 Require `urn:cap:slack:channel:{name}:file:post`, separate both ways from `:post`, `:file:read` and `:file:delete` (Posting a file has its own capability)

## 4. Verify

- [ ] 4.1 Tests for every scenario in this change's specs, against the fake Slack, including the restart between two posts and the ELF named `report.pdf`
- [ ] 4.2 The README runbook: `files:write` in the app manifest, the two outgoing settings and their defaults, the `file:post` grant
- [ ] 4.3 `python3 scripts/test.py` passes, and `openspec validate door-files-out --strict`
