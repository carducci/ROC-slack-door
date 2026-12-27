//! Review 2 of PR 188 (ledger item 502): a thread read lists the kept files of each message.
//!
//! `attach` matches a message's Slack file ids, with anything but letters and digits dropped,
//! against the names in the channel's index. A file Slack sent with no id (or one of no letters
//! or digits) is kept under the empty name, and every other message carrying such a file then
//! matches it: a message whose own file was refused lists another message's file as its own.

#[path = "../src/serve.rs"]
#[allow(dead_code, unused_imports)]
mod serve;

use std::sync::{Arc, Mutex};

use ikigai_core::{Capability, Iri, Request, Verb};
use roc_slack_door::{scope, Accepts, Event, FakeSlack, Inbox, SlackFile, Threads};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR a screenshot";

#[test]
fn a_file_with_no_slack_id_is_not_listed_on_another_message() {
    let dir = std::env::temp_dir().join(format!("roc-door-review2-pr188-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let channels = [("fixme".to_owned(), "C2".to_owned())];
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels, FakeSlack::new()).unwrap()));
    let kernel = serve::kernel(Arc::clone(&threads), dir.join("spaces"), vec!["fixme".to_owned()]);
    let shot = "https://files.slack.com/files-pri/T1-F1/screenshot.png";
    let root = {
        let mut held = threads.lock().unwrap();
        held.write_in(&Capability::root(), "fixme", "k", "Opening").unwrap();
        held.transport_mut().serve_file(shot, PNG);
        held.transport().posts()[0].ts.clone()
    };
    let speakers = [("fixme".to_owned(), "C2".to_owned(), vec!["U1".to_owned()])];
    let mut inbox = Inbox::open_channels(&dir, "UBOT", &speakers).unwrap();
    inbox.accept_files("fixme", Accepts { types: vec!["image/png".into()], max_bytes: 1000 });
    // Message 1's file is kept; message 2's is too large and refused. Neither came with an id.
    let files = [(PNG.len() as u64, shot), (5000, "https://files.slack.com/files-pri/T1-F2/big.png")];
    for (n, (size, url)) in files.into_iter().enumerate() {
        let event = Event::Message {
            id: format!("Ev{n}"),
            channel: "C2".to_owned(),
            user: "U1".to_owned(),
            ts: format!("170000010{n}.000001"),
            thread: Some(root.clone()),
            text: format!("shot {n}"),
            files: vec![SlackFile { id: String::new(), size, url_private: url.to_owned() }],
        };
        let mut held = threads.lock().unwrap();
        held.transport_mut().feed(event.clone());
        inbox.deliver_to(event, &mut held).unwrap();
    }
    let request = Request::new(Verb::Source, Iri::parse("urn:slack:channel:fixme:thread:k").unwrap());
    let reader = Capability::scoped([scope("fixme", "read")]);
    let got = futures_executor::block_on(kernel.issue(request, &reader)).unwrap();
    let json: serde_json::Value = serde_json::from_slice(&got.bytes).unwrap();
    assert!(
        json[2].get("files").is_none(),
        "a message whose file was refused lists another message's file as its own: {json}"
    );
}
