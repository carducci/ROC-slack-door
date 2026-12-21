## MODIFIED Requirements

### Requirement: The host sets what files may go out

The host MAY set the media types the door posts (`SLACK_POST_FILE_TYPES`) and a size limit in bytes
(`SLACK_POST_FILE_MAX_BYTES`), for every channel. Unset, they SHALL be `image/png`, `image/jpeg`,
`image/gif`, `image/webp`, `application/pdf` and `video/mp4`, up to 10,485,760 bytes. They SHALL be
independent of what a channel accepts from people. A listed type the sniffer can't detect, or a
limit that isn't a positive number of bytes, MUST stop the start, naming the setting.

#### Scenario: The defaults

- **WHEN** neither setting is in `door.env`, and `gonk-chat` lists no file types
- **THEN** the door posts images, PDF and MP4 up to 10 MB to threads in `gonk-chat` and `fixme`

#### Scenario: A host that leaves video out

- **WHEN** `SLACK_POST_FILE_TYPES` is `image/png,application/pdf`
- **THEN** an MP4 write is refused with `file-type-refused`

#### Scenario: A type the sniffer can't detect

- **WHEN** `SLACK_POST_FILE_TYPES` lists `application/zip`
- **THEN** the door refuses to start, naming `SLACK_POST_FILE_TYPES` and `application/zip`
