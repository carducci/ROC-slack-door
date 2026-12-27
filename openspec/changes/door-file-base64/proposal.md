# A file read can answer base64

## Why

`ikigai-slack#501`: since ikigai 0.7.0, `source <file> | sink urn:file:x` fails with "not valid
UTF-8", because the pipe hands raw bytes to the file sink's `content`, which takes only UTF-8 or
base64 with `encoding=base64`, and no pipe stage can base64 a binary value. Dax can't see any #fixme
screenshot. The stored bytes are intact. The fix is not upstream's to take from us.

## What Changes

- **A file read takes an optional `encoding=base64`.** With it, sourcing
  `urn:slack:channel:{name}:file:b3:{hex}` answers the bytes as standard padded base64, `text/plain`,
  still cacheable. Any other `encoding` is refused as an invalid argument. Without it, nothing
  changes.
- Intake becomes `source urn:sd:slack:channel:fixme:file:b3:<hex> encoding=base64 | sink urn:file:<name>.png encoding=base64`.

## Resource map

Not needed: a new optional argument on the existing `urn:slack:channel:{name}:file:b3:{hex}`
source. The base64 encoding is a pure function of the bytes; no composition can encode.

## Impact

- Artifacts: `door`
- Modified specs: `files` (reading a file).

## Out of scope

Any change to ikigai or to `dax-slack`.
