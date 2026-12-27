# Tasks

## 1. The transreptor (`door`)

- [x] 1.1 `urn:slack:transrept:base64` is served, lossless, from `POSTABLE` plus `application/octet-stream` to `text/x-base64` (unit) (A file can be read as base64 text)
- [ ] 1.2 A file source read with `as=text/x-base64` answers base64 that decodes to the stored bytes; without `as` it is unchanged (unit), blocked: the kernel does not plan it, see the PR (A file can be read as base64 text)

## 2. Verify

- [ ] 2.1 `python3 scripts/test.py` passes, and `openspec validate door-files-base64 --strict`
