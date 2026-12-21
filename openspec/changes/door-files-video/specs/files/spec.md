## MODIFIED Requirements

### Requirement: An outgoing file's type and size come from its bytes

The door SHALL sniff each outgoing file and refuse one whose type isn't in the outgoing types with
`file-type-refused`, and one over the outgoing limit with `file-too-large`, before anything is
kept or uploaded. The sniffer SHALL know PDF by its `%PDF-` signature, and MP4 (`video/mp4`) by an
`ftyp` box at byte 4 whose major brand is `isom`, `iso2`, `iso4`, `iso5`, `iso6`, `mp41`, `mp42`
or `avc1`. What a channel accepts from people SHALL stay images only.

#### Scenario: A renamed executable

- **WHEN** Dax writes an ELF binary with `name=report.pdf`
- **THEN** the write is refused with `file-type-refused`, and nothing is kept or posted

#### Scenario: Too large

- **WHEN** Dax writes an 11 MB PNG under the default limit
- **THEN** the write is refused with `file-too-large`

#### Scenario: An MP4 goes out

- **WHEN** a caller holding `file:post` on `fixme` writes the bytes of an H.264 MP4 (brand `isom`) to `urn:slack:channel:fixme:thread:mago-1726:file`
- **THEN** the video appears as a reply in that thread, and the answer is the file's hash address

#### Scenario: Containers that share the box are refused

- **WHEN** a caller writes bytes whose `ftyp` brand is `qt  `, `M4A ` or `heic`
- **THEN** each write is refused with `file-type-refused`, and nothing is kept or posted

#### Scenario: A truncated box

- **WHEN** a caller writes the 7 bytes `\0\0\0\x18fty`
- **THEN** the write is refused with `file-type-refused`

#### Scenario: Intake still refuses a video

- **WHEN** a person posts an MP4 in `fixme`, which accepts images
- **THEN** the door does not keep it, as for any type the channel doesn't list

#### Scenario: A video over the limit

- **WHEN** a caller writes a 12 MB MP4 under the default limit
- **THEN** the write is refused with `file-too-large`

### Requirement: A posted file's name is for display

A write MAY carry `name=`, the filename Slack shows. Without it the door SHALL name the file from the
first eight hex digits of its hash and the extension of its sniffed type (`d4cdbfb9.png`,
`d4cdbfb9.mp4`). A name SHALL never decide the type: a name that doesn't end in its sniffed type's
extension SHALL be shown with that extension added. A name with a path separator, a control
character or a bidirectional control SHALL be refused with `bad-name`.

#### Scenario: A named mockup

- **WHEN** Dax posts a PNG with `name=mockup.png`
- **THEN** Slack shows `mockup.png`, and the answer is the hash address

#### Scenario: No name

- **WHEN** Dax posts a PDF with no `name=`
- **THEN** Slack shows `<first eight hex digits>.pdf`

#### Scenario: A video with no name

- **WHEN** a caller posts an MP4 with no `name=`
- **THEN** Slack shows `<first eight hex digits>.mp4`

#### Scenario: A name whose extension isn't the type

- **WHEN** Dax posts bytes the door sniffs as a PDF with `name=invoice.html`
- **THEN** Slack shows `invoice.html.pdf`

#### Scenario: A name that reorders itself

- **WHEN** Dax posts a PNG with a name holding U+202E RIGHT-TO-LEFT OVERRIDE
- **THEN** the write is refused with `bad-name`, and nothing is posted
