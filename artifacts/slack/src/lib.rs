//! Slack conversations as resources for ikigai.
//!
//! A thread is `urn:slack:channel:{name}:thread:{key}`, named by a key its caller chooses; a
//! reaction on it is `urn:slack:channel:{name}:thread:{key}:reaction:{reaction}`; replies and
//! new messages from a channel's speakers land in `urn:slack:channel:{name}:inbox`, a new message
//! under a key the door mints.
//! Everything Slack-specific sits behind a `SlackTransport`, so every scenario in
//! `openspec/` runs against a fake with no network. What each resource does is specified in
//! `openspec/specs/`.
//!
//! The transport, its in-memory fake, the thread and reaction resources and the inbox are in
//! place.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use ikigai_core::{Capability, ContentId};

mod catch_up;
mod conversation;
mod files;
mod inbox;
mod intake;
mod objects;
mod post;
mod posted;
mod seen;
mod sniff;
mod threads;

pub use catch_up::catch_up;
pub use conversation::{attach, to_json, utc, Entry, EntryFile};
pub use files::{FileEntry, Files};
pub use inbox::{Delivery, Inbox};
pub use intake::{
    Accepts, FILES_NOT_ACCEPTED, FILE_TOO_LARGE, FILE_TYPE_REFUSED, FILE_UNAVAILABLE,
};
pub use objects::Objects;
pub use post::{check_name, check_post, default_name, default_post_accepts, upload, Outbox, Source, DEFAULT_POST_MAX_BYTES};
pub use posted::Posted;
pub use sniff::{sniff, sniff_post, POSTABLE, SNIFFABLE};
pub use threads::{is_slack_channel_id, Thread, ThreadError, Threads};

/// What the door asks of Slack. The real implementation speaks the Web API and Socket Mode;
/// the fake in this crate records what it is asked and answers from memory.
pub trait SlackTransport {
    /// Posts `text` in `channel`, as a reply in `thread` when one is given. Returns the new
    /// message's timestamp, which is Slack's id for it.
    fn post(&mut self, channel: &str, thread: Option<&str>, text: &str)
        -> Result<String, TransportError>;

    /// Adds a reaction to `message`, or removes it when `add` is false. Doing what is already
    /// done succeeds and changes nothing.
    fn react(
        &mut self,
        channel: &str,
        message: &str,
        name: &str,
        add: bool,
    ) -> Result<(), TransportError>;

    /// The messages of the thread that opens at `root`: the opening message first, then the
    /// replies, in the order Slack holds them.
    /// With `oldest`, the opening message is still first and only the replies after that
    /// timestamp follow it.
    fn replies(
        &mut self,
        channel: &str,
        root: &str,
        oldest: Option<&str>,
    ) -> Result<Vec<Message>, TransportError>;

    /// One page of the channel's top-level messages posted after `oldest`, and before `latest`
    /// when one is given, newest first as Slack answers, and the cursor of the next page when
    /// there is one. Pass the cursor back to read on, with the same `oldest` and `latest`.
    fn history(
        &mut self,
        channel: &str,
        oldest: &str,
        latest: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<(Vec<HistoryMessage>, Option<String>), TransportError>;

    /// The bytes of a file at its private URL, read with the bot token, and never more than
    /// `max` of them: a longer file comes back cut at `max`, so a caller that asks for one byte
    /// past its limit can tell a file that is too large.
    fn download(&mut self, url: &str, max: u64) -> Result<Vec<u8>, TransportError>;

    /// The first step of Slack's external upload, `files.getUploadURLExternal`: where to send a
    /// file of `length` bytes named `filename`. Returns the upload URL and Slack's id for the file.
    fn upload_url(&mut self, filename: &str, length: u64) -> Result<(String, String), TransportError>;

    /// The second step: sends the file's bytes to the URL `upload_url` answered.
    fn upload_bytes(&mut self, url: &str, bytes: &[u8]) -> Result<(), TransportError>;

    /// The last step, `files.completeUploadExternal`: shares the uploaded file `file`, titled
    /// `title`, in `channel`, as a reply in `thread` when one is given and as a new message
    /// otherwise. Returns the timestamp of the message that carries it, when Slack tells it.
    fn complete_upload(
        &mut self,
        file: &str,
        title: &str,
        channel: &str,
        thread: Option<&str>,
    ) -> Result<Option<String>, TransportError>;

    /// The events Slack has delivered since the last call, oldest first.
    fn take_events(&mut self) -> Vec<Event>;
}

/// Why Slack would not do what was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransportError {
    /// Slack is throttling the door; try again after this many seconds.
    RateLimited { retry_after_secs: u64 },
    /// Slack cannot be reached or failed for its own reasons.
    Unavailable(String),
    /// Slack refused the request, with the error it gave.
    Rejected(String),
}

/// A message in a channel, as Slack reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    /// Slack's id for the message: its timestamp.
    pub ts: String,
    /// The Slack user id of the author.
    pub user: String,
    /// Whether the author is the door's own bot.
    pub bot: bool,
    pub text: String,
    /// Slack's subtype for a message that is not a plain one (`file_share`, `channel_join`, ...).
    pub subtype: Option<String>,
    /// The files the message carries; empty for a plain message.
    pub files: Vec<SlackFile>,
}

/// A message as the channel's history lists it. `thread_ts` is set on a message in a thread
/// (on the opening message it is its own `ts`); `latest_reply` on an opening message that has
/// replies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryMessage {
    pub ts: String,
    pub user: String,
    pub thread_ts: Option<String>,
    pub latest_reply: Option<String>,
    pub subtype: Option<String>,
    pub text: String,
    pub files: Vec<SlackFile>,
}

/// A file attached to a message, as Slack's event describes it. `size` is what Slack reports,
/// which is not to be trusted; `url_private` needs the bot token. A file Slack cannot serve (a
/// tombstone, or hidden by a plan's limit) has an empty `url_private`: it is still listed, and
/// is refused later as `file-unavailable`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlackFile {
    pub id: String,
    pub size: u64,
    pub url_private: String,
}

/// Something a person did in the channel that the door hears about. `id` is Slack's id for the
/// event; Slack repeats it when it redelivers the event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A message. `thread` is the timestamp of the message it replies to, if any.
    Message {
        id: String,
        channel: String,
        user: String,
        ts: String,
        thread: Option<String>,
        text: String,
        /// The files a `file_share` message carries; empty for a plain message.
        files: Vec<SlackFile>,
    },
    /// A reaction added to the message at `message`.
    Reaction {
        id: String,
        channel: String,
        user: String,
        message: String,
        name: String,
    },
}

impl Event {
    /// Slack's id for the event.
    pub fn id(&self) -> &str {
        match self {
            Event::Message { id, .. } | Event::Reaction { id, .. } => id,
        }
    }
}

/// The longest thread key the caller may choose.
pub const MAX_KEY_LEN: usize = 80;

/// The longest text a message may carry, in characters.
pub const MAX_MESSAGE_LEN: usize = 40_000;

/// Why a resource refused a request, named as the specs name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// A thread key is empty, longer than `MAX_KEY_LEN`, or has a character outside
    /// ASCII letters, digits, `.`, `_` and `-`.
    BadKey,
    /// The text is empty or only whitespace.
    EmptyMessage,
    /// The text is longer than `MAX_MESSAGE_LEN` characters.
    MessageTooLong,
    /// The key names no thread the door has opened.
    NoThread,
    /// The reaction's name is not a Slack emoji name.
    BadReaction,
    /// The caller does not hold the capability the verb needs.
    NotGranted(String),
    /// The channel name is not one the host declares.
    NoChannel(String),
    /// A file address is not `b3:` and 64 lowercase hex digits.
    BadFile,
    /// The channel never received a file by that name.
    NoFile,
    /// An outgoing file's bytes are not one of the outgoing types.
    FileTypeRefused,
    /// An outgoing file is larger than the outgoing limit.
    FileTooLarge,
    /// A posted file's name holds a path separator or a control character.
    BadName,
}

impl Refusal {
    /// The name the specs give this refusal, as a caller sees it.
    pub fn code(&self) -> &'static str {
        match self {
            Refusal::BadKey => "bad-key",
            Refusal::EmptyMessage => "empty-message",
            Refusal::MessageTooLong => "message-too-long",
            Refusal::NoThread => "no-thread",
            Refusal::BadReaction => "bad-reaction",
            Refusal::NotGranted(_) => "not-granted",
            Refusal::NoChannel(_) => "no-channel",
            Refusal::BadFile => "bad-file",
            Refusal::NoFile => "no-file",
            Refusal::FileTypeRefused => FILE_TYPE_REFUSED,
            Refusal::FileTooLarge => FILE_TOO_LARGE,
            Refusal::BadName => "bad-name",
        }
    }
}

/// The action that reads a thread or the inbox.
pub const READ: &str = "read";
/// The action that posts to a channel or a thread.
pub const POST: &str = "post";
/// The action that adds or removes a reaction on a thread.
pub const REACT: &str = "react";

/// The action that reads a file a channel received.
pub const FILE_READ: &str = "file:read";
/// The action that deletes a file a channel received (the retention chore holds only this).
pub const FILE_DELETE: &str = "file:delete";
/// The action that posts a file into a thread of a channel.
pub const FILE_POST: &str = "file:post";

/// The capability that lets a caller `action` (`READ`, `POST` or `REACT`) in the channel `name`:
/// `urn:cap:slack:channel:{name}:{action}`.
pub fn scope(name: &str, action: &str) -> String {
    format!("urn:cap:slack:channel:{name}:{action}")
}

/// Accepts the caller only when its capability allows `action` in the channel `name`; otherwise
/// refuses naming the scope it lacks.
pub fn require(capability: &Capability, name: &str, action: &str) -> Result<(), Refusal> {
    let needed = scope(name, action);
    if capability.allows(&needed) {
        Ok(())
    } else {
        Err(Refusal::NotGranted(needed))
    }
}

/// Accepts a channel name only when the host declares it; otherwise refuses naming it.
pub fn check_channel<'a>(declared: &[String], name: &'a str) -> Result<&'a str, Refusal> {
    if declared.iter().any(|d| d == name) {
        Ok(name)
    } else {
        Err(Refusal::NoChannel(name.to_owned()))
    }
}

/// Checks a file's address, `b3:` and 64 lowercase hex digits, and parses it.
pub fn check_file(id: &str) -> Result<ContentId, Refusal> {
    let hex = id.strip_prefix("b3:").ok_or(Refusal::BadFile)?;
    let lower = |c: char| c.is_ascii_digit() || ('a'..='f').contains(&c);
    if hex.len() == 64 && hex.chars().all(lower) {
        ContentId::parse(id).map_err(|_| Refusal::BadFile)
    } else {
        Err(Refusal::BadFile)
    }
}

/// Why a file could not be read.
#[derive(Debug)]
pub enum FileError {
    Refused(Refusal),
    State(std::io::Error),
}

/// A file `channel` received, as its indexed media type and its bytes. Another channel's name
/// for the same bytes does not count: only this channel's index is asked.
pub fn read_file(
    files: &Files,
    objects: &Objects,
    channel: &str,
    id: &ContentId,
) -> Result<(String, Vec<u8>), FileError> {
    let missing = || FileError::Refused(Refusal::NoFile);
    let entry = files.get(channel, id).map_err(FileError::State)?.ok_or_else(missing)?;
    let bytes = objects.get(id).map_err(FileError::State)?.ok_or_else(missing)?;
    Ok((entry.content_type, bytes))
}

/// Checks a reaction's name, a Slack emoji name, and returns it unchanged when it is valid.
pub fn check_reaction(name: &str) -> Result<&str, Refusal> {
    let valid_char =
        |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-' | '+');
    if !name.is_empty() && name.chars().all(valid_char) {
        Ok(name)
    } else {
        Err(Refusal::BadReaction)
    }
}

/// Checks a message's text and returns it unchanged when it may be posted.
pub fn check_text(text: &str) -> Result<&str, Refusal> {
    if text.trim().is_empty() {
        Err(Refusal::EmptyMessage)
    } else if text.chars().count() > MAX_MESSAGE_LEN {
        Err(Refusal::MessageTooLong)
    } else {
        Ok(text)
    }
}

/// Checks a caller's thread key and returns it unchanged when it is valid.
pub fn check_key(key: &str) -> Result<&str, Refusal> {
    let valid_char = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    if (1..=MAX_KEY_LEN).contains(&key.len()) && key.chars().all(valid_char) {
        Ok(key)
    } else {
        Err(Refusal::BadKey)
    }
}

/// Whether `ts` has the shape Slack's timestamps have: digits, one dot, digits.
pub(crate) fn is_slack_ts(ts: &str) -> bool {
    ts.split_once('.').is_some_and(|(seconds, micros)| {
        [seconds, micros]
            .iter()
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// What a resource is, for a caller that asks. A description holds no secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Meta {
    /// The resource's name, with its placeholders in braces.
    pub resource: &'static str,
    pub description: &'static str,
    /// Each verb the resource answers, with the capability it needs.
    pub verbs: Vec<(&'static str, &'static str)>,
}

/// The resources the door serves, described.
pub fn descriptions() -> Vec<Meta> {
    vec![
        Meta {
            resource: "urn:slack:channel:{name}",
            description: "A Slack channel the host declared, by its name `name`. Writing to it \
                posts a new top-level message; no key names that message.",
            verbs: vec![("sink", "urn:cap:slack:channel:{name}:post")],
        },
        Meta {
            resource: "urn:slack:channel:{name}:thread:{key}",
            description: "A conversation in the declared Slack channel `name`, named by a key you \
                choose. Writing to a key with no thread opens one; writing to an open thread \
                replies in it; reading returns its messages in order, in UTC, \
                each with the addresses of the files it carries that the channel kept.",
            verbs: vec![
                ("source", "urn:cap:slack:channel:{name}:read"),
                ("exists", "urn:cap:slack:channel:{name}:read"),
                ("sink", "urn:cap:slack:channel:{name}:post"),
            ],
        },
        Meta {
            resource: "urn:slack:channel:{name}:thread:{key}:file",
            description: "The files of the thread `key` in the declared channel `name`. Writing \
                an image, a PDF or an MP4, as bytes or as `b3=` the hash of a file the channel holds, \
                keeps it by its content, posts it in the thread (opening the thread when the key \
                has none) and answers its address, `urn:slack:channel:{name}:file:b3:{hex}`. \
                The same bytes in the same thread post once. `name=` is the filename Slack \
                shows, given the sniffed type's extension when it lacks it; the type always \
                comes from the bytes. No text is posted with it.",
            verbs: vec![("sink", "urn:cap:slack:channel:{name}:file:post")],
        },
        Meta {
            resource: "urn:slack:channel:{name}:thread:{key}:reaction:{reaction}",
            description: "A reaction on the opening message of the thread `key` in the declared \
                channel `name`. Writing adds it, deleting removes it, and removing one that is \
                absent succeeds; nothing is posted.",
            verbs: vec![
                ("sink", "urn:cap:slack:channel:{name}:react"),
                ("delete", "urn:cap:slack:channel:{name}:react"),
            ],
        },
        Meta {
            resource: "urn:slack:channel:{name}:inbox",
            description: "What the channel's speakers said since you last took it: their \
                top-level messages, replies and reactions, as tuples. Reading lists them; \
                deleting takes them.",
            verbs: vec![
                ("source", "urn:cap:slack:channel:{name}:read"),
                ("delete", "urn:cap:slack:channel:{name}:read"),
            ],
        },
        Meta {
            resource: "urn:slack:channel:{name}:file:b3:{hex}",
            description: "A file the declared channel `name` received, named by the BLAKE3 digest \
                of its bytes. Reading returns the bytes with the media type found from them, \
                never one Slack or the sender claimed; the answer never changes, so it may be \
                cached. A name the channel never received is refused as `no-file`, a malformed \
                one as `bad-file`.",
            verbs: vec![
                ("source", "urn:cap:slack:channel:{name}:file:read"),
                ("delete", "urn:cap:slack:channel:{name}:file:delete"),
            ],
        },
    ]
}

/// A message the door's bot posted, as the fake records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Post {
    pub ts: String,
    pub channel: String,
    pub thread: Option<String>,
    pub text: String,
}

/// A file the door's bot uploaded, as the fake records it once the upload is complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    /// Slack's id for the file.
    pub file: String,
    pub channel: String,
    pub thread: Option<String>,
    /// The filename Slack shows.
    pub title: String,
    pub bytes: Vec<u8>,
    /// The timestamp of the message that carries the file.
    pub ts: String,
}

/// A message in the fake's history, with the thread it is in.
#[derive(Debug, Clone)]
struct Stored {
    channel: String,
    thread: Option<String>,
    message: Message,
}

/// How many messages a page of the fake's history holds, unless the test sets it.
const FAKE_PAGE: usize = 100;

/// A timestamp as numbers, so `9.5` sorts before `10.5`.
fn ts_key(ts: &str) -> (u64, u64) {
    parse_ts(ts).unwrap_or((0, 0))
}

/// A timestamp read as Slack reads it: decimal seconds, so `100.5` is half a second in. `None`
/// for anything that is not digits, or digits, a dot and digits.
fn parse_ts(ts: &str) -> Option<(u64, u64)> {
    let (secs, frac) = ts.split_once('.').unwrap_or((ts, ""));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    if secs.is_empty() || !digits(secs) || !digits(frac) || frac.len() > 9 {
        return None;
    }
    let nanos = format!("{frac:0<9}").parse().ok()?;
    Some((secs.parse().ok()?, nanos))
}

/// What Slack answers for an `oldest` that is not a timestamp.
fn check_oldest(oldest: &str) -> Result<(), TransportError> {
    parse_ts(oldest)
        .map(|_| ())
        .ok_or_else(|| TransportError::Rejected("invalid_ts_oldest".to_owned()))
}

/// An in-memory `SlackTransport`: posts and reactions are recorded, events are fed by the test.
#[derive(Debug, Default)]
pub struct FakeSlack {
    history: Vec<Stored>,
    reactions: BTreeSet<(String, String)>,
    events: Vec<Event>,
    failures: VecDeque<TransportError>,
    answers: VecDeque<String>,
    files: BTreeMap<String, Vec<u8>>,
    downloads: Vec<String>,
    history_reads: Vec<String>,
    throttles: VecDeque<u64>,
    /// How many reads answer before one is rate limited, and that one's `Retry-After`.
    delayed_throttle: Option<(usize, u64)>,
    page_size: Option<usize>,
    /// Each step of an external upload the door has made, oldest first.
    upload_calls: Vec<String>,
    /// The bytes sent to each upload URL.
    uploaded: BTreeMap<String, Vec<u8>>,
    /// Slack's ids of the files whose upload URL was asked for, with the URL.
    pending: BTreeMap<String, String>,
    uploads: Vec<Upload>,
    /// Whether the next completed upload answers without the timestamp of its message.
    withhold_share: bool,
    /// The step of an upload that fails next, and how.
    upload_failure: Option<(UploadStep, TransportError)>,
}

/// One step of Slack's external upload, for a test that makes one fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UploadStep {
    Url,
    Bytes,
    Complete,
}

impl FakeSlack {
    pub fn new() -> Self {
        Self::default()
    }

    /// Makes `bytes` the file Slack serves at `url`.
    pub fn serve_file(&mut self, url: &str, bytes: &[u8]) {
        self.files.insert(url.to_owned(), bytes.to_vec());
    }

    /// Every URL the door has asked to download, oldest first.
    pub fn downloads(&self) -> &[String] {
        &self.downloads
    }

    /// The `oldest` of every `history` read the door has made, oldest first.
    pub fn history_reads(&self) -> &[String] {
        &self.history_reads
    }

    /// Makes the next call to the transport fail with `error`, as Slack would answer it.
    pub fn fail_next(&mut self, error: TransportError) {
        self.failures.push_back(error);
    }

    /// Makes the next post answer `ts` as the new message's timestamp, whatever its shape, as a
    /// Slack that answered something other than digits, a dot, digits would.
    pub fn answer_next_post(&mut self, ts: &str) {
        self.answers.push_back(ts.to_owned());
    }

    /// Makes the next read (`history` or `replies`) answer that Slack is rate limiting, with
    /// this `Retry-After`.
    pub fn rate_limit_next_read(&mut self, retry_after_secs: u64) {
        self.throttles.push_back(retry_after_secs);
    }

    /// Lets the next `reads` reads (`history` or `replies`) answer, then makes the one after
    /// them answer that Slack is rate limiting, with this `Retry-After`.
    pub fn rate_limit_read_after(&mut self, reads: usize, retry_after_secs: u64) {
        self.delayed_throttle = Some((reads, retry_after_secs));
    }

    /// Makes a page of `history` hold at most `size` messages.
    pub fn set_page_size(&mut self, size: usize) {
        self.page_size = Some(size.max(1));
    }

    /// Adds a message to a channel's history without an event, as one said while the door was
    /// away. A `thread_ts` other than its own `ts` makes it a reply in that thread.
    pub fn say(&mut self, channel: &str, message: HistoryMessage) {
        let thread = message.thread_ts.clone().filter(|t| *t != message.ts);
        self.history.push(Stored {
            channel: channel.to_owned(),
            thread,
            message: Message {
                ts: message.ts,
                user: message.user,
                bot: false,
                text: message.text,
                subtype: message.subtype,
                files: message.files,
            },
        });
    }

    fn next_read_failure(&mut self) -> Result<(), TransportError> {
        if let Some(retry_after_secs) = self.throttles.pop_front() {
            return Err(TransportError::RateLimited { retry_after_secs });
        }
        match self.delayed_throttle.take() {
            Some((0, retry_after_secs)) => return Err(TransportError::RateLimited { retry_after_secs }),
            Some((reads, retry_after_secs)) => self.delayed_throttle = Some((reads - 1, retry_after_secs)),
            None => {}
        }
        self.next_failure()
    }

    fn next_failure(&mut self) -> Result<(), TransportError> {
        match self.failures.pop_front() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Each step of every external upload the door has made, oldest first:
    /// `files.getUploadURLExternal`, `POST {url}` and `files.completeUploadExternal`.
    pub fn upload_calls(&self) -> &[String] {
        &self.upload_calls
    }

    /// Every file the door's bot has uploaded and shared, oldest first.
    pub fn uploads(&self) -> &[Upload] {
        &self.uploads
    }

    /// Makes the next completed upload answer without the timestamp of the message that carries
    /// the file, as Slack does while it is still sharing it.
    pub fn withhold_next_share(&mut self) {
        self.withhold_share = true;
    }

    /// Makes the next call of this upload `step` fail with `error`; the other steps answer.
    pub fn fail_upload_step(&mut self, step: UploadStep, error: TransportError) {
        self.upload_failure = Some((step, error));
    }

    fn upload_step(&mut self, step: UploadStep, call: String) -> Result<(), TransportError> {
        self.upload_calls.push(call);
        if self.upload_failure.as_ref().is_some_and(|(failing, _)| *failing == step) {
            return Err(self.upload_failure.take().expect("checked").1);
        }
        self.next_failure()
    }

    /// Every text message the door's bot has posted so far, oldest first; a message that only
    /// carries an uploaded file is in `uploads`.
    pub fn posts(&self) -> Vec<Post> {
        self.history
            .iter()
            .filter(|stored| stored.message.bot && stored.message.files.is_empty())
            .map(|stored| Post {
                ts: stored.message.ts.clone(),
                channel: stored.channel.clone(),
                thread: stored.thread.clone(),
                text: stored.message.text.clone(),
            })
            .collect()
    }

    /// Every reaction present, as (message timestamp, reaction name).
    pub fn reactions(&self) -> &BTreeSet<(String, String)> {
        &self.reactions
    }

    /// Queues an event for the next `take_events`. A message also joins the channel's history,
    /// so `replies` sees it.
    pub fn feed(&mut self, event: Event) {
        if let Event::Message {
            channel,
            user,
            ts,
            thread,
            text,
            files,
            ..
        } = &event
        {
            self.history.push(Stored {
                channel: channel.clone(),
                thread: thread.clone(),
                message: Message {
                    ts: ts.clone(),
                    user: user.clone(),
                    bot: false,
                    text: text.clone(),
                    subtype: (!files.is_empty()).then(|| "file_share".to_owned()),
                    files: files.clone(),
                },
            });
        }
        self.events.push(event);
    }
}

impl SlackTransport for FakeSlack {
    fn post(
        &mut self,
        channel: &str,
        thread: Option<&str>,
        text: &str,
    ) -> Result<String, TransportError> {
        self.next_failure()?;
        let ts = self
            .answers
            .pop_front()
            .unwrap_or_else(|| format!("1700000000.{:06}", self.history.len() + 1));
        self.history.push(Stored {
            channel: channel.to_owned(),
            thread: thread.map(str::to_owned),
            message: Message {
                ts: ts.clone(),
                user: "UBOT".to_owned(),
                bot: true,
                text: text.to_owned(),
                subtype: None,
                files: Vec::new(),
            },
        });
        Ok(ts)
    }

    fn react(
        &mut self,
        _channel: &str,
        message: &str,
        name: &str,
        add: bool,
    ) -> Result<(), TransportError> {
        self.next_failure()?;
        if !self.history.iter().any(|stored| stored.message.ts == message) {
            return Err(TransportError::Rejected("message_not_found".to_owned()));
        }
        let key = (message.to_owned(), name.to_owned());
        if add {
            self.reactions.insert(key);
        } else {
            self.reactions.remove(&key);
        }
        Ok(())
    }

    fn replies(
        &mut self,
        channel: &str,
        root: &str,
        oldest: Option<&str>,
    ) -> Result<Vec<Message>, TransportError> {
        self.next_read_failure()?;
        if let Some(o) = oldest {
            check_oldest(o)?;
        }
        let mut found: Vec<&Stored> = self
            .history
            .iter()
            .filter(|stored| {
                stored.channel == channel
                    && (stored.message.ts == root
                        || (stored.thread.as_deref() == Some(root)
                            && oldest.map_or(true, |o| ts_key(&stored.message.ts) > ts_key(o))))
            })
            .collect();
        found.sort_by_key(|stored| ts_key(&stored.message.ts));
        Ok(found.into_iter().map(|stored| stored.message.clone()).collect())
    }

    fn history(
        &mut self,
        channel: &str,
        oldest: &str,
        latest: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<(Vec<HistoryMessage>, Option<String>), TransportError> {
        self.history_reads.push(oldest.to_owned());
        self.next_read_failure()?;
        check_oldest(oldest)?;
        let latest = match latest {
            None => None,
            Some(l) => match parse_ts(l) {
                Some(key) => Some(key),
                None => return Err(TransportError::Rejected("invalid_ts_latest".to_owned())),
            },
        };
        // The cursor is the `ts` of the last message read: the next page is what is older.
        let cursor = match cursor {
            None => None,
            Some(c) => match c.split_once('.').and(parse_ts(c)) {
                Some(key) => Some(key),
                None => return Err(TransportError::Rejected("invalid_cursor".to_owned())),
            },
        };
        let before = latest.into_iter().chain(cursor).min();
        let mut top: Vec<&Stored> = self
            .history
            .iter()
            .filter(|s| {
                s.channel == channel
                    && s.thread.is_none()
                    && ts_key(&s.message.ts) > ts_key(oldest)
                    && before.map_or(true, |b| ts_key(&s.message.ts) < b)
            })
            .collect();
        top.sort_by(|a, b| ts_key(&b.message.ts).cmp(&ts_key(&a.message.ts)));
        let size = self.page_size.unwrap_or(FAKE_PAGE);
        let page = top
            .iter()
            .take(size)
            .map(|s| {
                let latest_reply = self
                    .history
                    .iter()
                    .filter(|r| {
                        r.channel == channel && r.thread.as_deref() == Some(s.message.ts.as_str())
                    })
                    .map(|r| r.message.ts.clone())
                    .max_by_key(|ts| ts_key(ts));
                HistoryMessage {
                    ts: s.message.ts.clone(),
                    user: s.message.user.clone(),
                    thread_ts: latest_reply.as_ref().map(|_| s.message.ts.clone()),
                    latest_reply,
                    subtype: s.message.subtype.clone(),
                    text: s.message.text.clone(),
                    files: s.message.files.clone(),
                }
            })
            .collect();
        let next = (size < top.len()).then(|| top[size - 1].message.ts.clone());
        Ok((page, next))
    }

    fn download(&mut self, url: &str, max: u64) -> Result<Vec<u8>, TransportError> {
        self.downloads.push(url.to_owned());
        self.next_failure()?;
        let bytes = self
            .files
            .get(url)
            .ok_or_else(|| TransportError::Rejected("HTTP 404".to_owned()))?;
        Ok(bytes[..bytes.len().min(max as usize)].to_vec())
    }

    fn upload_url(&mut self, filename: &str, length: u64) -> Result<(String, String), TransportError> {
        self.upload_step(UploadStep::Url, format!("files.getUploadURLExternal {filename} {length}"))?;
        let file = format!("F{:04}", self.pending.len() + 1);
        let url = format!("https://files.slack.com/upload/v1/{file}");
        self.pending.insert(file.clone(), url.clone());
        Ok((url, file))
    }

    fn upload_bytes(&mut self, url: &str, bytes: &[u8]) -> Result<(), TransportError> {
        self.upload_step(UploadStep::Bytes, format!("POST {url}"))?;
        self.uploaded.insert(url.to_owned(), bytes.to_vec());
        Ok(())
    }

    fn complete_upload(
        &mut self,
        file: &str,
        title: &str,
        channel: &str,
        thread: Option<&str>,
    ) -> Result<Option<String>, TransportError> {
        self.upload_step(UploadStep::Complete, format!("files.completeUploadExternal {file}"))?;
        let bytes = self
            .pending
            .get(file)
            .and_then(|url| self.uploaded.get(url))
            .cloned()
            .ok_or_else(|| TransportError::Rejected("file_not_found".to_owned()))?;
        let ts = format!("1700000000.{:06}", self.history.len() + 1);
        let shared = SlackFile { id: file.to_owned(), size: bytes.len() as u64, url_private: String::new() };
        self.history.push(Stored {
            channel: channel.to_owned(),
            thread: thread.map(str::to_owned),
            message: Message {
                ts: ts.clone(),
                user: "UBOT".to_owned(),
                bot: true,
                text: String::new(),
                subtype: Some("file_share".to_owned()),
                files: vec![shared],
            },
        });
        self.uploads.push(Upload {
            file: file.to_owned(),
            channel: channel.to_owned(),
            thread: thread.map(str::to_owned),
            title: title.to_owned(),
            bytes,
            ts: ts.clone(),
        });
        Ok((!std::mem::take(&mut self.withhold_share)).then_some(ts))
    }

    fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_capability_described_is_scoped_to_a_channel() {
        let verbs: Vec<_> = descriptions().into_iter().flat_map(|meta| meta.verbs).collect();
        assert!(!verbs.is_empty());
        for (verb, capability) in verbs {
            assert!(capability.starts_with("urn:cap:slack:channel:"), "{verb}: {capability}");
        }
    }

    #[test]
    fn a_scope_for_one_channel_and_action_admits_only_that() {
        let held = Capability::scoped([scope("gonk-chat", READ)]);
        assert_eq!(require(&held, "gonk-chat", READ), Ok(()));
        assert_eq!(
            require(&held, "gonk-chat", POST),
            Err(Refusal::NotGranted("urn:cap:slack:channel:gonk-chat:post".to_owned()))
        );
        assert!(require(&held, "fixme", READ).is_err());
    }

    #[test]
    fn a_post_is_recorded_and_returns_its_timestamp() {
        let mut slack = FakeSlack::new();
        let ts = slack.post("C1", None, "Blocked on a token").unwrap();
        assert_eq!(slack.posts().len(), 1);
        assert_eq!(slack.posts()[0].ts, ts);
        assert_eq!(slack.posts()[0].thread, None);
    }

    #[test]
    fn a_post_answers_the_timestamp_the_test_chose_then_mints_its_own_again() {
        let mut slack = FakeSlack::new();
        slack.answer_next_post("not-a-timestamp");
        assert_eq!(slack.post("C1", None, "Opening").unwrap(), "not-a-timestamp");
        assert_eq!(slack.posts()[0].ts, "not-a-timestamp");
        assert!(is_slack_ts(&slack.post("C1", None, "Again").unwrap()));
    }

    #[test]
    fn a_reply_names_the_message_it_is_in() {
        let mut slack = FakeSlack::new();
        let root = slack.post("C1", None, "Opening").unwrap();
        slack.post("C1", Some(&root), "Reply").unwrap();
        assert_eq!(slack.posts()[1].thread.as_deref(), Some(root.as_str()));
    }

    #[test]
    fn a_reaction_is_added_once_and_removed() {
        let mut slack = FakeSlack::new();
        let ts = slack.post("C1", None, "Opening").unwrap();
        slack.react("C1", &ts, "white_check_mark", true).unwrap();
        slack.react("C1", &ts, "white_check_mark", true).unwrap();
        assert_eq!(slack.reactions().len(), 1);
        slack.react("C1", &ts, "white_check_mark", false).unwrap();
        slack.react("C1", &ts, "white_check_mark", false).unwrap();
        assert!(slack.reactions().is_empty());
    }

    #[test]
    fn a_reaction_on_an_unknown_message_is_rejected() {
        let mut slack = FakeSlack::new();
        let err = slack.react("C1", "1700000000.999999", "tada", true).unwrap_err();
        assert_eq!(err, TransportError::Rejected("message_not_found".to_owned()));
    }

    #[test]
    fn replies_are_the_opening_message_then_the_fed_replies() {
        let mut slack = FakeSlack::new();
        let root = slack.post("C1", None, "Blocked on a token").unwrap();
        slack.feed(Event::Message {
            id: "Ev1".to_owned(),
            channel: "C1".to_owned(),
            user: "U1".to_owned(),
            ts: "1700000100.000001".to_owned(),
            thread: Some(root.clone()),
            text: "Which token?".to_owned(),
            files: Vec::new(),
        });
        let messages = slack.replies("C1", &root, None).unwrap();
        assert_eq!(messages.len(), 2);
        assert!(messages[0].bot && messages[0].text == "Blocked on a token");
        assert!(!messages[1].bot && messages[1].user == "U1");
    }

    fn said(ts: &str, thread: Option<&str>, text: &str) -> HistoryMessage {
        HistoryMessage {
            ts: ts.to_owned(),
            user: "U1".to_owned(),
            thread_ts: thread.map(str::to_owned),
            latest_reply: None,
            subtype: None,
            text: text.to_owned(),
            files: Vec::new(),
        }
    }

    #[test]
    fn history_pages_top_level_messages_after_oldest_newest_first() {
        let mut slack = FakeSlack::new();
        slack.set_page_size(2);
        for n in 1..=4 {
            slack.say("C1", said(&format!("1700000{n}00.000001"), None, &format!("m{n}")));
        }
        slack.say("C1", said("1700000900.000001", Some("1700000200.000001"), "reply"));
        let (page, next) = slack.history("C1", "1700000100.000001", None, None).unwrap();
        let texts: Vec<_> = page.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["m4", "m3"]);
        let (page, next) = slack.history("C1", "1700000100.000001", None, next.as_deref()).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].text, "m2");
        assert_eq!(page[0].latest_reply.as_deref(), Some("1700000900.000001"));
        assert_eq!(page[0].thread_ts.as_deref(), Some("1700000200.000001"));
        assert_eq!(next, None);
    }

    #[test]
    fn history_before_latest_pages_what_is_older_than_it_newest_first() {
        let mut slack = FakeSlack::new();
        slack.set_page_size(2);
        for n in 1..=5 {
            slack.say("C1", said(&format!("1700000{n}00.000001"), None, &format!("m{n}")));
        }
        let latest = Some("1700000400.000001");
        let (page, next) = slack.history("C1", "1700000100.000001", latest, None).unwrap();
        let texts: Vec<_> = page.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["m3", "m2"]);
        assert_eq!(next, None);
        assert!(slack.history("C1", "0.0", Some("soon"), None).is_err());
    }

    #[test]
    fn replies_after_oldest_keep_the_opening_message() {
        let mut slack = FakeSlack::new();
        slack.say("C1", said("1700000100.000001", None, "root"));
        slack.say("C1", said("1700000200.000001", Some("1700000100.000001"), "old"));
        slack.say("C1", said("1700000300.000001", Some("1700000100.000001"), "new"));
        let got = slack.replies("C1", "1700000100.000001", Some("1700000200.000001")).unwrap();
        let texts: Vec<_> = got.iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, ["root", "new"]);
    }

    #[test]
    fn the_next_read_can_be_rate_limited_once() {
        let mut slack = FakeSlack::new();
        slack.rate_limit_next_read(7);
        assert_eq!(
            slack.history("C1", "0.0", None, None).unwrap_err(),
            TransportError::RateLimited { retry_after_secs: 7 }
        );
        assert!(slack.history("C1", "0.0", None, None).is_ok());
    }

    #[test]
    fn fed_events_are_taken_once_in_order() {
        let mut slack = FakeSlack::new();
        let reaction = Event::Reaction {
            id: "Ev2".to_owned(),
            channel: "C1".to_owned(),
            user: "U1".to_owned(),
            message: "1700000000.000001".to_owned(),
            name: "tada".to_owned(),
        };
        slack.feed(reaction.clone());
        assert_eq!(slack.take_events(), vec![reaction]);
        assert!(slack.take_events().is_empty());
    }

    #[test]
    fn every_resource_is_described_with_its_capabilities() {
        let described: Vec<&str> = descriptions().iter().map(|meta| meta.resource).collect();
        assert_eq!(
            described,
            [
                "urn:slack:channel:{name}",
                "urn:slack:channel:{name}:thread:{key}",
                "urn:slack:channel:{name}:thread:{key}:file",
                "urn:slack:channel:{name}:thread:{key}:reaction:{reaction}",
                "urn:slack:channel:{name}:inbox",
                "urn:slack:channel:{name}:file:b3:{hex}",
            ]
        );
        for meta in descriptions() {
            assert!(!meta.description.is_empty());
        }
    }

    #[test]
    fn no_description_carries_a_token() {
        for meta in descriptions() {
            assert!(!meta.description.contains("xoxb-"));
            assert!(!meta.description.contains("xapp-"));
        }
    }

    #[test]
    fn an_undeclared_channel_is_refused_as_no_channel_naming_it() {
        let declared = ["gonk-chat".to_owned()];
        assert_eq!(check_channel(&declared, "gonk-chat"), Ok("gonk-chat"));
        let err = check_channel(&declared, "random").unwrap_err();
        assert_eq!(err.code(), "no-channel");
        assert_eq!(err, Refusal::NoChannel("random".to_owned()));
    }

    #[test]
    fn a_key_with_a_space_is_refused() {
        let err = check_key("item 54").unwrap_err();
        assert_eq!(err.code(), "bad-key");
    }

    #[test]
    fn a_key_of_letters_digits_dots_underscores_and_dashes_is_accepted() {
        assert_eq!(check_key("carducci-54.v2_final"), Ok("carducci-54.v2_final"));
    }

    #[test]
    fn an_empty_key_is_refused() {
        assert_eq!(check_key(""), Err(Refusal::BadKey));
    }

    #[test]
    fn a_key_of_exactly_the_longest_length_is_accepted_and_one_longer_refused() {
        let longest = "k".repeat(MAX_KEY_LEN);
        assert_eq!(check_key(&longest), Ok(longest.as_str()));
        assert_eq!(check_key(&"k".repeat(MAX_KEY_LEN + 1)), Err(Refusal::BadKey));
    }

    #[test]
    fn a_key_with_a_non_ascii_letter_is_refused() {
        assert_eq!(check_key("café"), Err(Refusal::BadKey));
    }
}
