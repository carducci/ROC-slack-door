# Tasks

## 1. The file source (`door`)

- [x] 1.1 `encoding=base64` on a file read answers padded base64 text that decodes to the stored bytes; another encoding is refused; without it the bytes and type are unchanged (unit) (Reading a file returns its bytes)

## 2. Verify

- [x] 2.1 `python3 scripts/test.py` passes, and `openspec validate door-file-base64 --strict`
