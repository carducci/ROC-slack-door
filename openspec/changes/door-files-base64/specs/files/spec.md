## ADDED Requirements

### Requirement: A file can be read as base64 text

The door SHALL serve `urn:slack:transrept:base64`, a lossless transreptor from every type the
file source answers to `text/x-base64`: the standard-alphabet base64 of the input bytes, padded,
with no line breaks. It touches no Slack and needs no scope of its own.
The file source's description lists the types it can answer (`POSTABLE` and
`application/octet-stream`). With no `as`, or `as` equal to the stored type, it answers the stored
bytes under that type, cacheable. With any other `as` it answers through a transreptor the
kernel selects, cacheable when the bytes are, and it SHALL refuse a type no transreptor reaches,
naming it, and never answer the stored type instead. It takes no `encoding` argument.

#### Scenario: Reading the screenshot as base64

- **WHEN** a caller holding `urn:cap:slack:channel:fixme:file:read` sources the file with `as=text/x-base64`
- **THEN** it gets `text/x-base64` text that decodes to exactly the PNG's bytes

#### Scenario: Reading it without `as`

- **WHEN** the caller sources the same file without `as`
- **THEN** it still gets the PNG's bytes as `image/png`, cacheable

#### Scenario: Asking for a type nothing reaches

- **WHEN** the caller sources the file with `as=text/x-nope`
- **THEN** the read is refused, naming `text/x-nope`
