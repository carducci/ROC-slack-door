//! Review 1 of PR 188 (ledger item 502): a thread read lists the kept files of each message.
//!
//! The spec delta says a message that carries files the channel kept SHALL list them. `attach`
//! matches a message's Slack file ids against the names in the channel's index, but the index
//! holds one name per bytes: a file the door posted itself is named `{hex}.{ext}`, not by Slack's
//! id, and bytes kept a second time take the newer Slack id in place of the first. Either way the
//! channel kept the file, and the message that carries it lists nothing.

#[path = "../src/serve.rs"]
#[allow(dead_code, unused_imports)]
mod serve;

use std::sync::{Arc, Mutex};

use ikigai_core::{ArgRef, Capability, ContentId, Iri, Kernel, Request, Verb};
use roc_slack_door::{scope, Accepts, Event, FakeSlack, Inbox, SlackFile, Threads};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR a screenshot";

fn holding(scopes: &[(&str, &str)]) -> Capability {
    Capability::scoped(scopes.iter().map(|(n, a)| scope(n, a)))
}

fn read_thread(kernel: &Kernel, key: &str) -> serde_json::Value {
    let request = Request::new(Verb::Source, Iri::parse(&format!("urn:slack:channel:fixme:thread:{key}")).unwrap());
    let got = futures_executor::block_on(kernel.issue(request, &holding(&[("fixme", "read")]))).unwrap();
    serde_json::from_slice(&got.bytes).unwrap()
}

/// A door over `fixme` (C2), with its threads and state directory.
fn door(name: &str) -> (Kernel, serve::Shared<FakeSlack>, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("roc-door-review-pr188-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let channels = [("fixme".to_owned(), "C2".to_owned())];
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels, FakeSlack::new()).unwrap()));
    let kernel = serve::kernel(Arc::clone(&threads), dir.join("spaces"), vec!["fixme".to_owned()]);
    (kernel, threads, dir)
}

#[test]
fn a_file_the_door_posted_into_a_thread_is_listed_on_its_message() {
    let (kernel, _threads, dir) = door("posted");
    let request = Request::new(Verb::Sink, Iri::parse("urn:slack:channel:fixme:thread:k:file").unwrap())
        .with_arg("content", ArgRef::Inline(PNG.to_vec()));
    let address = futures_executor::block_on(kernel.issue(request, &holding(&[("fixme", "file:post")]))).unwrap();
    let address = String::from_utf8(address.bytes.to_vec()).unwrap();
    assert!(
        std::fs::read_to_string(dir.join("files/fixme.tsv")).unwrap().contains(&ContentId::of(PNG).to_string()),
        "the channel keeps the posted file"
    );
    let json = read_thread(&kernel, "k");
    let listed: Vec<&str> = json
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|m| m["files"].as_array().into_iter().flatten())
        .filter_map(|f| f["file"].as_str())
        .collect();
    assert_eq!(listed, vec![address.trim()], "the door's own file, kept by the channel, is not listed: {json}");
}

/// The spec still says sourcing a thread SHALL return its messages; the files are an addition to
/// them. A damaged file index must not make the conversation itself unreadable.
#[test]
fn a_damaged_file_index_does_not_make_the_conversation_unreadable() {
    let (kernel, threads, dir) = door("damaged");
    threads.lock().unwrap().write_in(&Capability::root(), "fixme", "k", "Opening").unwrap();
    std::fs::create_dir_all(dir.join("files")).unwrap();
    std::fs::write(dir.join("files/fixme.tsv"), "not an index line\n").unwrap();
    let request = Request::new(Verb::Source, Iri::parse("urn:slack:channel:fixme:thread:k").unwrap());
    let got = futures_executor::block_on(kernel.issue(request, &holding(&[("fixme", "read")])));
    let got = got.unwrap_or_else(|e| panic!("the thread's text is lost to a damaged file index: {e:?}"));
    let json: serde_json::Value = serde_json::from_slice(&got.bytes).unwrap();
    assert_eq!(json[0]["text"], "Opening");
}

#[test]
fn the_same_bytes_shared_in_two_messages_are_listed_on_both() {
    let (kernel, threads, dir) = door("twice");
    let shot = |n: u32| format!("https://files.slack.com/files-pri/T1-F{n}/screenshot.png");
    let root = {
        let mut held = threads.lock().unwrap();
        held.write_in(&Capability::root(), "fixme", "k", "Opening").unwrap();
        held.transport_mut().serve_file(&shot(1), PNG);
        held.transport_mut().serve_file(&shot(2), PNG);
        held.transport().posts()[0].ts.clone()
    };
    let channels = [("fixme".to_owned(), "C2".to_owned(), vec!["U1".to_owned(), "U2".to_owned()])];
    let mut inbox = Inbox::open_channels(&dir, "UBOT", &channels).unwrap();
    inbox.accept_files("fixme", Accepts { types: vec!["image/png".into()], max_bytes: 1000 });
    // David and Michael each attach the same screenshot: Slack gives each its own file id.
    for n in 1..=2u32 {
        let event = Event::Message {
            id: format!("Ev{n}"),
            channel: "C2".to_owned(),
            user: format!("U{n}"),
            ts: format!("170000010{n}.000001"),
            thread: Some(root.clone()),
            text: "the same shot".to_owned(),
            files: vec![SlackFile { id: format!("F0SHOT{n}"), size: PNG.len() as u64, url_private: shot(n) }],
        };
        let mut held = threads.lock().unwrap();
        held.transport_mut().feed(event.clone());
        inbox.deliver_to(event, &mut held).unwrap();
    }
    let json = read_thread(&kernel, "k");
    let want = format!("urn:slack:channel:fixme:file:{}", ContentId::of(PNG));
    for n in 1..=2 {
        assert_eq!(
            json[n]["files"][0]["file"],
            want.as_str(),
            "message {n} carries a file the channel kept, yet lists none: {json}"
        );
    }
}
