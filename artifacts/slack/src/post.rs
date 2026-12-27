//! Posting a file into a thread, `urn:slack:channel:{name}:thread:{key}:file`.
//!
//! The bytes are checked first, then kept by their content and named in the channel's index as a
//! received file is, so the answer's address reads back the same way. Only then are they
//! uploaded, and the post recorded by thread and content, so the same bytes in the same thread
//! post once. The outgoing types and limit are the host's, for every channel, and independent of
//! what a channel accepts from people. The type is sniffed from the bytes alone; a name never
//! decides it.

use ikigai_core::{Capability, ContentId};

use crate::threads::from_transport;
use crate::{
    check_key, read_file, require, sniff_post, Accepts, FileEntry, FileError, Files, Objects, Posted, Refusal,
    SlackTransport, ThreadError, Threads, TransportError, FILE_POST, POSTABLE,
};

/// The most bytes an outgoing file may have unless the host says otherwise: 10 MB.
pub const DEFAULT_POST_MAX_BYTES: u64 = 10_485_760;

/// The outgoing files unless the host says otherwise: images, PDF and MP4, up to 10 MB.
pub fn default_post_accepts() -> Accepts {
    Accepts { types: POSTABLE.map(str::to_owned).to_vec(), max_bytes: DEFAULT_POST_MAX_BYTES }
}

/// The extension of a name the door makes for a file of this sniffed type.
fn extension(content_type: &str) -> &'static str {
    match content_type {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "application/pdf" => "pdf",
        "video/mp4" => "mp4",
        _ => "bin",
    }
}

/// The name Slack shows for a file posted with none: the first eight hex digits of its hash and
/// the extension of its type, `d4cdbfb9.png`.
pub fn default_name(id: &ContentId, content_type: &str) -> String {
    let hex = id.to_string();
    format!("{}.{}", &hex["b3:".len().."b3:".len() + 8], extension(content_type))
}

/// Checks the name Slack is to show for a posted file, and returns it unchanged when it holds no
/// `/`, `\`, control character or Unicode `Bidi_Control` (which reorders what Slack shows, so
/// `invoice\u{202E}lmth.pdf` reads `invoicefdp.html`): a name is for display and never a path.
pub fn check_name(name: &str) -> Result<&str, Refusal> {
    let bidi = |c| matches!(c, '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}');
    if name.chars().any(|c| matches!(c, '/' | '\\') || c.is_control() || bidi(c)) {
        Err(Refusal::BadName)
    } else {
        Ok(name)
    }
}

/// The name Slack is given for a file of the sniffed `content_type`: `name` when it ends in that
/// type's extension, in any case, otherwise `name` with it added, since Slack takes a file's type
/// from its filename: `invoice.html` holding a PDF is posted as `invoice.html.pdf`.
pub fn shown_name(name: &str, content_type: &str) -> String {
    let (ext, given) = (extension(content_type), name.rsplit_once('.').map_or("", |(_, e)| e));
    if given.eq_ignore_ascii_case(ext) || (ext == "jpg" && given.eq_ignore_ascii_case("jpeg")) {
        return name.to_owned();
    }
    format!("{name}.{ext}")
}

/// Where the bytes of a posted file come from: the caller, or the files the channel holds. Never
/// a path: the door reads nothing outside its own store for a post.
#[derive(Debug, Clone, Copy)]
pub enum Source<'a> {
    Bytes(&'a [u8]),
    Held(&'a ContentId),
}

/// What posting a file needs beside the threads: the object store and the index it keeps the
/// bytes in, the record of what was posted, and the host's outgoing types and limit.
#[derive(Debug)]
pub struct Outbox {
    pub objects: Objects,
    pub files: Files,
    pub posted: Posted,
    pub accepts: Accepts,
}

impl Outbox {
    /// Posts the file `source` names into the thread `key` names in the declared channel
    /// `channel`, for a caller holding `capability`, at `now` (Unix seconds), and answers the
    /// file's address, `urn:slack:channel:{channel}:file:b3:{hex}`. A key with no thread opens one
    /// with the file. Bytes this thread already posted are not posted again. A held file the
    /// channel doesn't name is `no-file`. Slack shows `name`, or one made from the hash and type.
    #[allow(clippy::too_many_arguments)]
    pub fn post<T: SlackTransport>(
        &mut self,
        threads: &mut Threads<T>,
        capability: &Capability,
        channel: &str,
        key: &str,
        source: Source<'_>,
        name: Option<&str>,
        now: u64,
    ) -> Result<String, ThreadError> {
        let channel_id = threads.id_of(channel)?;
        require(capability, channel, FILE_POST).map_err(ThreadError::Refused)?;
        check_key(key).map_err(ThreadError::Refused)?;
        let name = name.filter(|n| !n.is_empty()).map(check_name).transpose().map_err(ThreadError::Refused)?;
        let held;
        let bytes = match source {
            Source::Bytes(bytes) => bytes,
            Source::Held(id) => {
                held = match read_file(&self.files, &self.objects, channel, id) {
                    Ok((_, bytes)) => bytes,
                    Err(FileError::Refused(refusal)) => return Err(ThreadError::Refused(refusal)),
                    Err(FileError::State(e)) => return Err(ThreadError::State(e)),
                };
                held.as_slice()
            }
        };
        let content_type = check_post(bytes, &self.accepts).map_err(ThreadError::Refused)?;
        let id = self.keep(channel, bytes, content_type).map_err(ThreadError::State)?;
        let address = format!("urn:slack:channel:{channel}:file:{id}");
        if self.posted.contains(channel, key, &id) {
            return Ok(address);
        }
        let name = name.map_or_else(|| default_name(&id, content_type), |n| shown_name(n, content_type));
        let root = threads.root_of(&channel_id, key);
        let (file, ts) = upload(threads.transport_mut(), &channel_id, root.as_deref(), &name, bytes)
            .map_err(from_transport)?;
        // The file is in Slack now: what follows only records it, and a failure is logged rather
        // than answered, so a retry doesn't post it again.
        if root.is_none() {
            match ts {
                Some(ts) if crate::is_slack_ts(&ts) => {
                    if let Err(e) = threads.adopt(&channel_id, key, &ts) {
                        eprintln!("roc-slack-door: the thread {key} in {channel} was not recorded: {e}");
                    }
                }
                other => eprintln!(
                    "roc-slack-door: Slack did not say which message opened {key} in {channel} ({other:?}); \
                     the key keeps no thread"
                ),
            }
        }
        let slack_id: String = file.chars().filter(char::is_ascii_alphanumeric).collect();
        if let Err(e) = self.files.alias(channel, &id, &slack_id) {
            eprintln!("roc-slack-door: the file {id} in {channel} was not named by Slack's id: {e}");
        }
        if let Err(e) = self.posted.record(channel, key, &id, &file, now) {
            eprintln!("roc-slack-door: the post of {id} in {key} in {channel} was not recorded: {e}");
        }
        Ok(address)
    }

    /// Keeps `bytes` and names them in `channel`'s index unless it already names them, as intake
    /// does: bytes this call stored that no index then names are removed again.
    fn keep(&self, channel: &str, bytes: &[u8], content_type: &str) -> std::io::Result<ContentId> {
        let named = self.files.get(channel, &ContentId::of(bytes))?.is_some();
        let stored_before = self.objects.path(&ContentId::of(bytes)).is_file();
        let id = self.objects.put(bytes)?;
        if named {
            return Ok(id);
        }
        let entry = FileEntry { id: id.clone(), content_type: content_type.to_owned(), name: default_name(&id, content_type) };
        self.files.add(channel, entry).inspect_err(|_| {
            if !stored_before {
                let _ = self.objects.remove(&id);
            }
        })?;
        Ok(id)
    }
}

/// Slack's external upload of `bytes`, shown as `name`, into the channel with Slack id `channel`:
/// a reply in `thread` when one is given, a new message otherwise. Returns Slack's id for the file
/// and the timestamp of the message that carries it, when Slack told it. A step that fails stops
/// the upload there and is answered as Slack answered it.
pub fn upload<T: SlackTransport>(
    transport: &mut T,
    channel: &str,
    thread: Option<&str>,
    name: &str,
    bytes: &[u8],
) -> Result<(String, Option<String>), TransportError> {
    let (url, file) = transport.upload_url(name, bytes.len() as u64)?;
    transport.upload_bytes(&url, bytes)?;
    let ts = transport.complete_upload(&file, name, channel, thread)?;
    Ok((file, ts))
}

/// The media type of an outgoing file, sniffed from `bytes`, once it is one `accepts` lists and
/// within its limit; otherwise `file-too-large` or `file-type-refused`.
pub fn check_post(bytes: &[u8], accepts: &Accepts) -> Result<&'static str, Refusal> {
    if bytes.len() as u64 > accepts.max_bytes {
        return Err(Refusal::FileTooLarge);
    }
    sniff_post(bytes)
        .filter(|t| accepts.types.iter().any(|a| a == t))
        .ok_or(Refusal::FileTypeRefused)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FakeSlack, UploadStep};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    fn defaults() -> Accepts {
        default_post_accepts()
    }

    #[test]
    fn an_image_or_a_pdf_within_the_limit_is_posted_as_its_sniffed_type() {
        assert_eq!(check_post(PNG, &defaults()), Ok("image/png"));
        assert_eq!(check_post(b"%PDF-1.7\n", &defaults()), Ok("application/pdf"));
    }

    #[test]
    fn an_executable_is_refused_whatever_it_is_called() {
        assert_eq!(check_post(b"\x7fELF\x02\x01\x01\0", &defaults()), Err(Refusal::FileTypeRefused));
        assert_eq!(Refusal::FileTypeRefused.code(), "file-type-refused");
    }

    #[test]
    fn one_byte_over_the_limit_is_too_large() {
        let accepts = Accepts { max_bytes: PNG.len() as u64, ..defaults() };
        assert_eq!(check_post(PNG, &accepts), Ok("image/png"));
        let mut over = PNG.to_vec();
        over.push(0);
        assert_eq!(check_post(&over, &accepts), Err(Refusal::FileTooLarge));
        assert_eq!(Refusal::FileTooLarge.code(), "file-too-large");
    }

    #[test]
    fn an_upload_asks_for_a_url_sends_the_bytes_then_completes_it_in_the_thread() {
        let mut slack = FakeSlack::new();
        let root = slack.post("C2", None, "Opening").unwrap();
        let (file, ts) = upload(&mut slack, "C2", Some(&root), "mockup.png", PNG).unwrap();
        assert_eq!(
            slack.upload_calls(),
            [
                format!("files.getUploadURLExternal mockup.png {}", PNG.len()),
                format!("POST https://files.slack.com/upload/v1/{file}"),
                format!("files.completeUploadExternal {file}"),
            ]
        );
        let up = &slack.uploads()[0];
        assert_eq!((up.channel.as_str(), up.thread.as_deref(), up.title.as_str()), ("C2", Some(root.as_str()), "mockup.png"));
        assert_eq!((up.bytes.as_slice(), Some(up.ts.clone())), (PNG, ts));
        let thread = slack.replies("C2", &root, None).unwrap();
        assert_eq!(thread[1].files[0].id, file, "the file is a reply in the thread");
    }

    #[test]
    fn an_upload_with_no_thread_is_a_new_message() {
        let mut slack = FakeSlack::new();
        let (_, ts) = upload(&mut slack, "C1", None, "a.png", PNG).unwrap();
        assert_eq!(slack.uploads()[0].thread, None);
        assert!(ts.is_some_and(|ts| crate::is_slack_ts(&ts)));
    }

    #[test]
    fn a_failed_step_stops_the_upload_and_shares_nothing() {
        for (step, calls) in [(UploadStep::Url, 1), (UploadStep::Bytes, 2), (UploadStep::Complete, 3)] {
            let mut slack = FakeSlack::new();
            let busy = TransportError::RateLimited { retry_after_secs: 3 };
            slack.fail_upload_step(step, busy.clone());
            assert_eq!(upload(&mut slack, "C1", None, "a.png", PNG), Err(busy), "{step:?}");
            assert_eq!(slack.upload_calls().len(), calls, "{step:?}: nothing is sent after the failed step");
            assert!(slack.uploads().is_empty(), "{step:?}");
        }
    }

    #[test]
    fn a_name_keeps_the_sniffed_types_extension_or_gains_it() {
        assert_eq!(shown_name("mockup.png", "image/png"), "mockup.png");
        assert_eq!(shown_name("Photo.JPEG", "image/jpeg"), "Photo.JPEG");
        assert_eq!(shown_name("invoice.html", "application/pdf"), "invoice.html.pdf");
        assert_eq!(shown_name("mockup", "image/webp"), "mockup.webp");
        assert_eq!(shown_name("demo.MP4", "video/mp4"), "demo.MP4");
        assert_eq!(shown_name("demo.mov", "video/mp4"), "demo.mov.mp4");
    }

    #[test]
    fn a_video_with_no_name_is_named_from_its_hash_as_mp4() {
        let id = ContentId::of(b"\0\0\0\x20ftypisom");
        let hex = id.to_string();
        assert_eq!(default_name(&id, "video/mp4"), format!("{}.mp4", &hex[3..11]));
        assert_eq!(check_post(b"\0\0\0\x20ftypisom\0\0\x02\0", &defaults()), Ok("video/mp4"));
    }

    #[test]
    fn a_bidirectional_control_is_bad_name() {
        for c in ['\u{061C}', '\u{200E}', '\u{202A}', '\u{202E}', '\u{2069}'] {
            assert_eq!(check_name(&format!("a{c}b.png")), Err(Refusal::BadName), "{c:?}");
        }
        assert_eq!(check_name("mockup v2.png"), Ok("mockup v2.png"));
    }

    #[test]
    fn a_type_the_host_left_out_is_refused() {
        let accepts = Accepts { types: vec!["application/pdf".to_owned()], ..defaults() };
        assert_eq!(check_post(PNG, &accepts), Err(Refusal::FileTypeRefused));
    }
}
