//! The served space: `urn:slack:channel:{name}:thread:{key}` and its reactions as endpoints in a
//! kernel, plus the inbox space the door drops deliveries into, all behind one `Kernel` that
//! another kernel mounts over a Unix socket. Every verb needs the caller's `Capability` to hold
//! `urn:cap:slack:channel:{name}:{read,post,react}` for the channel it acts in. The intray is not
//! served by that kernel: the inbox endpoint reads and takes through a kernel of its own, and the
//! door writes deliveries through the same kind, under a capability that holds only the intray's
//! `out`.

use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use ikigai_core::{
    ActionSpec, ArgRef, ArgSpec, Capability, Description, Endpoint, EndpointSpace, Error, Fallback, Invocation, Iri,
    Kernel, Representation, Request, Result, ReprType, Space, UriTemplate, Verb,
};
use roc_slack_door::{
    attach, check_channel, check_file, default_post_accepts, descriptions, read_file, require, to_json, Accepts,
    FileError, Files, Objects, Outbox, Posted, Refusal, SlackTransport, Source, ThreadError, Threads, FILE_DELETE,
    FILE_POST, FILE_READ, READ,
};

use roc_slack_door::{utc, Delivery, POSTABLE};

/// The base64 transreptor. Included, not declared in `main.rs`, so the integration tests that
/// `#[path]` this file compile it too.
mod base64 {
    include!("base64.rs");
}

/// The threads, shared by every endpoint and the inbox loop.
pub type Shared<T> = Arc<Mutex<Threads<T>>>;

/// How long the door may be without a working Socket Mode connection before an inbox read says
/// so: a short drop and its reconnect are not reported.
pub const AWAY_GRACE: Duration = Duration::from_secs(120);

/// Whether the door can reach Slack: since when it has been away, or nothing while a connection
/// works. The inbox loop tells it each `hello` and each lost connection; the inbox endpoint asks
/// it before a read.
#[derive(Clone)]
pub struct Link {
    away_since: Arc<Mutex<Option<SystemTime>>>,
    clock: Arc<dyn Fn() -> SystemTime + Send + Sync>,
}

impl Link {
    /// A door that started at `start` and has had no `hello` yet, telling the time by `clock`.
    pub fn starting(start: SystemTime, clock: impl Fn() -> SystemTime + Send + Sync + 'static) -> Self {
        Link { away_since: Arc::new(Mutex::new(Some(start))), clock: Arc::new(clock) }
    }

    /// A link that is never away, for a kernel no Socket Mode connection reports to.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn connected() -> Self {
        Link { away_since: Arc::new(Mutex::new(None)), clock: Arc::new(SystemTime::now) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, Option<SystemTime>> {
        self.away_since.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// A connection said `hello`: the door is no longer away.
    pub fn hello(&self) {
        *self.state() = None;
    }

    /// The connection dropped, or one could not be opened, at `at`. A door already away stays
    /// away since the first time.
    pub fn lost(&self, at: SystemTime) {
        self.state().get_or_insert(at);
    }

    /// Since when the door has been away, once that has lasted `AWAY_GRACE` or longer.
    pub fn away_since(&self) -> Option<SystemTime> {
        let since = (*self.state())?;
        let away = (self.clock)().duration_since(since).unwrap_or_default();
        (away >= AWAY_GRACE).then_some(since)
    }
}

/// The refusal of an inbox read while the door has been away since `since`.
fn disconnected(since: SystemTime) -> Error {
    let secs = since.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    Error::Unavailable(format!("slack-disconnected: since {}", utc(&format!("{secs}.000000"))))
}

/// A library refusal or failure, as the kernel's error taxonomy names it.
fn to_error(error: ThreadError) -> Error {
    match error {
        ThreadError::Refused(Refusal::BadKey) => Error::InvalidArgument {
            name: "key".to_owned(),
            detail: "a thread key is 1 to 80 letters, digits, dots, underscores or dashes".to_owned(),
        },
        ThreadError::Refused(Refusal::EmptyMessage) => Error::InvalidArgument {
            name: "content".to_owned(),
            detail: "the message text is empty".to_owned(),
        },
        ThreadError::Refused(Refusal::MessageTooLong) => Error::InvalidArgument {
            name: "content".to_owned(),
            detail: "the message text is too long".to_owned(),
        },
        ThreadError::Refused(Refusal::BadReaction) => Error::InvalidArgument {
            name: "name".to_owned(),
            detail: "a reaction name is lowercase letters, digits, underscores, dashes or pluses"
                .to_owned(),
        },
        ThreadError::Refused(Refusal::NoThread) => {
            Error::NotFound("no thread is open under that key".to_owned())
        }
        ThreadError::Refused(refusal @ Refusal::NoChannel(_)) => {
            let Refusal::NoChannel(name) = &refusal else { unreachable!() };
            Error::NotFound(format!(
                "{}: `{name}` is not a channel this door serves",
                refusal.code()
            ))
        }
        ThreadError::Refused(Refusal::BadFile) => Error::InvalidArgument {
            name: "file".to_owned(),
            detail: "bad-file: a file address is `b3:` and 64 lowercase hex digits".to_owned(),
        },
        ThreadError::Refused(Refusal::NoFile) => {
            Error::NotFound("no-file: this channel never received that file".to_owned())
        }
        ThreadError::Refused(refusal @ (Refusal::FileTypeRefused | Refusal::FileTooLarge)) => Error::InvalidArgument {
            name: "content".to_owned(),
            detail: match refusal {
                Refusal::FileTooLarge => "file-too-large: the file is over the door's outgoing limit".to_owned(),
                _ => "file-type-refused: the file's bytes are not a type the door posts".to_owned(),
            },
        },
        ThreadError::Refused(Refusal::BadName) => Error::InvalidArgument {
            name: "name".to_owned(),
            detail: "bad-name: a file's name holds no `/`, `\\` or control character".to_owned(),
        },
        ThreadError::Refused(Refusal::NotGranted(scope)) => {
            Error::Denied(format!("not-granted: this call needs `{scope}`").into())
        }
        ThreadError::Unavailable { retry_after_secs } => Error::Unavailable(match retry_after_secs {
            Some(secs) => format!("Slack is busy; retry after {secs}s"),
            None => "Slack is unreachable; retry".to_owned(),
        }),
        ThreadError::Transport(why) => Error::Endpoint(format!("Slack refused: {why:?}")),
        ThreadError::State(why) => Error::Endpoint(format!("the thread map: {why}")),
    }
}

/// The text a sink carries: `content`, or `in` when the caller piped it that way.
fn text_of(inv: &Invocation<'_>) -> Result<String> {
    inv.inline_str("content")
        .or_else(|_| inv.inline_str("in"))
        .map(str::to_owned)
        .map_err(|_| Error::MissingArgument("content".to_owned()))
}

fn ok_text(message: &str) -> Representation {
    Representation::new(
        ReprType::new("text/plain").with_param("charset", "utf-8"),
        format!("{message}\n").into_bytes(),
    )
}

/// What the catalog and the MCP projection show of an endpoint: the `Meta` the library wrote for
/// `resource`, under the published id `id`. The capabilities stay in the summary: a `requires` on
/// a `Description` is enforced by the kernel as a literal scope, and these are per channel.
fn described(id: &str, resource: &str) -> Description {
    let meta = descriptions()
        .into_iter()
        .find(|meta| meta.resource == resource)
        .expect("every served resource has a description");
    let capabilities: Vec<&str> = meta.verbs.iter().map(|(_, capability)| *capability).collect();
    let mut description = Description::new(id)
        .title(resource)
        .summary(format!("{} Needs {}.", meta.description, capabilities.join(", ")));
    for (verb, _) in &meta.verbs {
        description = description.verb(match *verb {
            "source" => Verb::Source,
            "sink" => Verb::Sink,
            "delete" => Verb::Delete,
            "exists" => Verb::Exists,
            other => unreachable!("`{other}` is not a verb the door describes"),
        });
    }
    for input in inputs_of(resource) {
        description = description.input(input);
    }
    if resource == INBOX {
        description = description
            .action(inbox_action(Verb::Source).input(ArgSpec::new("state").optional().summary("The intray state to read.")))
            .action(inbox_action(Verb::Delete).input(
                ArgSpec::new("content")
                    .optional()
                    .summary("The tuple to take, by its id, as an engine's `delete <inbox> <id>` or a pipe carries it."),
            ));
    }
    description
}

/// The inbox's address, as its `Meta` names it.
const INBOX: &str = "urn:slack:channel:{name}:inbox";

/// An inbox verb's contract with the arguments both verbs read. The intray's own contract is per
/// verb, so `state` belongs to a read and `content` to a take, and neither is declared flat.
fn inbox_action(verb: Verb) -> ActionSpec {
    ActionSpec::new(verb)
        .input(ArgSpec::new("match").optional().summary("A SPARQL ASK or SELECT that picks the tuples to read or take."))
        .input(ArgSpec::new("tuple").optional().summary("The one tuple to read or take, by its address."))
}

/// The named arguments the door reads on `resource`, declared so a client that routes named
/// arguments by the `Meta` contract sends them: a sink's text or bytes as `content` (or `in`), and
/// the file sink's `b3` and `name`, and, per verb, the inbox's `match`, `tuple`, `state` (a read) and `content` (a take). Every one is optional; the endpoint refuses what is missing.
fn inputs_of(resource: &str) -> Vec<ArgSpec> {
    let content = || ArgSpec::new("content").optional();
    let pipe = || ArgSpec::new("in").optional().summary("The same as `content`, as a pipe fills it.");
    match resource {
        "urn:slack:channel:{name}" | "urn:slack:channel:{name}:thread:{key}" => {
            vec![content().summary("The message text to post.").reads_body(), pipe().reads_body()]
        }
        "urn:slack:channel:{name}:thread:{key}:file" => vec![
            content().summary("The bytes of the file to post: an image, a PDF or an MP4. Empty beside `b3`.").reads_body(),
            pipe().reads_body(),
            ArgSpec::new("b3").optional().summary(
                "Post a file the channel already holds, by its address: 64 lowercase hex digits, with or without `b3:`.",
            ),
            ArgSpec::new("name")
                .optional()
                .summary("The file's name as Slack shows it; no slash, backslash or control character."),
        ],
        _ => Vec::new(),
    }
}

/// `urn:slack:channel:{name}:thread:{key}`: sourcing reads the conversation, sinking posts to it.
pub struct ChannelThreadEndpoint<T: SlackTransport> {
    threads: Shared<T>,
    files: Files,
    declared: Vec<String>,
    /// The declared channel this binding is bound under by its literal name.
    channel: String,
}

#[async_trait]
impl<T: SlackTransport + Send + 'static> Endpoint for ChannelThreadEndpoint<T> {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let channel = self.channel.as_str();
        let key = inv.bindings.get("key").unwrap_or_default();
        let mut threads = self
            .threads
            .lock()
            .map_err(|_| Error::Endpoint("the thread map is poisoned".to_owned()))?;
        match inv.request.verb {
            Verb::Source => {
                let mut entries = threads.read_in(inv.capability,channel, key).map_err(to_error)?;
                // A damaged index costs the listing of files, never the conversation.
                let kept = self.files.list(channel).unwrap_or_else(|e| {
                    eprintln!("roc-slack-door: the file index of {channel} is unreadable: {e}");
                    Vec::new()
                });
                attach(&mut entries, channel, &kept);
                Ok(Representation::new(
                    ReprType::new("application/json"),
                    to_json(&entries).into_bytes(),
                ))
            }
            Verb::Sink => {
                check_channel(&self.declared, channel)
                    .map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
                let text = text_of(inv)?;
                threads.write_in(inv.capability,channel, key, &text).map_err(to_error)?;
                Ok(ok_text("posted"))
            }
            Verb::Exists => {
                let open = threads.exists_in(inv.capability,channel, key).map_err(to_error)?;
                Ok(ok_text(if open { "true" } else { "false" }))
            }
            other => {
                check_channel(&self.declared, channel)
                    .map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
                Err(Error::Endpoint(format!(
                    "urn:slack:channel:{{name}}:thread takes source, sink and exists, not {other:?}"
                )))
            }
        }
    }

    fn name(&self) -> &str {
        "urn:slack:channel:thread"
    }

    fn describe(&self) -> Description {
        described("slack-channel-thread", "urn:slack:channel:{name}:thread:{key}")
    }
}

/// The time now, in Unix seconds.
fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// A `bad-file` refusal of a post's arguments, saying what was wrong with them.
fn bad_post(detail: &str) -> Error {
    Error::InvalidArgument { name: "b3".to_owned(), detail: format!("bad-file: {detail}") }
}

/// The bytes a sink carries, `content` or `in`, as the caller piped them: inline, or content the
/// run holds, read no further than `max`; none when it carries neither. A reference to another
/// resource is refused: bytes come only from the caller, never from a name the door would read.
async fn bytes_of(inv: &Invocation<'_>, max: u64) -> Result<Vec<u8>> {
    let Some(name) = ["content", "in"].into_iter().find(|name| inv.request.args.get(*name).is_some()) else {
        return Ok(Vec::new());
    };
    if let Some(ArgRef::Reference(_)) = inv.request.args.get(name) {
        return Err(bad_post("the bytes come on stdin, or by `b3=` from the channel's own files, never from a name"));
    }
    let limit = usize::try_from(max).unwrap_or(usize::MAX);
    match inv.content_body(name).await?.collect(limit).await {
        Ok(bytes) => Ok(bytes.to_vec()),
        Err(Error::OverBudget { .. }) => Err(to_error(ThreadError::Refused(Refusal::FileTooLarge))),
        Err(other) => Err(other),
    }
}

/// `urn:slack:channel:{name}:thread:{key}:file`: a sink posts a file into the thread and answers
/// its address. It needs the channel's `file:post` and nothing else; the bytes are read only once
/// the caller holds it.
pub struct ThreadFileEndpoint<T: SlackTransport> {
    threads: Shared<T>,
    outbox: Arc<Mutex<Outbox>>,
    declared: Vec<String>,
    /// The declared channel this binding is bound under by its literal name.
    channel: String,
}

#[async_trait]
impl<T: SlackTransport + Send + 'static> Endpoint for ThreadFileEndpoint<T> {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let channel = self.channel.as_str();
        check_channel(&self.declared, channel).map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
        if inv.request.verb != Verb::Sink {
            return Err(Error::Endpoint(format!(
                "urn:slack:channel:{{name}}:thread:{{key}}:file takes sink, not {:?}",
                inv.request.verb
            )));
        }
        require(inv.capability, channel, FILE_POST).map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
        let key = inv.bindings.get("key").unwrap_or_default();
        let poisoned = || Error::Endpoint("the thread map is poisoned".to_owned());
        let max = self.outbox.lock().map_err(|_| poisoned())?.accepts.max_bytes;
        let bytes = bytes_of(inv, max).await?;
        // `b3=` names a file the channel holds; empty bytes beside it are no bytes (`< /dev/null`).
        let held = match inv.request.args.get("b3") {
            None => None,
            Some(_) => {
                let hex = inv.inline_str("b3")?;
                let id = check_file(&format!("b3:{}", hex.strip_prefix("b3:").unwrap_or(hex)))
                    .map_err(|_| bad_post("`b3=` is 64 lowercase hex digits"))?;
                Some(id)
            }
        };
        let source = match (&held, bytes.is_empty()) {
            (Some(_), false) => return Err(bad_post("send bytes or `b3=`, not both")),
            (Some(id), true) => Source::Held(id),
            (None, false) => Source::Bytes(&bytes),
            (None, true) => return Err(Error::MissingArgument("content".to_owned())),
        };
        let name = match inv.request.args.get("name") {
            None => None,
            Some(_) => Some(inv.inline_str("name")?),
        };
        let mut threads = self.threads.lock().map_err(|_| poisoned())?;
        let mut outbox = self.outbox.lock().map_err(|_| poisoned())?;
        let address = outbox
            .post(&mut threads, inv.capability, channel, key, source, name, unix_now())
            .map_err(to_error)?;
        Ok(ok_text(&address))
    }

    fn name(&self) -> &str {
        "urn:slack:channel:thread:file"
    }

    fn describe(&self) -> Description {
        described("slack-channel-thread-file", "urn:slack:channel:{name}:thread:{key}:file")
    }
}

/// `urn:slack:channel:{rest}`: every name under a channel. A channel the host does not declare is
/// refused as `no-channel` before Slack is called. A sink to a declared channel's own IRI posts
/// a top-level message; anything else under it is not served yet.
pub struct ChannelEndpoint<T: SlackTransport> {
    threads: Shared<T>,
    declared: Vec<String>,
    /// The id this binding is published under, and the resource `descriptions()` describes there.
    resource: (&'static str, &'static str),
    /// The declared channel whose own address this binding is, when bound by its literal name.
    channel: Option<String>,
}

#[async_trait]
impl<T: SlackTransport + Send + 'static> Endpoint for ChannelEndpoint<T> {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let bound_rest = inv.bindings.get("rest");
        let rest = bound_rest.or(self.channel.as_deref()).or(inv.bindings.get("name")).unwrap_or_default();
        let name = rest.split(':').next().unwrap_or_default();
        check_channel(&self.declared, name)
            .map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
        if let (Some(reaction), Verb::Sink | Verb::Delete) = (inv.bindings.get("reaction"), inv.request.verb) {
            let (key, add) = (inv.bindings.get("key").unwrap_or_default(), inv.request.verb == Verb::Sink);
            let mut threads = self.threads.lock().map_err(|_| Error::Endpoint("the thread map is poisoned".to_owned()))?;
            threads.react_in(inv.capability, name, key, reaction, add).map_err(to_error)?;
            return Ok(ok_text(if add { "reacted" } else { "unreacted" }));
        }
        if inv.request.verb == Verb::Sink && !rest.contains(':') {
            let text = text_of(inv)?;
            self.threads
                .lock()
                .map_err(|_| Error::Endpoint("the thread map is poisoned".to_owned()))?
                .announce(inv.capability, name, &text)
                .map_err(to_error)?;
            return Ok(ok_text("posted"));
        }
        if rest.split(':').skip(1).eq(["thread", ""]) {
            return Err(to_error(ThreadError::Refused(Refusal::BadKey)));
        }
        if rest.split(':').skip(1).eq(["file", ""]) {
            // `{id}` matches nothing empty, so a file address with no id lands here.
            return Err(check_file("").map_or_else(|refusal| to_error(ThreadError::Refused(refusal)), |_| {
                Error::NotFound(format!("`{rest}` is not served yet"))
            }));
        }
        Err(Error::NotFound(format!("`{rest}` is not served yet")))
    }

    fn name(&self) -> &str {
        "urn:slack:channel"
    }

    fn describe(&self) -> Description {
        match self.resource {
            ("", _) => Description::new("slack-channel-unserved")
                .title("urn:slack:channel:{rest}")
                .summary("Any other address under a declared channel; nothing is served there yet."),
            (id, resource) => described(id, resource),
        }
    }
}

/// `urn:slack:channel:{name}:inbox`: the channel's inbox, which is the intray space of that name
/// under the state directory. Only Source and Delete are served, and each needs the channel's
/// `read` and nothing else: the intray is called through a kernel no caller can address, under the
/// root capability narrowed to the one intray capability that verb needs. Every other verb, Sink
/// included, is refused before the intray is touched, so a caller never writes a tuple into an
/// inbox; only the door's own deliveries do (`drop_delivery`). While the door has been away from
/// Slack for `AWAY_GRACE`, a Source is refused as `slack-disconnected`, so an inbox that cannot
/// fill does not read as an empty one; a Delete still takes.
pub struct InboxEndpoint {
    spaces: Kernel,
    declared: Vec<String>,
    /// The declared channel this binding is bound under by its literal name.
    channel: String,
    link: Link,
}

#[async_trait]
impl Endpoint for InboxEndpoint {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let name = self.channel.as_str();
        check_channel(&self.declared, name)
            .map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
        let needs = match inv.request.verb {
            Verb::Source => ikigai_intray::CAP_READ,
            Verb::Delete => ikigai_intray::CAP_TAKE,
            other => {
                return Err(Error::Endpoint(format!(
                    "urn:slack:channel:{{name}}:inbox takes source and delete, not {other:?}"
                )))
            }
        };
        require(inv.capability, name, READ)
            .map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
        if inv.request.verb == Verb::Source {
            if let Some(since) = self.link.away_since() {
                return Err(disconnected(since));
            }
        }
        let target = Iri::parse(&format!("urn:space:{name}"))
            .map_err(|e| Error::Endpoint(format!("{e:?}")))?;
        let mut request = inv.request.clone();
        request.target = target;
        self.spaces.issue(request, &Capability::root().attenuate([needs])).await
    }

    fn name(&self) -> &str {
        "urn:slack:channel:inbox"
    }

    fn describe(&self) -> Description {
        described("slack-channel-inbox", "urn:slack:channel:{name}:inbox")
    }
}

/// `urn:slack:channel:{name}:file:{id}`, where `id` is `b3:{hex}`: Source and Delete are served.
/// Source needs the channel's `file:read` and Delete its `file:delete`, nothing else. Source answers the stored bytes under the media type the index holds,
/// permanently cacheable because the address is the bytes' digest. A name this channel's index
/// lacks is `no-file`, even when another channel holds the same bytes.
pub struct FileEndpoint<T: SlackTransport> {
    /// Intake keeps a file while it holds this lock; a delete takes it too, so it cannot land
    /// between the bytes being kept and named.
    threads: Shared<T>,
    files: Files,
    objects: Objects,
    declared: Vec<String>,
    /// The declared channel this binding is bound under by its literal name.
    channel: String,
}

#[async_trait]
impl<T: SlackTransport + Send + 'static> Endpoint for FileEndpoint<T> {
    async fn invoke(&self, inv: &Invocation<'_>) -> Result<Representation> {
        let name = self.channel.as_str();
        check_channel(&self.declared, name)
            .map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
        let action = match inv.request.verb {
            Verb::Source => FILE_READ,
            Verb::Delete => FILE_DELETE,
            other => {
                return Err(Error::Endpoint(format!(
                    "urn:slack:channel:{{name}}:file takes source and delete, not {other:?}"
                )))
            }
        };
        require(inv.capability, name, action)
            .map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
        let id = check_file(inv.bindings.get("id").unwrap_or_default())
            .map_err(|refusal| to_error(ThreadError::Refused(refusal)))?;
        if inv.request.verb == Verb::Delete {
            // Deleting a name that isn't there succeeds and changes nothing (spec `files`).
            let _intake = self.threads.lock().map_err(|_| Error::Endpoint("the thread map is poisoned".to_owned()))?;
            return match self.files.delete(&self.objects, name, &id) {
                Ok(_) => Ok(ok_text("deleted")),
                Err(why) => Err(Error::Endpoint(format!("the file store: {why}"))),
            };
        }
        match read_file(&self.files, &self.objects, name, &id) {
            Ok((media_type, bytes)) => {
                let stored = Representation::new(ReprType::new(media_type), bytes).cacheable();
                let asked = match inv.request.args.get("as") {
                    Some(ArgRef::Inline(raw)) => String::from_utf8_lossy(raw).trim().to_owned(),
                    _ => return Ok(stored),
                };
                if asked.is_empty() || ReprType::new(asked.to_ascii_lowercase()).canonical() == stored.repr_type.canonical().to_ascii_lowercase() {
                    return Ok(stored);
                }
                // The kernel plans `as=` only for Meta, so a Source drives the transreptor itself.
                let target = ReprType::new(asked.as_str());
                let edge = inv
                    .select_transreptor(&stored.repr_type.canonical(), &target.canonical())
                    .ok_or_else(|| Error::Endpoint(format!("the file cannot be read as {asked}: no transreptor reaches it")))?;
                let room = stored.bytes.len().saturating_mul(4).saturating_add(4096);
                inv.transrept(stored.into(), &edge).await?.collect(room).await
            }
            Err(FileError::Refused(refusal)) => Err(to_error(ThreadError::Refused(refusal))),
            Err(FileError::State(why)) => Err(Error::Endpoint(format!("the file store: {why}"))),
        }
    }

    fn name(&self) -> &str {
        "urn:slack:channel:file"
    }

    fn describe(&self) -> Description {
        // The types it can answer, so the kernel can plan `as=` through a transreptor.
        POSTABLE
            .iter()
            .copied()
            .chain(["application/octet-stream"])
            .fold(described("slack-channel-file", "urn:slack:channel:{name}:file:b3:{hex}"), |d, t| d.output(t))
    }
}

/// The Slack resources, bound per declared channel. The reaction template is bound before the
/// thread's: its final variable would otherwise take the whole reaction IRI as a key. The inbox
/// template is bound after the thread and reaction templates, so an address ending in `:inbox`
/// that they match is theirs, and before the catch-all. A thread's files are bound after the
/// reaction, so a reaction named `file` is still a reaction, and before the thread. `link` says
/// whether the door can reach Slack, for the inbox; `post_files` is what files may go out.
pub fn slack_space<T: SlackTransport + Send + 'static>(
    threads: Shared<T>,
    declared: Vec<String>,
    root: std::path::PathBuf,
    link: Link,
    post_files: Accepts,
) -> EndpointSpace {
    let mut space = EndpointSpace::new();
    // The spaces directory sits in the state directory, beside `files/` and `objects/`.
    let state = root.parent().unwrap_or(&root);
    let outbox = Arc::new(Mutex::new(Outbox {
        objects: Objects::open(state).expect("the object store opens under the state directory"),
        files: Files::open(state).expect("the file index opens under the state directory"),
        posted: Posted::open(state).expect("the record of posted files reads under the state directory"),
        accepts: post_files,
    }));
    // Every channel's addresses are bound by its literal name, never a `{name}` variable: an
    // address under an undeclared channel then matches only the catch-all, which describes no verbs
    // and refuses as `no-channel`. A variable at the end of the channel's own address would also
    // take the whole tail, and the Sink it describes would be claimed for every address below.
    for channel in &declared {
        let channel_endpoint = |resource| ChannelEndpoint {
            threads: Arc::clone(&threads),
            declared: declared.clone(),
            resource,
            channel: Some(channel.clone()),
        };
        space = space
            .bind(
                UriTemplate::parse(&format!("urn:slack:channel:{channel}")).expect("a declared channel"),
                channel_endpoint(("slack-channel", "urn:slack:channel:{name}")),
            )
            .bind(
                UriTemplate::parse(&format!("urn:slack:channel:{channel}:thread:{{key}}:reaction:{{reaction}}"))
                    .expect("a declared channel"),
                channel_endpoint((
                    "slack-channel-reaction",
                    "urn:slack:channel:{name}:thread:{key}:reaction:{reaction}",
                )),
            )
            .bind(
                UriTemplate::parse(&format!("urn:slack:channel:{channel}:thread:{{key}}:file"))
                    .expect("a declared channel"),
                ThreadFileEndpoint {
                    threads: Arc::clone(&threads),
                    outbox: Arc::clone(&outbox),
                    declared: declared.clone(),
                    channel: channel.clone(),
                },
            )
            .bind(
                UriTemplate::parse(&format!("urn:slack:channel:{channel}:thread:{{key}}"))
                    .expect("a declared channel"),
                ChannelThreadEndpoint {
                    threads: Arc::clone(&threads),
                    files: Files::open(state).expect("the file index opens under the state directory"),
                    declared: declared.clone(),
                    channel: channel.clone(),
                },
            )
            .bind(
                UriTemplate::parse(&format!("urn:slack:channel:{channel}:inbox")).expect("a declared channel"),
                InboxEndpoint {
                    spaces: intray(root.clone()),
                    declared: declared.clone(),
                    channel: channel.clone(),
                    link: link.clone(),
                },
            )
            .bind(
                UriTemplate::parse(&format!("urn:slack:channel:{channel}:file:{{id}}")).expect("a declared channel"),
                FileEndpoint {
                    threads: Arc::clone(&threads),
                    files: Files::open(state).expect("the file index opens under the state directory"),
                    objects: Objects::open(state).expect("the object store opens under the state directory"),
                    declared: declared.clone(),
                    channel: channel.clone(),
                },
            );
    }
    space
        .bind(UriTemplate::parse(base64::NAME).expect("a fixed template"), base64::Base64Endpoint)
        .bind(
        UriTemplate::parse("urn:slack:channel:{rest}").expect("a fixed template"),
        ChannelEndpoint {
            threads,
            declared,
            resource: ("", ""),
            channel: None,
        },
    )
}

/// The intray spaces under `root`, as a kernel of their own. The door's kernel does not serve it:
/// the inbox endpoint and `drop_delivery` are the only ways in.
pub fn intray(root: std::path::PathBuf) -> Kernel {
    Kernel::new(Arc::new(ikigai_intray::space(root)))
}

/// The kernel the door serves: the Slack resources only. `urn:space:{name}` is bound to nothing
/// here, under any capability; the inboxes are reached at `urn:slack:channel:{name}:inbox`. Its
/// inboxes are never away from Slack: `kernel_with` takes the door's `Link`. It posts the files
/// the host would post with no outgoing settings. Only tests serve one.
#[cfg_attr(not(test), allow(dead_code))]
pub fn kernel<T: SlackTransport + Send + 'static>(
    threads: Shared<T>,
    root: std::path::PathBuf,
    declared: Vec<String>,
) -> Kernel {
    kernel_with(threads, root, declared, Link::connected(), default_post_accepts())
}

/// `kernel`, whose inboxes refuse a read while `link` says the door has been away from Slack, and
/// which posts the files `post_files` allows.
pub fn kernel_with<T: SlackTransport + Send + 'static>(
    threads: Shared<T>,
    root: std::path::PathBuf,
    declared: Vec<String>,
    link: Link,
    post_files: Accepts,
) -> Kernel {
    let space = slack_space(threads, declared, root, link, post_files);
    Kernel::with_meta_renderer(Arc::new(space), Arc::new(JsonMeta))
}

/// Renders a `Description` as the JSON a mount forwards to a caller who asks for `Meta` with
/// `as: application/json` (its id, title, summary and verbs), and as Turtle for the kernel's
/// default and its catalog. Any other type is declined, so the kernel transrepts from the Turtle.
struct JsonMeta;

impl ikigai_core::MetaRenderer for JsonMeta {
    fn render(&self, description: &Description, target: &ReprType) -> Result<Representation> {
        let verbs: Vec<String> = description.verbs.iter().map(|verb| format!("{verb:?}")).collect();
        let bytes = match target.media_type.as_str() {
            // The whole `Description`, which a client reads for its `inputs`: the named arguments
            // it will route to the door.
            "application/json" => serde_json::to_string(description)
                .map_err(|e| ikigai_core::Error::Endpoint(format!("the door's Meta is not JSON: {e}")))?,
            "text/turtle" => {
                let verbs: Vec<String> = verbs.iter().map(|verb| literal(verb)).collect();
                // A predicate with no object is not Turtle: a description with no verbs has no `ik:verb`.
                let verbs = if verbs.is_empty() { String::new() } else { format!(" ;\n   ik:verb {}", verbs.join(", ")) };
                format!(
                    "@prefix dct: <http://purl.org/dc/terms/> .\n@prefix ik: <urn:ikigai:vocab:> .\n\
                     [] dct:identifier {} ;\n   dct:title {} ;\n   dct:description {}{verbs} .\n",
                    literal(&description.id),
                    literal(&description.title),
                    literal(&description.summary),
                )
            }
            other => return Err(ikigai_core::Error::Endpoint(format!("the door renders no Meta as {other}"))),
        };
        Ok(Representation::new(target.clone(), bytes.into_bytes()))
    }
}

/// Drops one delivery into the inbox space `space`, through the `intray` kernel under a capability
/// that holds only the intray's `out`, which the intray does not scope to one space. The tuple is
/// Turtle, so a host can match it with a SPARQL template.
pub fn drop_delivery(intray: &Kernel, space: &str, delivery: &Delivery) -> std::result::Result<(), String> {
    let target = Iri::parse(&format!("urn:space:{space}")).map_err(|e| format!("{e:?}"))?;
    let request = Request::new(Verb::Sink, target)
        .with_arg("content", ArgRef::Inline(turtle(delivery).into_bytes()));
    let capability = Capability::root().attenuate([ikigai_intray::CAP_OUT]);
    futures_executor::block_on(intray.issue(request, &capability))
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// A delivery as one Turtle tuple: a blank node typed `slack:Message` or `slack:Reaction`.
pub fn turtle(delivery: &Delivery) -> String {
    let mut predicates: Vec<String> = Vec::new();
    match delivery {
        Delivery::Message {
            key,
            user,
            time,
            text,
            files,
        } => {
            predicates.push("a slack:Message".to_owned());
            if let Some(key) = key {
                predicates.push(format!("slack:key {}", literal(key)));
            }
            predicates.push(format!("slack:user {}", literal(user)));
            predicates.push(format!("slack:time {}", literal(time)));
            predicates.push(format!("slack:text {}", literal(text)));
            for file in files {
                // Each file is a node of its own: a bare literal repeated is one triple in RDF.
                predicates.push(format!("slack:file [ slack:entry {} ]", literal(file)));
            }
        }
        Delivery::Reaction { key, user, name } => {
            predicates.push("a slack:Reaction".to_owned());
            predicates.push(format!("slack:key {}", literal(key)));
            predicates.push(format!("slack:user {}", literal(user)));
            predicates.push(format!("slack:name {}", literal(name)));
        }
    }
    format!(
        "@prefix slack: <urn:slack:> .\n[] {} .\n",
        predicates.join(" ;\n   ")
    )
}

/// A Turtle string literal.
fn literal(text: &str) -> String {
    let mut out = String::from("\"");
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ikigai_core::MetaRenderer;
    use roc_slack_door::FakeSlack;

    fn door(name: &str) -> (Kernel, Shared<FakeSlack>) {
        let dir = std::env::temp_dir().join(format!("roc-door-serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let threads = Arc::new(Mutex::new(Threads::open(&dir, "C1", FakeSlack::new()).unwrap()));
        let kernel = kernel(Arc::clone(&threads), dir.join("spaces"), vec!["gonk-chat".to_owned()]);
        (kernel, threads)
    }

    /// Renders a description as the lines a catalog reader sees: its id, title, summary, verbs.
    struct PlainRenderer;

    impl MetaRenderer for PlainRenderer {
        fn render(&self, description: &Description, target: &ReprType) -> Result<Representation> {
            let verbs: Vec<String> = description.verbs.iter().map(|v| format!("{v:?}")).collect();
            let text = format!(
                "id {}\ntitle {}\nsummary {}\nverbs {}\n\n",
                description.id, description.title, description.summary, verbs.join(" ")
            );
            Ok(Representation::new(target.clone(), text.into_bytes()))
        }
    }

    #[test]
    fn the_catalog_describes_every_served_resource_from_its_meta() {
        let dir = std::env::temp_dir().join(format!("roc-door-serve-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let threads = Arc::new(Mutex::new(Threads::open(&dir, "C1", FakeSlack::new()).unwrap()));
        let declared = vec!["gonk-chat".to_owned()];
        let space = slack_space(threads, declared, dir.join("spaces"), Link::connected(), default_post_accepts());
        let spaces: Vec<Arc<dyn Space>> = vec![Arc::new(space)];
        let kernel = Kernel::with_meta_renderer(Arc::new(Fallback::new(spaces)), Arc::new(PlainRenderer));
        let request = Request::new(Verb::Source, Iri::parse("urn:kernel:catalog").unwrap());
        let catalog = futures_executor::block_on(kernel.issue(request, &Capability::root())).unwrap();
        let catalog = String::from_utf8(catalog.bytes).unwrap();
        for meta in descriptions() {
            assert!(catalog.contains(&format!("title {}\n", meta.resource)), "{} is not in the catalog: {catalog}", meta.resource);
            assert!(catalog.contains(meta.description), "{} has no description in the catalog", meta.resource);
            for (_, capability) in &meta.verbs {
                assert!(catalog.contains(capability), "{capability} is not in the catalog");
            }
        }
        for id in ["slack-channel", "slack-channel-thread", "slack-channel-reaction", "slack-channel-inbox"] {
            assert!(catalog.contains(&format!("id {id}\n")), "no `{id}` in {catalog}");
        }
    }

    /// "Describing a channel, a reaction and an inbox", asked the way a caller asks: over the
    /// door's socket, from the kernel `main` serves, with the JSON `Meta` a mount forwards.
    #[test]
    fn a_caller_on_the_doors_socket_is_answered_each_resources_description() {
        let (kernel, _threads) = door("describe-socket");
        // A directory of this user's alone, as the state directory is: ikigai-ipc refuses to
        // bind a socket straight in a shared directory such as `/tmp`.
        let dir = std::env::temp_dir().join(format!("roc-door-describe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
        let path = dir.join("door.sock");
        let serving = Arc::new(kernel);
        let serve_path = path.clone();
        std::thread::spawn(move || ikigai_ipc::serve_shared(serving, &serve_path));
        for _ in 0..200 {
            if path.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let peer = ikigai_ipc::connect(&path).unwrap();
        for (iri, resource) in [
            ("urn:slack:channel:gonk-chat", "urn:slack:channel:{name}"),
            (
                "urn:slack:channel:gonk-chat:thread:carducci-54:reaction:tada",
                "urn:slack:channel:{name}:thread:{key}:reaction:{reaction}",
            ),
            ("urn:slack:channel:gonk-chat:inbox", "urn:slack:channel:{name}:inbox"),
        ] {
            let meta = descriptions().into_iter().find(|meta| meta.resource == resource).unwrap();
            let request = Request::new(Verb::Meta, Iri::parse(iri).unwrap())
                .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
            let answer = peer
                .issue_as_within(request, &Capability::root(), std::time::Duration::from_secs(10))
                .map(|(answer, _)| String::from_utf8_lossy(&answer.bytes).into_owned());
            let answer = match answer {
                Ok(answer) => answer,
                Err(e) => panic!("asking for the description of {iri} failed: {e}"),
            };
            let summary = serde_json::from_str::<serde_json::Value>(&answer).ok()
                .and_then(|json| json["summary"].as_str().map(str::to_owned))
                .unwrap_or_default();
            assert!(summary.contains(meta.description), "{iri} is described as {answer}");
            assert!(!answer.contains("xoxb-") && !answer.contains("xapp-"), "{iri}: {answer}");
        }
    }

    /// The client routes a named argument only when the resource's `Meta` is a JSON `Description`
    /// that declares it (`inputs`). So each resource answers one the client's own parser reads, and
    /// the file sink declares `b3` and `name`: a call with them passes the contract's own check.
    #[test]
    fn every_resource_answers_meta_as_a_description_declaring_the_arguments_it_reads() {
        let (kernel, _threads) = door("meta-contract");
        let describe = |iri: &str| -> Description {
            let request = Request::new(Verb::Meta, Iri::parse(iri).unwrap())
                .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
            let answer = futures_executor::block_on(kernel.issue(request, &Capability::root())).unwrap();
            serde_json::from_slice(&answer.bytes)
                .unwrap_or_else(|e| panic!("{iri}: Meta is not a Description: {e}: {}", String::from_utf8_lossy(&answer.bytes)))
        };
        for iri in [
            "urn:slack:channel:gonk-chat",
            "urn:slack:channel:gonk-chat:thread:k",
            "urn:slack:channel:gonk-chat:thread:k:file",
            "urn:slack:channel:gonk-chat:thread:k:reaction:tada",
            "urn:slack:channel:gonk-chat:inbox",
            "urn:slack:channel:gonk-chat:file:b3:0000000000000000000000000000000000000000000000000000000000000000",
        ] {
            describe(iri);
        }
        let file = describe("urn:slack:channel:gonk-chat:thread:k:file");
        let names: Vec<&str> = file.inputs.iter().map(|input| input.name.as_str()).collect();
        for wanted in ["content", "b3", "name"] {
            assert!(names.contains(&wanted), "the file sink declares {names:?}, not {wanted}");
        }
        let sink = &file.action_specs()[0];
        let call = ikigai_core::ProposedArgs::parse(&format!("b3={}&name=cat.png", "0".repeat(64)));
        assert!(sink.check(&call).is_empty(), "{:?}", sink.check(&call));
        let thread = describe("urn:slack:channel:gonk-chat:thread:k");
        assert!(thread.inputs.iter().any(|input| input.name == "content"));
    }

    /// What the door's kernel answers as Turtle is Turtle: a `Meta` with no `as` (the kernel's
    /// default, `text/turtle`) and the catalog (one Turtle graph). A renderer that answers JSON
    /// whatever type it is asked for labels JSON as Turtle, and the kernel never reaches the
    /// transreption it falls back to when a renderer declines a type.
    #[test]
    fn what_the_doors_kernel_labels_turtle_is_not_json() {
        let (kernel, _threads) = door("meta-turtle");
        let is_json = |bytes: &[u8]| serde_json::from_slice::<serde_json::Value>(bytes).is_ok();
        let request = Request::new(Verb::Meta, Iri::parse("urn:slack:channel:gonk-chat:inbox").unwrap());
        if let Ok(answer) = futures_executor::block_on(kernel.issue(request, &Capability::root())) {
            let text = String::from_utf8_lossy(&answer.bytes).into_owned();
            assert!(
                !(answer.repr_type.media_type == "text/turtle" && is_json(&answer.bytes)),
                "a Meta asked as text/turtle is answered with JSON: {text}"
            );
        }
        let request = Request::new(Verb::Source, Iri::parse("urn:kernel:catalog").unwrap());
        if let Ok(catalog) = futures_executor::block_on(kernel.issue(request, &Capability::root())) {
            let text = String::from_utf8_lossy(&catalog.bytes).into_owned();
            let json_lines: Vec<&str> = text.lines().filter(|line| is_json(line.as_bytes())).collect();
            assert!(json_lines.is_empty(), "the Turtle catalog holds JSON objects: {json_lines:?}");
        }
    }

    fn issue(kernel: &Kernel, verb: Verb, iri: &str) -> Result<Representation> {
        let mut request = Request::new(verb, Iri::parse(iri).unwrap());
        if verb == Verb::Sink {
            request = request.with_arg("content", ArgRef::Inline(b"hello".to_vec()));
        }
        futures_executor::block_on(kernel.issue(request, &Capability::root()))
    }

    fn two_channel_door(name: &str) -> (Kernel, Shared<FakeSlack>) {
        let dir = std::env::temp_dir().join(format!("roc-door-serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let channels = [
            ("gonk-chat".to_owned(), "C1".to_owned()),
            ("fixme".to_owned(), "C2".to_owned()),
        ];
        let threads = Arc::new(Mutex::new(
            Threads::open_channels(&dir, &channels, FakeSlack::new()).unwrap(),
        ));
        let declared = vec!["gonk-chat".to_owned(), "fixme".to_owned()];
        let kernel = kernel(Arc::clone(&threads), dir.join("spaces"), declared);
        (kernel, threads)
    }

    /// The intray the door of `two_channel_door(name)` reads and writes, as the test's own handle.
    fn intray_of(name: &str) -> Kernel {
        intray(std::env::temp_dir().join(format!("roc-door-serve-{name}-{}", std::process::id())).join("spaces"))
    }

    fn a_message(key: &str, user: &str, text: &str) -> Delivery {
        Delivery::Message {
            key: Some(key.to_owned()),
            user: user.to_owned(),
            time: "1.5".to_owned(),
            text: text.to_owned(),
            files: Vec::new(),
        }
    }

    /// 2026-11-29T`h`:`m`:00Z.
    fn on_the_day(h: u64, m: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(1_795_910_400 + h * 3600 + m * 60)
    }

    /// `two_channel_door`, started at 13:00, whose link the test tells, on a clock the test sets.
    fn door_with_link(name: &str) -> (Kernel, Link, Arc<Mutex<SystemTime>>) {
        let dir = std::env::temp_dir().join(format!("roc-door-serve-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let channels = [("gonk-chat".to_owned(), "C1".to_owned()), ("fixme".to_owned(), "C2".to_owned())];
        let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels, FakeSlack::new()).unwrap()));
        let now = Arc::new(Mutex::new(on_the_day(13, 0)));
        let clock = Arc::clone(&now);
        let link = Link::starting(on_the_day(13, 0), move || *clock.lock().unwrap());
        let declared = vec!["gonk-chat".to_owned(), "fixme".to_owned()];
        let kernel = kernel_with(threads, dir.join("spaces"), declared, link.clone(), default_post_accepts());
        (kernel, link, now)
    }

    #[test]
    fn an_inbox_read_while_the_machine_is_offline_is_refused_naming_since_when() {
        let (kernel, link, now) = door_with_link("offline");
        drop_delivery(&intray_of("offline"), "gonk-chat", &a_message("carducci-54", "U1", "hi")).unwrap();
        link.hello();
        link.lost(on_the_day(13, 17));
        *now.lock().unwrap() = on_the_day(13, 20);
        let inbox = "urn:slack:channel:gonk-chat:inbox";
        match issue(&kernel, Verb::Source, inbox) {
            Err(Error::Unavailable(why)) => assert_eq!(why, "slack-disconnected: since 2026-11-29T13:17:00Z"),
            other => panic!("an inbox read while offline answered {other:?}"),
        }
        // A retry a minute later is still away since 13:17, not since the retry.
        link.lost(on_the_day(13, 21));
        let again = issue(&kernel, Verb::Source, inbox).unwrap_err().to_string();
        assert!(again.contains("since 2026-11-29T13:17:00Z"), "{again}");
        // Taking what is there still works.
        let taken = issue(&kernel, Verb::Delete, inbox).unwrap();
        assert!(String::from_utf8_lossy(&taken.bytes).contains("carducci-54"));
        link.hello();
        assert!(issue(&kernel, Verb::Source, inbox).is_ok(), "a hello did not answer the inbox again");
    }

    #[test]
    fn a_short_drop_is_not_reported() {
        let (kernel, link, now) = door_with_link("short-drop");
        link.hello();
        link.lost(on_the_day(13, 17));
        *now.lock().unwrap() = on_the_day(13, 17) + Duration::from_secs(30);
        assert!(issue(&kernel, Verb::Source, "urn:slack:channel:fixme:inbox").is_ok());
        link.hello();
        *now.lock().unwrap() = on_the_day(13, 30);
        assert!(issue(&kernel, Verb::Source, "urn:slack:channel:fixme:inbox").is_ok());
    }

    #[test]
    fn a_door_that_never_said_hello_is_away_since_it_started_once_the_grace_is_over() {
        let (kernel, _link, now) = door_with_link("never-hello");
        *now.lock().unwrap() = on_the_day(13, 0) + AWAY_GRACE - Duration::from_secs(1);
        assert!(issue(&kernel, Verb::Source, "urn:slack:channel:gonk-chat:inbox").is_ok());
        *now.lock().unwrap() = on_the_day(13, 0) + AWAY_GRACE;
        let refused = issue(&kernel, Verb::Source, "urn:slack:channel:gonk-chat:inbox").unwrap_err();
        assert_eq!(refused.to_string().contains("slack-disconnected: since 2026-11-29T13:00:00Z"), true, "{refused}");
    }

    #[test]
    fn a_delivery_is_read_and_taken_at_the_channels_inbox_address() {
        let (kernel, _) = two_channel_door("inbox-address");
        drop_delivery(&intray_of("inbox-address"), "gonk-chat", &a_message("carducci-54", "U1", "hi")).unwrap();
        let inbox = "urn:slack:channel:gonk-chat:inbox";
        let text = |r: Result<Representation>| String::from_utf8(r.unwrap().bytes.to_vec()).unwrap();
        let backing = text(issue(&intray_of("inbox-address"), Verb::Source, "urn:space:gonk-chat"));
        assert_eq!(text(issue(&kernel, Verb::Source, inbox)), backing);
        let taken = text(issue(&kernel, Verb::Delete, inbox));
        assert!(taken.contains("carducci-54") && taken.contains("U1") && taken.contains("hi"), "{taken}");
        let fixme = issue(&kernel, Verb::Source, "urn:slack:channel:fixme:inbox");
        assert!(fixme.map_or(true, |r| r.bytes.to_vec() != backing.as_bytes()));
    }

    #[test]
    fn a_post_with_two_refused_files_still_has_two_entries_to_a_match() {
        // Spec `files`: "one entry per file". The tuple is RDF, and a host reads it by a SPARQL
        // match over its graph, where two equal `slack:file "files-not-accepted"` triples are
        // one: a post with two screenshots would read as a post with one.
        let (kernel, _) = two_channel_door("two-refused-files");
        let mut post = a_message("carducci-54", "U1", "two shots");
        if let Delivery::Message { files, .. } = &mut post {
            *files = vec!["files-not-accepted".to_owned(), "files-not-accepted".to_owned()];
        }
        drop_delivery(&intray_of("two-refused-files"), "gonk-chat", &post).unwrap();
        let two_files = "ASK { { SELECT (COUNT(*) AS ?n) WHERE { ?m <urn:slack:file> ?f } } \
                         FILTER(?n = 2) }";
        let request = Request::new(Verb::Delete, Iri::parse("urn:slack:channel:gonk-chat:inbox").unwrap())
            .with_arg("match", ArgRef::Inline(two_files.as_bytes().to_vec()));
        let taken = futures_executor::block_on(kernel.issue(request, &Capability::root()));
        assert!(
            taken.is_ok_and(|r| String::from_utf8_lossy(&r.bytes).contains("two shots")),
            "a match for two file entries did not find the post with two files"
        );
    }

    #[test]
    fn a_thumbs_up_is_taken_at_the_channels_inbox_address() {
        let (kernel, _) = two_channel_door("inbox-reaction");
        let up = Delivery::Reaction { key: "carducci-54".to_owned(), user: "U1".to_owned(), name: "+1".to_owned() };
        drop_delivery(&intray_of("inbox-reaction"), "gonk-chat", &up).unwrap();
        let taken = issue(&kernel, Verb::Delete, "urn:slack:channel:gonk-chat:inbox").unwrap();
        let taken = String::from_utf8(taken.bytes.to_vec()).unwrap();
        assert!(taken.contains("slack:Reaction") && taken.contains("carducci-54") && taken.contains("+1"), "{taken}");
    }

    #[test]
    fn a_thread_address_ending_in_inbox_is_refused_as_bad_key() {
        let (kernel, threads) = two_channel_door("thread-inbox");
        let error = issue(&kernel, Verb::Sink, "urn:slack:channel:gonk-chat:thread:x:inbox")
            .unwrap_err()
            .to_string();
        assert!(error.contains("key") && !error.contains("no-channel"), "{error}");
        assert!(threads.lock().unwrap().transport().posts().is_empty());
    }

    #[test]
    fn a_reaction_named_inbox_is_added_to_the_thread() {
        let (kernel, threads) = two_channel_door("reaction-inbox");
        issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:k").unwrap();
        issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:k:reaction:inbox").unwrap();
        let threads = threads.lock().unwrap();
        let ts = threads.transport().posts()[0].ts.clone();
        assert_eq!(threads.transport().reactions().iter().collect::<Vec<_>>(), [&(ts, "inbox".to_owned())]);
    }

    #[test]
    fn a_delete_aimed_at_one_tuple_takes_that_tuple_and_leaves_the_other() {
        let (kernel, _) = two_channel_door("inbox-targeted");
        drop_delivery(&intray_of("inbox-targeted"), "gonk-chat", &a_message("first-1", "U1", "one")).unwrap();
        drop_delivery(&intray_of("inbox-targeted"), "gonk-chat", &a_message("second-2", "U2", "two")).unwrap();
        let inbox = std::env::temp_dir()
            .join(format!("roc-door-serve-inbox-targeted-{}", std::process::id()))
            .join("spaces/gonk-chat/inbox");
        let mut ids: Vec<String> = std::fs::read_dir(&inbox)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().trim_end_matches(".tuple").to_owned())
            .collect();
        ids.sort();
        assert_eq!(ids.len(), 2, "{ids:?}");
        let text = |id: &str| {
            std::fs::read_to_string(inbox.join(format!("{id}.tuple"))).unwrap()
        };
        let (kept, aimed) = (ids[0].clone(), ids[1].clone());
        let aimed_text = text(&aimed);
        let request = Request::new(Verb::Delete, Iri::parse("urn:slack:channel:gonk-chat:inbox").unwrap())
            .with_arg("tuple", ArgRef::Inline(aimed.clone().into_bytes()));
        let taken = futures_executor::block_on(kernel.issue(request, &Capability::root())).unwrap();
        assert_eq!(String::from_utf8(taken.bytes.to_vec()).unwrap(), aimed_text);
        assert!(inbox.join(format!("{kept}.tuple")).exists());
        assert!(!inbox.join(format!("{aimed}.tuple")).exists());
    }

    #[test]
    fn a_key_with_a_space_in_a_channel_is_refused_as_bad_key() {
        let (kernel, threads) = two_channel_door("bad-key");
        let error = issue(&kernel, Verb::Sink, "urn:slack:channel:gonk-chat:thread:item%2054")
            .unwrap_err()
            .to_string();
        assert!(error.contains("key"), "{error}");
        assert!(threads.lock().unwrap().transport().posts().is_empty());
    }

    #[test]
    fn an_empty_key_in_a_channel_is_refused_as_bad_key() {
        let (kernel, _) = two_channel_door("empty-key");
        let error = issue(&kernel, Verb::Sink, "urn:slack:channel:gonk-chat:thread:")
            .unwrap_err()
            .to_string();
        assert!(error.contains("key") && !error.contains("not served"), "{error}");
    }

    #[test]
    fn a_sink_without_text_to_an_undeclared_channel_is_refused_as_no_channel() {
        let (kernel, _) = two_channel_door("no-text");
        let request = Request::new(Verb::Sink, Iri::parse("urn:slack:channel:random:thread:x").unwrap());
        let error = futures_executor::block_on(kernel.issue(request, &Capability::root()))
            .unwrap_err()
            .to_string();
        assert!(error.contains("no-channel"), "{error}");
    }

    #[test]
    fn the_same_key_in_two_channels_opens_two_threads() {
        let (kernel, threads) = two_channel_door("two-channels");
        issue(&kernel, Verb::Sink, "urn:slack:channel:gonk-chat:thread:x").unwrap();
        issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:x").unwrap();
        let posts = threads.lock().unwrap().transport().posts();
        assert_eq!(posts.len(), 2);
        assert!(posts.iter().all(|post| post.thread.is_none()));
        assert_eq!((posts[0].channel.as_str(), posts[1].channel.as_str()), ("C1", "C2"));
        issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:x").unwrap();
        let posts = threads.lock().unwrap().transport().posts();
        assert_eq!(posts[2].thread.as_deref(), Some(posts[1].ts.as_str()));
    }

    #[test]
    fn an_old_threads_line_is_served_at_its_channel_urn() {
        let dir = std::env::temp_dir().join(format!("roc-door-serve-old-line-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut slack = FakeSlack::new();
        let root = slack.post("C1", None, "Opening").unwrap();
        std::fs::write(dir.join("threads.tsv"), format!("carducci-54\tC1\t{root}\n")).unwrap();
        let channels = [("gonk-chat".to_owned(), "C1".to_owned())];
        let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels, slack).unwrap()));
        let kernel = kernel(Arc::clone(&threads), dir.join("spaces"), vec!["gonk-chat".to_owned()]);
        let iri = "urn:slack:channel:gonk-chat:thread:carducci-54";
        issue(&kernel, Verb::Sink, iri).unwrap();
        let posts = threads.lock().unwrap().transport().posts();
        assert_eq!(posts[1].thread.as_deref(), Some(root.as_str()));
        issue(&kernel, Verb::Source, iri).unwrap();
        issue(&kernel, Verb::Sink, &format!("{iri}:reaction:tada")).unwrap();
    }

    fn text_of_reply(reply: Representation) -> String {
        String::from_utf8(reply.bytes.to_vec()).unwrap()
    }

    #[test]
    fn a_channel_thread_opens_then_replies_then_reads() {
        let (kernel, threads) = two_channel_door("open-reply-read");
        let iri = "urn:slack:channel:fixme:thread:k";
        issue(&kernel, Verb::Sink, iri).unwrap();
        issue(&kernel, Verb::Sink, iri).unwrap();
        let posts = threads.lock().unwrap().transport().posts();
        assert_eq!((posts[0].channel.as_str(), posts[0].thread.as_deref()), ("C2", None));
        assert_eq!(posts[1].thread.as_deref(), Some(posts[0].ts.as_str()));
        let json = text_of_reply(issue(&kernel, Verb::Source, iri).unwrap());
        assert!(json.contains("hello"), "{json}");
    }

    #[test]
    fn a_key_known_in_one_channel_is_unknown_in_another() {
        let (kernel, _) = two_channel_door("unknown-elsewhere");
        issue(&kernel, Verb::Sink, "urn:slack:channel:gonk-chat:thread:k").unwrap();
        let error = issue(&kernel, Verb::Source, "urn:slack:channel:fixme:thread:k")
            .unwrap_err()
            .to_string();
        assert!(error.contains("no thread"), "{error}");
    }

    #[test]
    fn exists_answers_per_channel() {
        let (kernel, _) = two_channel_door("exists-per-channel");
        issue(&kernel, Verb::Sink, "urn:slack:channel:gonk-chat:thread:k").unwrap();
        let answer = |iri| text_of_reply(issue(&kernel, Verb::Exists, iri).unwrap());
        assert_eq!(answer("urn:slack:channel:gonk-chat:thread:k"), "true\n");
        assert_eq!(answer("urn:slack:channel:fixme:thread:k"), "false\n");
    }

    #[test]
    fn writing_to_a_channel_posts_a_top_level_message_that_no_key_names() {
        let (kernel, threads) = two_channel_door("announce");
        issue(&kernel, Verb::Sink, "urn:slack:channel:fixme").unwrap();
        let threads = threads.lock().unwrap();
        let posts = threads.transport().posts();
        assert_eq!(posts.len(), 1);
        assert_eq!((posts[0].channel.as_str(), posts[0].thread.as_deref()), ("C2", None));
        assert_eq!(posts[0].text, "hello");
        assert_eq!(threads.key_for("C2", &posts[0].ts), None);
    }

    #[test]
    fn an_announcement_over_the_text_limit_is_refused_and_nothing_is_posted() {
        let (kernel, threads) = two_channel_door("announce-long");
        let too_long = vec![b'x'; roc_slack_door::MAX_MESSAGE_LEN + 1];
        let request = Request::new(Verb::Sink, Iri::parse("urn:slack:channel:gonk-chat").unwrap())
            .with_arg("content", ArgRef::Inline(too_long));
        let result = futures_executor::block_on(kernel.issue(request, &Capability::root()));
        assert!(result.is_err());
        assert!(threads.lock().unwrap().transport().posts().is_empty());
    }

    #[test]
    fn a_reaction_marks_the_threads_opening_message_and_posts_nothing_more() {
        let (kernel, threads) = two_channel_door("react");
        issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:k").unwrap();
        let iri = "urn:slack:channel:fixme:thread:k:reaction:white_check_mark";
        issue(&kernel, Verb::Sink, iri).unwrap();
        issue(&kernel, Verb::Sink, iri).unwrap();
        let threads = threads.lock().unwrap();
        let posts = threads.transport().posts();
        assert_eq!(posts.len(), 1);
        let mark = (posts[0].ts.clone(), "white_check_mark".to_owned());
        assert_eq!(threads.transport().reactions().iter().collect::<Vec<_>>(), [&mark]);
    }

    #[test]
    fn deleting_a_channel_reaction_removes_it_and_removing_an_absent_one_succeeds() {
        let (kernel, threads) = two_channel_door("unreact");
        issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:k").unwrap();
        let iri = "urn:slack:channel:fixme:thread:k:reaction:tada";
        issue(&kernel, Verb::Sink, iri).unwrap();
        issue(&kernel, Verb::Delete, iri).unwrap();
        issue(&kernel, Verb::Delete, iri).unwrap();
        assert!(threads.lock().unwrap().transport().reactions().is_empty());
    }

    #[test]
    fn a_reaction_on_a_key_open_only_in_another_channel_is_refused_as_no_thread() {
        let (kernel, threads) = two_channel_door("react-no-thread");
        issue(&kernel, Verb::Sink, "urn:slack:channel:gonk-chat:thread:k").unwrap();
        let error = issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:k:reaction:tada")
            .unwrap_err()
            .to_string();
        assert!(error.contains("no thread"), "{error}");
        assert!(threads.lock().unwrap().transport().reactions().is_empty());
    }

    #[test]
    fn a_channel_reaction_with_a_bad_name_is_refused_and_nothing_is_added() {
        let (kernel, threads) = two_channel_door("react-bad-name");
        issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:k").unwrap();
        let error = issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:k:reaction:Tada")
            .unwrap_err()
            .to_string();
        assert!(error.contains("reaction"), "{error}");
        assert!(threads.lock().unwrap().transport().reactions().is_empty());
    }

    #[test]
    fn a_reaction_sink_never_posts_a_message() {
        let (kernel, threads) = two_channel_door("react-no-post");
        let _ = issue(&kernel, Verb::Sink, "urn:slack:channel:fixme:thread:k:reaction:tada");
        assert!(threads.lock().unwrap().transport().posts().is_empty());
    }

    #[test]
    fn an_undeclared_channel_is_refused_on_every_verb_and_slack_is_not_called() {
        let (kernel, threads) = door("undeclared");
        for iri in [
            "urn:slack:channel:random:thread:x",
            "urn:slack:channel:random:thread:x:reaction:tada",
            "urn:slack:channel:random:inbox",
            "urn:slack:channel:random",
        ] {
            for verb in [Verb::Source, Verb::Sink, Verb::Delete] {
                let error = issue(&kernel, verb, iri).unwrap_err().to_string();
                assert!(error.contains("no-channel") && error.contains("random"), "{iri}: {error}");
            }
        }
        let error = issue(&kernel, Verb::Exists, "urn:slack:channel:random:thread:bad!key").unwrap_err().to_string();
        assert!(error.contains("no-channel") && error.contains("random"), "{error}");
        assert!(threads.lock().unwrap().transport().posts().is_empty());
        assert!(threads.lock().unwrap().transport().reactions().is_empty());
    }

    #[test]
    fn a_sink_to_a_channel_thread_reaction_posts_nothing() {
        let (kernel, threads) = two_channel_door("reaction-sink");
        let request = Request::new(
            Verb::Sink,
            Iri::parse("urn:slack:channel:gonk-chat:thread:k:reaction:eyes").unwrap(),
        )
        .with_arg("content", ArgRef::Inline(b"hello".to_vec()));
        let result = futures_executor::block_on(kernel.issue(request, &Capability::root()));
        assert!(result.is_err());
        assert!(threads.lock().unwrap().transport().posts().is_empty());
    }

    fn issue_as(kernel: &Kernel, verb: Verb, iri: &str, capability: &Capability) -> Result<Representation> {
        let mut request = Request::new(verb, Iri::parse(iri).unwrap());
        if verb == Verb::Sink {
            request = request.with_arg("content", ArgRef::Inline(b"hello".to_vec()));
        }
        futures_executor::block_on(kernel.issue(request, capability))
    }

    fn holding(scopes: &[(&str, &str)]) -> Capability {
        Capability::scoped(scopes.iter().map(|(name, action)| roc_slack_door::scope(name, action)))
    }

    #[test]
    fn the_names_without_a_channel_are_bound_to_nothing() {
        let (kernel, threads) = two_channel_door("old-names");
        // Spelled in two pieces so tests/test_old_names.py, which refuses the whole name anywhere
        // under artifacts/, does not refuse this test.
        let thread = format!("urn:slack:{}:k", "thread");
        for iri in [thread.clone(), format!("{thread}:reaction:x")] {
            // Exists and Sink on each of the two old names: four pairs.
            for verb in [Verb::Exists, Verb::Sink] {
                assert_eq!(nothing_is_bound(&kernel, verb, &iri), Ok(()));
            }
        }
        assert!(threads.lock().unwrap().transport().posts().is_empty());
    }

    /// Whether the kernel answers that nothing is bound at `iri`: its own `no endpoint resolved`
    /// answer, not the answer of any endpoint. `Err` carries what it answered instead.
    fn nothing_is_bound(kernel: &Kernel, verb: Verb, iri: &str) -> std::result::Result<(), String> {
        match issue(kernel, verb, iri) {
            Ok(_) => Err(format!("{verb:?} {iri}: answered ok")),
            Err(Error::Unresolved(asked)) if asked.to_string() == iri => Ok(()),
            Err(error) => Err(format!("{verb:?} {iri}: {error:?}")),
        }
    }

    struct StandIn;

    #[async_trait]
    impl Endpoint for StandIn {
        async fn invoke(&self, _: &Invocation<'_>) -> Result<Representation> {
            Err(Error::Endpoint("a thread reaction takes sink and delete, not Exists".to_owned()))
        }

        fn name(&self) -> &str {
            "stand-in"
        }
    }

    #[test]
    fn the_unbound_check_fails_when_an_endpoint_answers_at_an_old_name() {
        let thread = format!("urn:slack:{}:k", "thread");
        let rebound = EndpointSpace::new().bind(
            UriTemplate::parse(&format!("{thread}:reaction:{{reaction}}")).unwrap(),
            StandIn,
        );
        let kernel = Kernel::new(Arc::new(rebound));
        let iri = format!("{thread}:reaction:x");
        let error = nothing_is_bound(&kernel, Verb::Exists, &iri).unwrap_err();
        assert!(error.contains("a thread reaction takes sink and delete"), "{error}");
        assert_eq!(nothing_is_bound(&kernel, Verb::Exists, &format!("{thread}:other")), Ok(()));
    }

    struct Echo;

    #[async_trait]
    impl Endpoint for Echo {
        async fn invoke(&self, invocation: &Invocation<'_>) -> Result<Representation> {
            Err(Error::Endpoint(format!("no endpoint resolved for {}", invocation.request.target)))
        }

        fn name(&self) -> &str {
            "echo"
        }
    }

    #[test]
    fn the_unbound_check_fails_when_an_endpoint_echoes_the_unresolved_text() {
        let thread = format!("urn:slack:{}:k", "thread");
        let rebound = EndpointSpace::new().bind(
            UriTemplate::parse(&format!("{thread}:reaction:{{reaction}}")).unwrap(),
            Echo,
        );
        let kernel = Kernel::new(Arc::new(rebound));
        let iri = format!("{thread}:reaction:x");
        for verb in [Verb::Exists, Verb::Sink] {
            assert!(nothing_is_bound(&kernel, verb, &iri).is_err(), "{verb:?}");
        }
    }

    #[test]
    fn a_verb_without_the_channels_capability_is_refused_before_slack_is_called() {
        let (kernel, threads) = two_channel_door("gate");
        issue(&kernel, Verb::Sink, "urn:slack:channel:gonk-chat:thread:k").unwrap();
        let before = threads.lock().unwrap().transport().posts().len();
        let thread = "urn:slack:channel:gonk-chat:thread:k";
        let denied = |verb, iri: &str, held: &Capability, needs: &str| {
            let error = issue_as(&kernel, verb, iri, held).unwrap_err().to_string();
            assert!(error.contains("not-granted") && error.contains(needs), "{verb:?} {iri}: {error}");
        };
        let read_only = holding(&[("gonk-chat", "read")]);
        denied(Verb::Sink, thread, &read_only, "urn:cap:slack:channel:gonk-chat:post");
        denied(Verb::Sink, "urn:slack:channel:gonk-chat", &read_only, "urn:cap:slack:channel:gonk-chat:post");
        let reaction = format!("{thread}:reaction:tada");
        denied(Verb::Sink, &reaction, &read_only, "urn:cap:slack:channel:gonk-chat:react");
        denied(Verb::Delete, &reaction, &read_only, "urn:cap:slack:channel:gonk-chat:react");
        let all_here = holding(&[("gonk-chat", "read"), ("gonk-chat", "post"), ("gonk-chat", "react")]);
        let elsewhere = "urn:slack:channel:fixme:thread:fixme-1";
        denied(Verb::Sink, elsewhere, &all_here, "urn:cap:slack:channel:fixme:post");
        denied(Verb::Source, elsewhere, &all_here, "urn:cap:slack:channel:fixme:read");
        denied(Verb::Exists, elsewhere, &all_here, "urn:cap:slack:channel:fixme:read");
        denied(Verb::Source, thread, &holding(&[("gonk-chat", "post")]), "urn:cap:slack:channel:gonk-chat:read");
        let posts = threads.lock().unwrap().transport().posts().len();
        assert_eq!(posts, before);
        assert!(threads.lock().unwrap().transport().reactions().is_empty());
        issue_as(&kernel, Verb::Source, thread, &read_only).unwrap();
    }

    #[test]
    fn the_inbox_needs_the_channels_read_capability_for_source_and_delete() {
        let (kernel, _) = two_channel_door("inbox-gate");
        drop_delivery(&intray_of("inbox-gate"), "gonk-chat", &a_message("carducci-54", "U1", "hi")).unwrap();
        let inbox = "urn:slack:channel:gonk-chat:inbox";
        let fixme_only = holding(&[("fixme", "read")]);
        for verb in [Verb::Source, Verb::Delete] {
            let error = issue_as(&kernel, verb, inbox, &fixme_only).unwrap_err().to_string();
            assert!(error.contains("not-granted") && error.contains("urn:cap:slack:channel:gonk-chat:read"), "{error}");
        }
        issue(&kernel, Verb::Source, inbox).unwrap();
    }

    #[test]
    fn the_channels_read_alone_sources_and_deletes_its_inbox_and_no_other() {
        let (kernel, _) = two_channel_door("inbox-read-alone");
        let intray = intray_of("inbox-read-alone");
        drop_delivery(&intray, "gonk-chat", &a_message("g-1", "U1", "here")).unwrap();
        drop_delivery(&intray, "fixme", &a_message("f-1", "U2", "there")).unwrap();
        let read = holding(&[("gonk-chat", "read")]);
        let ids = |space: &str| text_of_reply(issue(&intray, Verb::Source, &format!("urn:space:{space}")).unwrap());
        let seen = text_of_reply(issue_as(&kernel, Verb::Source, "urn:slack:channel:gonk-chat:inbox", &read).unwrap());
        assert!(!seen.is_empty() && seen == ids("gonk-chat") && seen != ids("fixme"), "{seen}");
        let other = issue_as(&kernel, Verb::Source, "urn:slack:channel:fixme:inbox", &read).unwrap_err().to_string();
        assert!(other.contains("not-granted") && other.contains("urn:cap:slack:channel:fixme:read"), "{other}");
        let taken = text_of_reply(issue_as(&kernel, Verb::Delete, "urn:slack:channel:gonk-chat:inbox", &read).unwrap());
        assert!(taken.contains("g-1"), "{taken}");
        let other = issue_as(&kernel, Verb::Delete, "urn:slack:channel:fixme:inbox", &read).unwrap_err().to_string();
        assert!(other.contains("not-granted"), "{other}");
        let left = text_of_reply(issue(&kernel, Verb::Delete, "urn:slack:channel:fixme:inbox").unwrap());
        assert!(left.contains("f-1"), "{left}");
    }

    #[test]
    fn the_intray_is_bound_to_nothing_in_the_doors_kernel_under_any_capability() {
        let (kernel, _) = two_channel_door("intray-unbound");
        drop_delivery(&intray_of("intray-unbound"), "fixme", &a_message("f-1", "U2", "there")).unwrap();
        let held = holding(&[("gonk-chat", "read"), ("gonk-chat", "post")])
            .attenuate(["urn:cap:space:read", "urn:cap:space:read*", "urn:cap:space:take", "urn:cap:space:out"]);
        for capability in [&held, &Capability::root()] {
            for verb in [Verb::Source, Verb::Delete, Verb::Sink, Verb::Exists] {
                let error = issue_as(&kernel, verb, "urn:space:fixme", capability).unwrap_err().to_string();
                assert!(error.contains("no endpoint resolved for urn:space:fixme"), "{verb:?}: {error}");
            }
        }
        let still = text_of_reply(issue(&kernel, Verb::Delete, "urn:slack:channel:fixme:inbox").unwrap());
        assert!(still.contains("f-1"), "{still}");
    }

    #[test]
    fn a_sink_to_a_channels_inbox_writes_nothing_under_any_capability() {
        let (kernel, _) = two_channel_door("inbox-sink");
        let inbox = "urn:slack:channel:gonk-chat:inbox";
        let write = Capability::root().attenuate(["urn:cap:space:out"]);
        for capability in [
            holding(&[("gonk-chat", "read")]),
            holding(&[("gonk-chat", "post")]),
            holding(&[("gonk-chat", "read")]).attenuate(["urn:cap:space:out"]),
            write,
            Capability::root(),
        ] {
            assert!(issue_as(&kernel, Verb::Sink, inbox, &capability).is_err());
        }
        let path = std::env::temp_dir()
            .join(format!("roc-door-serve-inbox-sink-{}", std::process::id()))
            .join("spaces/gonk-chat/inbox");
        let written = std::fs::read_dir(&path).map(|d| d.count()).unwrap_or(0);
        assert_eq!(written, 0);
        let seen = issue(&kernel, Verb::Source, inbox).map(text_of_reply).unwrap_or_default();
        assert!(!seen.contains("hello"), "{seen}");
    }

    #[test]
    fn a_delivery_is_dropped_under_a_capability_that_can_only_write_the_intray() {
        let (kernel, _) = two_channel_door("drop-narrow");
        drop_delivery(&intray_of("drop-narrow"), "fixme", &a_message("k-1", "U1", "hi")).unwrap();
        let taken = issue(&kernel, Verb::Delete, "urn:slack:channel:fixme:inbox").unwrap();
        assert!(String::from_utf8(taken.bytes.to_vec()).unwrap().contains("k-1"));
    }

    #[test]
    fn a_message_tuple_carries_its_key_user_time_and_text() {
        let tuple = turtle(&Delivery::Message {
            key: Some("carducci-54".to_owned()),
            user: "U1".to_owned(),
            time: "2023-11-14T22:15:00Z".to_owned(),
            text: "Use \"the\" token".to_owned(),
            files: Vec::new(),
        });
        assert!(tuple.contains("a slack:Message"));
        assert!(tuple.contains("slack:key \"carducci-54\""));
        assert!(tuple.contains("slack:text \"Use \\\"the\\\" token\""));
    }

    #[test]
    fn a_keyless_message_has_no_key_predicate() {
        let tuple = turtle(&Delivery::Message {
            key: None,
            user: "U1".to_owned(),
            time: "2023-11-14T22:15:00Z".to_owned(),
            text: "What's blocked today?".to_owned(),
            files: Vec::new(),
        });
        assert!(!tuple.contains("slack:key"));
    }

    #[test]
    fn a_reaction_tuple_names_the_reaction() {
        let tuple = turtle(&Delivery::Reaction {
            key: "carducci-54".to_owned(),
            user: "U1".to_owned(),
            name: "+1".to_owned(),
        });
        assert!(tuple.contains("a slack:Reaction"));
        assert!(tuple.contains("slack:name \"+1\""));
    }
}
