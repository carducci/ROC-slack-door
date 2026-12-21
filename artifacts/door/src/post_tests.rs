//! Posting a file into a thread through the door's kernel: `urn:slack:channel:{name}:thread:{key}:file`.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ikigai_core::{ArgRef, Capability, ContentId, Error, Iri, Kernel, Representation, Request, Result, Verb};
use roc_slack_door::{scope, FakeSlack, FileEntry, Files, Objects, Threads, TransportError, UploadStep};

use crate::serve::{kernel, Shared};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRmockup";
const PDF: &[u8] = b"%PDF-1.7\n%report\n";
/// The start of an H.264 MP4 as ffmpeg writes it: an `ftyp` box with the major brand `isom`.
const MP4: &[u8] = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41\0\0\0\x08free";

/// A door over `gonk-chat` (C1) and `fixme` (C2), with its state directory.
fn door(name: &str) -> (Kernel, Shared<FakeSlack>, PathBuf) {
    let dir = std::env::temp_dir().join(format!("roc-door-post-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels(), FakeSlack::new()).unwrap()));
    (door_over(&dir, Arc::clone(&threads)), threads, dir)
}

fn channels() -> [(String, String); 2] {
    [("gonk-chat".to_owned(), "C1".to_owned()), ("fixme".to_owned(), "C2".to_owned())]
}

fn door_over(dir: &std::path::Path, threads: Shared<FakeSlack>) -> Kernel {
    kernel(threads, dir.join("spaces"), vec!["gonk-chat".to_owned(), "fixme".to_owned()])
}

fn holding(scopes: &[(&str, &str)]) -> Capability {
    Capability::scoped(scopes.iter().map(|(n, a)| scope(n, a)))
}

/// A sink to `iri` carrying `bytes` (none when empty) and the arguments `args`.
fn sink(kernel: &Kernel, iri: &str, bytes: &[u8], args: &[(&str, &str)], held: &Capability) -> Result<Representation> {
    let mut request = Request::new(Verb::Sink, Iri::parse(iri).unwrap());
    if !bytes.is_empty() {
        request = request.with_arg("content", ArgRef::Inline(bytes.to_vec()));
    }
    for (name, value) in args {
        request = request.with_arg(*name, ArgRef::Inline(value.as_bytes().to_vec()));
    }
    futures_executor::block_on(kernel.issue(request, held))
}

fn post_file(kernel: &Kernel, channel: &str, key: &str, bytes: &[u8]) -> Result<Representation> {
    let iri = format!("urn:slack:channel:{channel}:thread:{key}:file");
    sink(kernel, &iri, bytes, &[], &holding(&[(channel, "file:post")]))
}

fn text(reply: Representation) -> String {
    String::from_utf8(reply.bytes.to_vec()).unwrap()
}

fn address(channel: &str, bytes: &[u8]) -> String {
    format!("urn:slack:channel:{channel}:file:{}\n", ContentId::of(bytes))
}

/// Spec `files`, "A mockup into a thread".
#[test]
fn a_mockup_is_posted_as_a_reply_in_the_thread_and_answers_its_hash_address() {
    let (kernel, threads, _) = door("mockup");
    let thread = "urn:slack:channel:fixme:thread:mago-1680";
    sink(&kernel, thread, b"Fixed; here is how it looks", &[], &holding(&[("fixme", "post")])).unwrap();
    let answer = text(post_file(&kernel, "fixme", "mago-1680", PNG).unwrap());
    assert_eq!(answer, address("fixme", PNG));
    let threads = threads.lock().unwrap();
    let slack = threads.transport();
    let root = slack.posts()[0].ts.clone();
    assert_eq!(slack.uploads().len(), 1);
    let up = &slack.uploads()[0];
    assert_eq!((up.channel.as_str(), up.thread.as_deref(), up.bytes.as_slice()), ("C2", Some(root.as_str()), PNG));
    assert_eq!(slack.upload_calls().len(), 3, "getUploadURLExternal, the bytes, completeUploadExternal");
}

/// Spec `files`, "A file opens a thread".
#[test]
fn a_file_to_a_key_with_no_thread_opens_it_and_a_later_text_replies_under_it() {
    let (kernel, threads, _) = door("opens");
    post_file(&kernel, "gonk-chat", "mockup-1", PNG).unwrap();
    let opened = {
        let threads = threads.lock().unwrap();
        let up = threads.transport().uploads()[0].clone();
        assert_eq!((up.channel.as_str(), up.thread.as_deref()), ("C1", None));
        up.ts
    };
    let thread = "urn:slack:channel:gonk-chat:thread:mockup-1";
    sink(&kernel, thread, b"That is the new header", &[], &holding(&[("gonk-chat", "post")])).unwrap();
    let posts = threads.lock().unwrap().transport().posts();
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].thread.as_deref(), Some(opened.as_str()));
}

/// Spec `files`, "The posted file reads back".
#[test]
fn the_posted_file_reads_back_with_the_type_sniffed_from_it() {
    let (kernel, _, _) = door("reads-back");
    let answer = text(post_file(&kernel, "fixme", "report-1", PDF).unwrap());
    let request = Request::new(Verb::Source, Iri::parse(answer.trim_end()).unwrap());
    let got = futures_executor::block_on(kernel.issue(request, &holding(&[("fixme", "file:read")]))).unwrap();
    assert_eq!(got.bytes, PDF);
    assert_eq!(got.repr_type.canonical(), "application/pdf");
}

#[test]
fn a_file_slack_shared_without_saying_where_is_posted_and_the_key_keeps_no_thread() {
    let (kernel, threads, _) = door("withheld");
    threads.lock().unwrap().transport_mut().withhold_next_share();
    assert_eq!(text(post_file(&kernel, "fixme", "k", PNG).unwrap()), address("fixme", PNG));
    let exists = Request::new(Verb::Exists, Iri::parse("urn:slack:channel:fixme:thread:k").unwrap());
    let open = futures_executor::block_on(kernel.issue(exists, &holding(&[("fixme", "read")]))).unwrap();
    assert_eq!(text(open), "false\n");
    // The post itself is recorded: a retry doesn't post it again.
    post_file(&kernel, "fixme", "k", PNG).unwrap();
    assert_eq!(threads.lock().unwrap().transport().uploads().len(), 1);
}

#[test]
fn a_busy_slack_is_unavailable_records_nothing_and_the_retry_posts_once() {
    let (kernel, threads, _) = door("busy");
    for step in [UploadStep::Url, UploadStep::Bytes, UploadStep::Complete] {
        let busy = TransportError::RateLimited { retry_after_secs: 3 };
        threads.lock().unwrap().transport_mut().fail_upload_step(step, busy);
        let err = post_file(&kernel, "fixme", "k", PNG).unwrap_err();
        assert!(matches!(&err, Error::Unavailable(m) if m.contains("retry after 3s")), "{step:?}: {err:?}");
    }
    post_file(&kernel, "fixme", "k", PNG).unwrap();
    post_file(&kernel, "fixme", "k", PNG).unwrap();
    assert_eq!(threads.lock().unwrap().transport().uploads().len(), 1);
}

#[test]
fn a_bad_key_or_an_undeclared_channel_is_refused_before_anything_is_kept() {
    let (kernel, threads, dir) = door("refused");
    let err = post_file(&kernel, "fixme", "a:b", PNG).unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument { name, .. } if name == "key"), "{err:?}");
    let held = Capability::root();
    let err = sink(&kernel, "urn:slack:channel:random:thread:k:file", PNG, &[], &held).unwrap_err();
    assert!(err.to_string().contains("no-channel"), "{err}");
    assert!(threads.lock().unwrap().transport().uploads().is_empty());
    assert!(!dir.join("files/fixme.tsv").exists(), "nothing is indexed");
}

#[test]
fn a_reaction_named_file_is_still_a_reaction() {
    let (kernel, threads, _) = door("reaction-file");
    let held = Capability::root();
    sink(&kernel, "urn:slack:channel:fixme:thread:k", b"Opening", &[], &held).unwrap();
    sink(&kernel, "urn:slack:channel:fixme:thread:k:reaction:file", b"", &[], &held).unwrap();
    let threads = threads.lock().unwrap();
    assert_eq!(threads.transport().reactions().len(), 1);
    assert!(threads.transport().uploads().is_empty());
}

#[test]
fn a_write_with_no_bytes_is_missing_its_content() {
    let (kernel, _, _) = door("no-bytes");
    let err = post_file(&kernel, "fixme", "k", b"").unwrap_err();
    assert!(matches!(&err, Error::MissingArgument(name) if name == "content"), "{err:?}");
}

#[test]
fn only_sink_is_served_on_a_threads_files() {
    let (kernel, _, _) = door("verbs");
    for verb in [Verb::Source, Verb::Delete, Verb::Exists] {
        let request = Request::new(verb, Iri::parse("urn:slack:channel:fixme:thread:k:file").unwrap());
        assert!(futures_executor::block_on(kernel.issue(request, &Capability::root())).is_err(), "{verb:?}");
    }
}

/// `channel` received `bytes`, as intake keeps a speaker's file; answers their hex digest.
fn received(dir: &std::path::Path, channel: &str, bytes: &[u8]) -> String {
    let id = Objects::open(dir).unwrap().put(bytes).unwrap();
    let entry = FileEntry { id: id.clone(), content_type: "image/png".to_owned(), name: "F07DAVID".to_owned() };
    Files::open(dir).unwrap().add(channel, entry).unwrap();
    id.to_string()["b3:".len()..].to_owned()
}

fn post_held(kernel: &Kernel, channel: &str, key: &str, hex: &str, bytes: &[u8]) -> Result<Representation> {
    let iri = format!("urn:slack:channel:{channel}:thread:{key}:file");
    sink(kernel, &iri, bytes, &[("b3", hex)], &holding(&[(channel, "file:post")]))
}

/// Spec `files`, "Posting David's screenshot into another thread".
#[test]
fn a_screenshot_the_channel_holds_is_posted_by_its_hash() {
    let (kernel, threads, dir) = door("held");
    let shot = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRdavid";
    let hex = received(&dir, "fixme", shot);
    let answer = text(post_held(&kernel, "fixme", "mago-1700", &hex, b"").unwrap());
    assert_eq!(answer, address("fixme", shot));
    let threads = threads.lock().unwrap();
    let up = &threads.transport().uploads()[0];
    assert_eq!((up.channel.as_str(), up.bytes.as_slice()), ("C2", &shot[..]));
    let index = std::fs::read_to_string(dir.join("files/fixme.tsv")).unwrap();
    assert!(index.contains("F07DAVID"), "the received file keeps its index entry: {index}");
}

/// Spec `files`, "A hash the channel doesn't hold".
#[test]
fn a_hash_the_channel_does_not_hold_is_no_file_and_nothing_is_posted() {
    let (kernel, threads, dir) = door("unheld");
    let elsewhere = received(&dir, "gonk-chat", PNG);
    let never = "0".repeat(64);
    for hex in [elsewhere.as_str(), never.as_str()] {
        let err = post_held(&kernel, "fixme", "mago-1700", hex, b"").unwrap_err();
        assert!(matches!(&err, Error::NotFound(m) if m.starts_with("no-file")), "{hex}: {err:?}");
    }
    assert!(threads.lock().unwrap().transport().uploads().is_empty());
}

#[test]
fn bytes_and_a_hash_together_are_bad_file_and_nothing_is_posted() {
    let (kernel, threads, dir) = door("both");
    let hex = received(&dir, "fixme", PNG);
    let err = post_held(&kernel, "fixme", "k", &hex, PDF).unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument { detail, .. } if detail.starts_with("bad-file")), "{err:?}");
    assert!(threads.lock().unwrap().transport().uploads().is_empty());
}

#[test]
fn a_malformed_hash_is_bad_file() {
    let (kernel, _, _) = door("malformed");
    let upper = "A".repeat(64);
    for hex in ["xyz", upper.as_str(), "", "../../etc/passwd"] {
        let err = post_held(&kernel, "fixme", "k", hex, b"").unwrap_err();
        assert!(matches!(&err, Error::InvalidArgument { detail, .. } if detail.starts_with("bad-file")), "{hex}: {err:?}");
    }
}

#[test]
fn bytes_named_by_a_reference_are_bad_file_and_never_read() {
    let (kernel, threads, dir) = door("reference");
    let hex = received(&dir, "fixme", PNG);
    let request = Request::new(Verb::Sink, Iri::parse("urn:slack:channel:fixme:thread:k:file").unwrap())
        .with_arg("content", ArgRef::Reference(Iri::parse(&format!("urn:slack:channel:fixme:file:b3:{hex}")).unwrap()));
    let err = futures_executor::block_on(kernel.issue(request, &Capability::root())).unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument { detail, .. } if detail.starts_with("bad-file")), "{err:?}");
    assert!(threads.lock().unwrap().transport().uploads().is_empty());
}

fn post_named(kernel: &Kernel, channel: &str, key: &str, bytes: &[u8], name: &str) -> Result<Representation> {
    let iri = format!("urn:slack:channel:{channel}:thread:{key}:file");
    sink(kernel, &iri, bytes, &[("name", name)], &holding(&[(channel, "file:post")]))
}

/// Spec `files`, "A named mockup".
#[test]
fn a_named_mockup_is_shown_by_its_name_and_answers_its_hash_address() {
    let (kernel, threads, _) = door("named");
    let answer = text(post_named(&kernel, "fixme", "k", PNG, "mockup.png").unwrap());
    assert_eq!(answer, address("fixme", PNG));
    let threads = threads.lock().unwrap();
    assert_eq!(threads.transport().uploads()[0].title, "mockup.png");
    assert!(threads.transport().upload_calls()[0].starts_with("files.getUploadURLExternal mockup.png "));
}

/// Spec `files`, "No name".
#[test]
fn a_pdf_with_no_name_is_shown_by_eight_hex_digits_and_pdf() {
    let (kernel, threads, _) = door("unnamed");
    post_file(&kernel, "fixme", "k", PDF).unwrap();
    let hex = ContentId::of(PDF).to_string()["b3:".len()..].to_owned();
    assert_eq!(threads.lock().unwrap().transport().uploads()[0].title, format!("{}.pdf", &hex[..8]));
    post_named(&kernel, "fixme", "k2", PNG, "").unwrap();
    let hex = ContentId::of(PNG).to_string()["b3:".len()..].to_owned();
    assert_eq!(threads.lock().unwrap().transport().uploads()[1].title, format!("{}.png", &hex[..8]), "an empty name is none");
}

#[test]
fn a_name_never_decides_the_type() {
    let (kernel, threads, _) = door("name-type");
    post_named(&kernel, "fixme", "k", PNG, "report.pdf").unwrap();
    let answer = text(post_named(&kernel, "fixme", "k2", PNG, "report.pdf").unwrap());
    let request = Request::new(Verb::Source, Iri::parse(answer.trim_end()).unwrap());
    let got = futures_executor::block_on(kernel.issue(request, &holding(&[("fixme", "file:read")]))).unwrap();
    assert_eq!(got.repr_type.canonical(), "image/png");
    assert_eq!(threads.lock().unwrap().transport().uploads()[0].title, "report.pdf.png", "shown under the sniffed type");
}

#[test]
fn a_name_with_a_path_separator_or_a_control_character_is_bad_name_and_nothing_is_kept() {
    let (kernel, threads, dir) = door("bad-name");
    for name in ["../mockup.png", "a/b.png", "a\\b.png", "mock\nup.png", "tab\t.png", "bell\u{7}.png", "c1\u{85}.png", "rlo\u{202E}gnp.png"] {
        let err = post_named(&kernel, "fixme", "k", PNG, name).unwrap_err();
        assert!(matches!(&err, Error::InvalidArgument { detail, .. } if detail.starts_with("bad-name")), "{name:?}: {err:?}");
    }
    assert!(threads.lock().unwrap().transport().uploads().is_empty());
    assert!(!dir.join("files/fixme.tsv").exists(), "nothing is indexed");
}

/// Spec `files`, "A text poster can't post files".
#[test]
fn a_text_poster_cannot_post_files() {
    let (kernel, threads, _) = door("text-poster");
    let iri = "urn:slack:channel:gonk-chat:thread:k:file";
    let err = sink(&kernel, iri, PNG, &[], &holding(&[("gonk-chat", "post")])).unwrap_err();
    assert!(matches!(&err, Error::Denied(m) if m.contains("urn:cap:slack:channel:gonk-chat:file:post")), "{err:?}");
    assert!(threads.lock().unwrap().transport().uploads().is_empty());
}

/// Spec `files`, "A file poster can't post text".
#[test]
fn a_file_poster_cannot_post_text() {
    let (kernel, threads, _) = door("file-poster");
    let held = holding(&[("gonk-chat", "file:post")]);
    for iri in ["urn:slack:channel:gonk-chat:thread:k", "urn:slack:channel:gonk-chat"] {
        let err = sink(&kernel, iri, b"hello", &[], &held).unwrap_err();
        assert!(matches!(&err, Error::Denied(m) if m.contains("urn:cap:slack:channel:gonk-chat:post")), "{iri}: {err:?}");
    }
    assert!(threads.lock().unwrap().transport().posts().is_empty());
}

/// Spec `files`, "Another channel".
#[test]
fn a_file_poster_in_one_channel_cannot_post_files_in_another() {
    let (kernel, threads, _) = door("other-channel");
    let iri = "urn:slack:channel:fixme:thread:k:file";
    let err = sink(&kernel, iri, PNG, &[], &holding(&[("gonk-chat", "file:post")])).unwrap_err();
    assert!(matches!(&err, Error::Denied(m) if m.contains("urn:cap:slack:channel:fixme:file:post")), "{err:?}");
    assert!(threads.lock().unwrap().transport().uploads().is_empty());
}

#[test]
fn no_other_capability_admits_posting_a_file() {
    let (kernel, threads, dir) = door("no-other");
    for action in ["post", "read", "react", "file:read", "file:delete"] {
        let err = post_with(&kernel, PNG, &holding(&[("fixme", action)])).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "{action}: {err:?}");
    }
    assert!(threads.lock().unwrap().transport().uploads().is_empty());
    assert!(!dir.join("files/fixme.tsv").exists(), "nothing is kept for a refused caller");
}

fn post_with(kernel: &Kernel, bytes: &[u8], held: &Capability) -> Result<Representation> {
    sink(kernel, "urn:slack:channel:fixme:thread:k:file", bytes, &[], held)
}

#[test]
fn file_post_admits_nothing_but_posting_a_file() {
    let (kernel, threads, dir) = door("only-post");
    let hex = received(&dir, "fixme", PNG);
    let held = holding(&[("fixme", "file:post")]);
    let file = format!("urn:slack:channel:fixme:file:b3:{hex}");
    let issue = |verb, iri: &str| {
        let mut request = Request::new(verb, Iri::parse(iri).unwrap());
        if verb == Verb::Sink {
            request = request.with_arg("content", ArgRef::Inline(b"hello".to_vec()));
        }
        futures_executor::block_on(kernel.issue(request, &held))
    };
    for (verb, iri) in [
        (Verb::Source, file.as_str()),
        (Verb::Delete, file.as_str()),
        (Verb::Source, "urn:slack:channel:fixme:inbox"),
        (Verb::Delete, "urn:slack:channel:fixme:inbox"),
        (Verb::Sink, "urn:slack:channel:fixme:thread:k:reaction:tada"),
        (Verb::Source, "urn:slack:channel:fixme:thread:k"),
        (Verb::Exists, "urn:slack:channel:fixme:thread:k"),
    ] {
        let err = issue(verb, iri).unwrap_err();
        assert!(matches!(err, Error::Denied(_)), "{verb:?} {iri}: {err:?}");
    }
    post_with(&kernel, PNG, &held).unwrap();
    assert_eq!(threads.lock().unwrap().transport().uploads().len(), 1);
}

#[test]
fn a_threads_files_are_described_with_the_file_post_capability() {
    let meta = roc_slack_door::descriptions()
        .into_iter()
        .find(|m| m.resource == "urn:slack:channel:{name}:thread:{key}:file")
        .unwrap();
    assert_eq!(meta.verbs, vec![("sink", "urn:cap:slack:channel:{name}:file:post")]);
    let request = Request::new(Verb::Meta, Iri::parse("urn:slack:channel:fixme:thread:k:file").unwrap())
        .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
    let (kernel, _, _) = door("described");
    let answer = text(futures_executor::block_on(kernel.issue(request, &Capability::root())).unwrap());
    assert!(answer.contains("slack-channel-thread-file") && answer.contains(meta.description), "{answer}");
}

/// How many objects the store under `dir` holds.
fn objects_in(dir: &std::path::Path) -> usize {
    fn count(path: &std::path::Path) -> usize {
        std::fs::read_dir(path).map_or(0, |entries| {
            entries
                .map(|e| e.unwrap().path())
                .map(|p| if p.is_dir() { count(&p) } else { 1 })
                .sum()
        })
    }
    count(&dir.join("objects"))
}

/// Spec `files`, "A retried post": the door stops and starts again between the two writes, its
/// thread map and posted record read back from the state directory, over the same Slack.
#[test]
fn a_retried_post_across_a_restart_is_one_upload_and_answers_the_same_address_twice() {
    let (kernel, threads, dir) = door("retried");
    let first = text(post_file(&kernel, "fixme", "mago-1680", PNG).unwrap());
    drop(kernel);
    let slack = std::mem::take(threads.lock().unwrap().transport_mut());
    drop(threads);
    let restarted = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels(), slack).unwrap()));
    let kernel = door_over(&dir, Arc::clone(&restarted));
    let second = text(post_file(&kernel, "fixme", "mago-1680", PNG).unwrap());
    assert_eq!((first.as_str(), second.as_str()), (address("fixme", PNG).as_str(), address("fixme", PNG).as_str()));
    let threads = restarted.lock().unwrap();
    assert_eq!(threads.transport().uploads().len(), 1, "Slack has one upload in the thread");
    assert_eq!(threads.transport().upload_calls().len(), 3, "the second write called Slack not at all");
}

/// Spec `files`, "Another thread".
#[test]
fn the_same_png_in_a_second_thread_is_posted_there_too() {
    let (kernel, threads, dir) = door("another-thread");
    let first = text(post_file(&kernel, "fixme", "mago-1680", PNG).unwrap());
    let second = text(post_file(&kernel, "fixme", "mago-1700", PNG).unwrap());
    assert_eq!(first, second, "one address: the bytes are the identity");
    let threads = threads.lock().unwrap();
    let uploads = threads.transport().uploads();
    assert_eq!(uploads.len(), 2);
    assert_ne!(uploads[0].ts, uploads[1].ts);
    assert_eq!(objects_in(&dir), 1, "the bytes are kept once");
}

/// Spec `files`, "A renamed executable".
#[test]
fn an_elf_named_report_pdf_is_refused_as_file_type_refused_and_nothing_is_kept_or_posted() {
    let (kernel, threads, dir) = door("elf");
    let elf = b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x02\0\x3e\0";
    let err = post_named(&kernel, "fixme", "k", elf, "report.pdf").unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument { detail, .. } if detail.starts_with("file-type-refused")), "{err:?}");
    assert!(threads.lock().unwrap().transport().upload_calls().is_empty(), "Slack is never asked");
    assert_eq!(objects_in(&dir), 0, "nothing is kept");
    assert!(!dir.join("files/fixme.tsv").exists(), "nothing is indexed");
}

/// Spec `files`, "Too large".
#[test]
fn an_eleven_megabyte_png_under_the_default_limit_is_file_too_large() {
    let (kernel, threads, dir) = door("too-large");
    let mut big = PNG.to_vec();
    big.resize(11 * 1024 * 1024, 0);
    let err = post_file(&kernel, "fixme", "k", &big).unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument { detail, .. } if detail.starts_with("file-too-large")), "{err:?}");
    assert!(threads.lock().unwrap().transport().upload_calls().is_empty());
    assert_eq!(objects_in(&dir), 0, "nothing is kept");
    let mut at_limit = PNG.to_vec();
    at_limit.resize(10_485_760, 0);
    post_file(&kernel, "fixme", "k", &at_limit).unwrap();
}

/// Spec `configuration`, "The defaults": with neither setting in `door.env` and no file types
/// for `gonk-chat`, the door posts images, PDF and MP4 to threads in both channels.
#[test]
fn with_no_outgoing_settings_images_pdf_and_mp4_are_posted_in_both_channels() {
    let (kernel, threads, _) = door("defaults");
    for channel in ["gonk-chat", "fixme"] {
        for bytes in [PNG, PDF, MP4] {
            post_file(&kernel, channel, "k", bytes).unwrap_or_else(|e| panic!("{channel}: {e}"));
        }
    }
    let threads = threads.lock().unwrap();
    let channels: Vec<&str> = threads.transport().uploads().iter().map(|u| u.channel.as_str()).collect();
    assert_eq!(channels, ["C1", "C1", "C1", "C2", "C2", "C2"]);
}

/// Spec `files`, "An MP4 goes out".
#[test]
fn an_mp4_is_posted_as_a_reply_in_the_thread_and_answers_its_hash_address() {
    let (kernel, threads, _) = door("mp4");
    let thread = "urn:slack:channel:fixme:thread:mago-1726";
    sink(&kernel, thread, b"Fixed; here is the before and after", &[], &holding(&[("fixme", "post")])).unwrap();
    let answer = text(post_file(&kernel, "fixme", "mago-1726", MP4).unwrap());
    assert_eq!(answer, address("fixme", MP4));
    let request = Request::new(Verb::Source, Iri::parse(answer.trim_end()).unwrap());
    let got = futures_executor::block_on(kernel.issue(request, &holding(&[("fixme", "file:read")]))).unwrap();
    assert_eq!(got.repr_type.canonical(), "video/mp4");
    let threads = threads.lock().unwrap();
    let slack = threads.transport();
    let root = slack.posts()[0].ts.clone();
    let up = &slack.uploads()[0];
    assert_eq!((up.channel.as_str(), up.thread.as_deref(), up.bytes.as_slice()), ("C2", Some(root.as_str()), MP4));
}

/// Spec `files`, "A video with no name".
#[test]
fn an_mp4_with_no_name_is_shown_by_eight_hex_digits_and_mp4() {
    let (kernel, threads, _) = door("mp4-unnamed");
    post_file(&kernel, "fixme", "mago-1726", MP4).unwrap();
    let hex = ContentId::of(MP4).to_string()["b3:".len()..].to_owned();
    assert_eq!(threads.lock().unwrap().transport().uploads()[0].title, format!("{}.mp4", &hex[..8]));
}

/// Spec `files`, "Containers that share the box are refused" and "A truncated box".
#[test]
fn quicktime_m4a_heic_and_a_truncated_box_are_file_type_refused_and_nothing_is_kept_or_posted() {
    let (kernel, threads, dir) = door("look-alikes");
    let look_alikes: [&[u8]; 4] = [
        b"\0\0\0\x14ftypqt  \0\0\x02\0qt  ",
        b"\0\0\0\x1cftypM4A \0\0\x02\0M4A mp42isom",
        b"\0\0\0\x18ftypheic\0\0\0\0mif1heic",
        b"\0\0\0\x18fty",
    ];
    for bytes in look_alikes {
        let err = post_file(&kernel, "fixme", "k", bytes).unwrap_err();
        assert!(matches!(&err, Error::InvalidArgument { detail, .. } if detail.starts_with("file-type-refused")), "{bytes:?}: {err:?}");
    }
    assert!(threads.lock().unwrap().transport().upload_calls().is_empty(), "Slack is never asked");
    assert_eq!(objects_in(&dir), 0, "nothing is kept");
    assert!(!dir.join("files/fixme.tsv").exists(), "nothing is indexed");
}

/// Spec `files`, "A video over the limit".
#[test]
fn a_twelve_megabyte_mp4_under_the_default_limit_is_file_too_large() {
    let (kernel, threads, dir) = door("mp4-too-large");
    let mut big = MP4.to_vec();
    big.resize(12 * 1024 * 1024, 0);
    let err = post_file(&kernel, "fixme", "mago-1726", &big).unwrap_err();
    assert!(matches!(&err, Error::InvalidArgument { detail, .. } if detail.starts_with("file-too-large")), "{err:?}");
    assert!(threads.lock().unwrap().transport().upload_calls().is_empty());
    assert_eq!(objects_in(&dir), 0, "nothing is kept");
}

/// Spec `configuration`, "A host that leaves video out": `SLACK_POST_FILE_TYPES` is
/// `image/png,application/pdf`.
#[test]
fn a_host_that_leaves_video_out_refuses_an_mp4_and_still_posts_a_png() {
    let dir = std::env::temp_dir().join(format!("roc-door-post-no-video-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels(), FakeSlack::new()).unwrap()));
    let types = vec!["image/png".to_owned(), "application/pdf".to_owned()];
    let accepts = roc_slack_door::Accepts { types, max_bytes: roc_slack_door::DEFAULT_POST_MAX_BYTES };
    let declared = vec!["gonk-chat".to_owned(), "fixme".to_owned()];
    let kernel = crate::serve::kernel_with(Arc::clone(&threads), dir.join("spaces"), declared, crate::serve::Link::connected(), accepts);
    let err = post_file(&kernel, "fixme", "k", MP4).unwrap_err();
    assert!(err.to_string().contains("file-type-refused"), "{err}");
    assert!(threads.lock().unwrap().transport().upload_calls().is_empty());
    post_file(&kernel, "fixme", "k", PNG).unwrap();
}

#[test]
fn the_hosts_outgoing_types_and_limit_hold_for_every_channel() {
    let dir = std::env::temp_dir().join(format!("roc-door-post-host-limit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels(), FakeSlack::new()).unwrap()));
    let only_pdf = roc_slack_door::Accepts { types: vec!["application/pdf".to_owned()], max_bytes: 64 };
    let declared = vec!["gonk-chat".to_owned(), "fixme".to_owned()];
    let kernel = crate::serve::kernel_with(Arc::clone(&threads), dir.join("spaces"), declared, crate::serve::Link::connected(), only_pdf);
    let err = post_file(&kernel, "gonk-chat", "k", PNG).unwrap_err();
    assert!(err.to_string().contains("file-type-refused"), "{err}");
    let err = post_file(&kernel, "fixme", "k", &[PDF, &[b' '; 64][..]].concat()).unwrap_err();
    assert!(err.to_string().contains("file-too-large"), "{err}");
    post_file(&kernel, "fixme", "k", PDF).unwrap();
}

#[test]
fn a_door_restarted_over_the_same_state_reads_its_posted_record() {
    let (kernel, threads, dir) = door("restart-quick");
    post_file(&kernel, "fixme", "k", PNG).unwrap();
    drop(kernel);
    let restarted = door_over(&dir, Arc::clone(&threads));
    post_file(&restarted, "fixme", "k", PNG).unwrap();
    assert_eq!(threads.lock().unwrap().transport().uploads().len(), 1);
}
