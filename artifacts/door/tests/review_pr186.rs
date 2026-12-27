//! Review 1 of PR 186 (ledger item 501): a #fixme screenshot read through a pipe.
//!
//! The task settles the design: the door serves a lossless, auto-invocable transreptor
//! `urn:slack:transrept:base64`, from the slack crate's `POSTABLE` types and
//! `application/octet-stream` to `text/x-base64`, and a caller asks the unchanged file source for
//! that form with `as=text/x-base64`. It forbids an `encoding=base64` parameter on the file
//! source. The pull request builds the forbidden parameter and no transreptor.

#[path = "../src/serve.rs"]
#[allow(dead_code, unused_imports)]
mod serve;

use std::sync::{Arc, Mutex};

use ikigai_core::{ArgRef, Capability, Iri, Kernel, Request, Verb};
use roc_slack_door::{scope, FakeSlack, FileEntry, Files, Objects, Threads, POSTABLE};

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbytes";

/// A door whose `fixme` received `PNG`; returns the file's `b3:` digest too.
fn door_with_file(name: &str) -> (Kernel, String) {
    let dir = std::env::temp_dir().join(format!("roc-door-review-pr186-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let channels = [("fixme".to_owned(), "C2".to_owned())];
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels, FakeSlack::new()).unwrap()));
    let id = Objects::open(&dir).unwrap().put(PNG).unwrap();
    let entry = FileEntry { id: id.clone(), content_type: "image/png".to_owned(), name: "shot".to_owned() };
    Files::open(&dir).unwrap().add("fixme", entry).unwrap();
    (serve::kernel(threads, dir.join("spaces"), vec!["fixme".to_owned()]), id.to_string())
}

/// Standard padded base64, decoded; `None` for anything else (no line breaks allowed).
fn decode_standard_padded(text: &[u8]) -> Option<Vec<u8>> {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    if text.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::new();
    for (i, chunk) in text.chunks(4).enumerate() {
        let last = i + 1 == text.len() / 4;
        let pad = chunk.iter().rev().take_while(|b| **b == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut n: u32 = 0;
        for b in &chunk[..4 - pad] {
            n = (n << 6) | ALPHABET.iter().position(|a| a == b)? as u32;
        }
        n <<= 6 * pad as u32;
        out.extend_from_slice(&n.to_be_bytes()[1..4 - pad]);
    }
    Some(out)
}

fn meta_json(kernel: &Kernel, iri: &str) -> serde_json::Value {
    let ask = Request::new(Verb::Meta, Iri::parse(iri).unwrap())
        .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
    let meta = futures_executor::block_on(kernel.issue(ask, &Capability::root()))
        .unwrap_or_else(|e| panic!("Meta of {iri}: {e:?}"));
    serde_json::from_slice(&meta.bytes).unwrap_or_else(|e| panic!("{iri}: Meta is not JSON: {e}"))
}

#[test]
fn a_file_read_as_text_x_base64_answers_base64_of_the_stored_bytes() {
    let (kernel, id) = door_with_file("as");
    let capability = Capability::scoped([scope("fixme", "file:read")]);
    let request = Request::new(Verb::Source, Iri::parse(&format!("urn:slack:channel:fixme:file:{id}")).unwrap())
        .with_arg("as", ArgRef::Inline(b"text/x-base64".to_vec()));
    let got = futures_executor::block_on(kernel.issue(request, &capability));
    let got = got.unwrap_or_else(|e| panic!("as=text/x-base64 is not planned through the door's kernel: {e:?}"));
    assert_eq!(got.repr_type.canonical(), "text/x-base64");
    assert_eq!(decode_standard_padded(&got.bytes).as_deref(), Some(PNG));
}

#[test]
fn the_door_serves_a_lossless_base64_transreptor_from_every_postable_type() {
    let (kernel, _) = door_with_file("meta");
    let meta = meta_json(&kernel, "urn:slack:transrept:base64").to_string();
    for from in POSTABLE.iter().chain(&["application/octet-stream"]) {
        assert!(meta.contains(from), "the transreptor's Meta names no `{from}`: {meta}");
    }
    assert!(meta.contains("text/x-base64"), "the transreptor's Meta names no `text/x-base64`: {meta}");
    assert!(!meta.contains("\"lossy\":true"), "the transreptor is declared lossy: {meta}");
}

#[test]
fn the_file_source_declares_no_encoding_argument() {
    let (kernel, id) = door_with_file("enc");
    let meta = meta_json(&kernel, &format!("urn:slack:channel:fixme:file:{id}"));
    let inputs = meta.get("inputs").map(ToString::to_string).unwrap_or_default();
    assert!(!inputs.contains("\"encoding\""), "the task forbids `encoding` on the file source: {inputs}");
}
