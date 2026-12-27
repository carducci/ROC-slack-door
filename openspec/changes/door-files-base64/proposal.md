# The door serves a base64 transreptor

## Why

`ikigai-slack#501`: since ikigai 0.7.0, `source <file> | sink urn:file:x` fails with "not valid
UTF-8": the pipe hands raw bytes to a sink that takes only UTF-8 or base64. No stage can base64 a
binary value, and the fix is not upstream's to take from us.

## What Changes

- **A lossless transreptor, `urn:slack:transrept:base64`,** from `POSTABLE`'s types and
  `application/octet-stream` to `text/x-base64` (standard padded base64, no line breaks),
  cacheable when its input is. A caller asks the unchanged file source for it with
  `as=text/x-base64`. No reverse edge.

## Resource map

| set | name | kind | how |
|---|---|---|---|
| door | `urn:slack:transrept:base64` | transreptor | pure function of `content`; no Slack, no scope |

The file source is unchanged. Code: one pure function; no composition can encode.

## Impact

- Artifacts: `door`
- Modified specs: `files`.
