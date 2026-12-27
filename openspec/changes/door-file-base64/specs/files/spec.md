## MODIFIED Requirements

### Requirement: Reading a file returns its bytes

Sourcing `urn:slack:channel:{name}:file:b3:{hex}` SHALL return the stored bytes with their
sniffed media type, and SHALL be cacheable without expiry, because the content can't change.
With `encoding=base64` it SHALL instead return the bytes as standard padded base64 text
(`text/plain`), equally cacheable; any other `encoding` MUST be refused as an invalid argument.
A name the channel never received MUST be refused as `no-file`, even when another channel holds
the same bytes. A malformed address MUST be refused as `bad-file`.

#### Scenario: Reading the screenshot

- **WHEN** a caller holding `urn:cap:slack:channel:fixme:file:read` reads the file from David's post
- **THEN** it gets the PNG's bytes as `image/png`

#### Scenario: Reading the screenshot for a pipe

- **WHEN** the caller reads the same file with `encoding=base64`
- **THEN** it gets base64 text that decodes to exactly the PNG's bytes

#### Scenario: Another encoding

- **WHEN** the caller reads a file with `encoding=rot13`
- **THEN** it is refused as an invalid argument

#### Scenario: The same bytes, another channel

- **WHEN** a caller reads `urn:slack:channel:gonk-chat:file:b3:<digest>` for bytes that only `fixme` received
- **THEN** it is refused as `no-file`
