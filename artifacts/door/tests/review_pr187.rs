//! Review 2 of PR 187 (ledger item 501): a file read with `as=`, and the base64 transreptor.
//!
//! The spec delta says the file source answers the stored bytes when `as` is equal to the stored
//! type, and refuses only a type no transreptor reaches. Media types are case-insensitive, and the
//! kernel already folds case for a transreptor's target (`as=TEXT/X-BASE64` is answered), so a
//! case-variant of the stored type is that type. The transreptor is a pure conversion read by
//! Source; it is not something to write to or delete.

#[path = "../src/serve.rs"]
#[allow(dead_code, unused_imports)]
mod serve;

use std::sync::{Arc, Mutex};

use ikigai_core::{ArgRef, Capability, Iri, Kernel, Request, Verb};
use roc_slack_door::{scope, FakeSlack, FileEntry, Files, Objects, Threads};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbytes";

/// A door whose `fixme` received `PNG`; returns the file's `b3:` digest too.
fn door_with_file(name: &str) -> (Kernel, String) {
    let dir = std::env::temp_dir().join(format!("roc-door-review-pr187-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let channels = [("fixme".to_owned(), "C2".to_owned())];
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels, FakeSlack::new()).unwrap()));
    let id = Objects::open(&dir).unwrap().put(PNG).unwrap();
    let entry = FileEntry { id: id.clone(), content_type: "image/png".to_owned(), name: "shot".to_owned() };
    Files::open(&dir).unwrap().add("fixme", entry).unwrap();
    (serve::kernel(threads, dir.join("spaces"), vec!["fixme".to_owned()]), id.to_string())
}

#[test]
fn a_file_asked_for_as_its_stored_type_in_another_case_is_answered_its_bytes() {
    let (kernel, id) = door_with_file("case");
    let capability = Capability::scoped([scope("fixme", "file:read")]);
    let request = Request::new(Verb::Source, Iri::parse(&format!("urn:slack:channel:fixme:file:{id}")).unwrap())
        .with_arg("as", ArgRef::Inline(b"Image/PNG".to_vec()));
    let got = futures_executor::block_on(kernel.issue(request, &capability))
        .unwrap_or_else(|e| panic!("as=Image/PNG is the stored type image/png, yet it is refused: {e:?}"));
    assert_eq!(got.repr_type.canonical(), "image/png");
    assert_eq!(got.bytes, PNG);
}

#[test]
fn the_base64_transreptor_answers_no_sink_and_no_delete() {
    let (kernel, _) = door_with_file("verbs");
    for verb in [Verb::Sink, Verb::Delete] {
        let request = Request::new(verb, Iri::parse("urn:slack:transrept:base64").unwrap())
            .with_arg("content", ArgRef::Inline(b"hi".to_vec()));
        let got = futures_executor::block_on(kernel.issue(request, &Capability::root()));
        assert!(got.is_err(), "{verb:?} to the transreptor succeeded: {:?}", got.map(|r| String::from_utf8_lossy(&r.bytes).into_owned()));
    }
}
