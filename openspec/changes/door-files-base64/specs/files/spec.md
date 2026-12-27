## ADDED Requirements

### Requirement: A file can be read as base64 text

The door SHALL serve `urn:slack:transrept:base64`, a lossless transreptor from every type the
file source answers to `text/x-base64`: the standard-alphabet base64 of the input bytes, padded,
with no line breaks. It touches no Slack and needs no scope of its own.

#### Scenario: Reading the screenshot as base64

- **WHEN** a caller holding `urn:cap:slack:channel:fixme:file:read` sources the file with `as=text/x-base64`
- **THEN** it gets `text/x-base64` text that decodes to exactly the PNG's bytes

#### Scenario: Reading it without `as`

- **WHEN** the caller sources the same file without `as`
- **THEN** it still gets the PNG's bytes as `image/png`, cacheable
