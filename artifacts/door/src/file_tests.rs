//! Reading `urn:slack:channel:{name}:file:b3:{hex}` through the door's kernel.

use std::sync::{Arc, Mutex};

use ikigai_core::{ArgRef, Capability, Error, Expiry, Iri, Kernel, Representation, Request, Result, Verb};
use roc_slack_door::{descriptions, scope, FakeSlack, FileEntry, Files, Objects, Threads};

use crate::serve::kernel;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nbytes";

/// A two-channel door whose `fixme` received `PNG`; returns the file's `b3:` digest too.
fn door_with_file(name: &str) -> (Kernel, String) {
    let dir = std::env::temp_dir().join(format!("roc-door-files-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let channels = [("gonk-chat".to_owned(), "C1".to_owned()), ("fixme".to_owned(), "C2".to_owned())];
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &channels, FakeSlack::new()).unwrap()));
    let id = Objects::open(&dir).unwrap().put(PNG).unwrap();
    let entry = FileEntry { id: id.clone(), content_type: "image/png".to_owned(), name: "shot".to_owned() };
    Files::open(&dir).unwrap().add("fixme", entry).unwrap();
    let declared = vec!["gonk-chat".to_owned(), "fixme".to_owned()];
    (kernel(threads, dir.join("spaces"), declared), id.to_string())
}

fn source(kernel: &Kernel, iri: &str, scopes: &[(&str, &str)]) -> Result<Representation> {
    let capability = Capability::scoped(scopes.iter().map(|(n, a)| scope(n, a)));
    let request = Request::new(Verb::Source, Iri::parse(iri).unwrap());
    futures_executor::block_on(kernel.issue(request, &capability))
}

#[test]
fn a_file_is_read_as_its_bytes_with_the_indexed_type_and_cacheable() {
    let (kernel, id) = door_with_file("read");
    let got = source(&kernel, &format!("urn:slack:channel:fixme:file:{id}"), &[("fixme", "file:read")]).unwrap();
    assert_eq!(got.bytes, PNG);
    assert_eq!(got.repr_type.canonical(), "image/png");
    assert_eq!(got.expiry, Expiry::Never);
}

#[test]
fn a_file_asked_for_as_text_x_base64_is_planned_through_the_transreptor() {
    let (kernel, id) = door_with_file("as");
    let capability = Capability::scoped([scope("fixme", "file:read")]);
    let request = Request::new(Verb::Source, Iri::parse(&format!("urn:slack:channel:fixme:file:{id}")).unwrap())
        .with_arg("as", ArgRef::Inline(b"text/x-base64".to_vec()));
    let got = futures_executor::block_on(kernel.issue(request, &capability)).unwrap();
    assert_eq!(got.repr_type.canonical(), "text/x-base64");
    assert_eq!(got.bytes, b"iVBORw0KGgpieXRlcw==");
    assert_eq!(got.expiry, Expiry::Never);
}

#[test]
fn a_file_asked_for_as_a_type_no_transreptor_reaches_is_refused() {
    let (kernel, id) = door_with_file("nope");
    let capability = Capability::scoped([scope("fixme", "file:read")]);
    let request = Request::new(Verb::Source, Iri::parse(&format!("urn:slack:channel:fixme:file:{id}")).unwrap())
        .with_arg("as", ArgRef::Inline(b"text/x-nope".to_vec()));
    let got = futures_executor::block_on(kernel.issue(request, &capability));
    let why = format!("{:?}", got.expect_err("an unreachable type is refused, not answered as image/png"));
    assert!(why.contains("text/x-nope"), "{why}");
}

#[test]
fn the_base64_transreptor_is_lossless_from_the_binary_types_to_text_x_base64() {
    let (kernel, _) = door_with_file("meta");
    let ask = Request::new(Verb::Meta, Iri::parse("urn:slack:transrept:base64").unwrap())
        .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
    let meta = futures_executor::block_on(kernel.issue(ask, &Capability::root())).unwrap();
    let meta = String::from_utf8(meta.bytes).unwrap();
    for from in ["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf", "video/mp4", "application/octet-stream"] {
        assert!(meta.contains(from), "{from}: {meta}");
    }
    assert!(meta.contains("text/x-base64") && !meta.contains("\"lossy\":true"), "{meta}");
}

#[test]
fn the_same_bytes_in_another_channel_are_no_file() {
    let (kernel, id) = door_with_file("other");
    let err = source(&kernel, &format!("urn:slack:channel:gonk-chat:file:{id}"), &[("gonk-chat", "file:read")]);
    assert!(matches!(&err, Err(Error::NotFound(m)) if m.starts_with("no-file")), "{err:?}");
}

#[test]
fn a_malformed_address_is_bad_file() {
    let (kernel, id) = door_with_file("bad");
    let upper = format!("b3:{}", id["b3:".len()..].to_uppercase());
    for tail in ["b3:xyz", "sha:abc", upper.as_str(), "b3:"] {
        let err = source(&kernel, &format!("urn:slack:channel:fixme:file:{tail}"), &[("fixme", "file:read")]);
        assert!(matches!(&err, Err(Error::InvalidArgument { detail, .. }) if detail.starts_with("bad-file")), "{tail}: {err:?}");
    }
}

#[test]
fn reading_a_file_needs_file_read_and_nothing_else_admits_it() {
    let (kernel, id) = door_with_file("cap");
    let iri = format!("urn:slack:channel:fixme:file:{id}");
    for held in [("fixme", "read"), ("fixme", "post"), ("gonk-chat", "file:read")] {
        let err = source(&kernel, &iri, &[held]);
        assert!(matches!(err, Err(Error::Denied(_))), "{held:?}: {err:?}");
    }
}

fn delete(kernel: &Kernel, iri: &str, scopes: &[(&str, &str)]) -> Result<Representation> {
    let capability = Capability::scoped(scopes.iter().map(|(n, a)| scope(n, a)));
    let request = Request::new(Verb::Delete, Iri::parse(iri).unwrap());
    futures_executor::block_on(kernel.issue(request, &capability))
}

#[test]
fn deleting_a_file_needs_file_delete_and_nothing_else_admits_it() {
    let (kernel, id) = door_with_file("delcap");
    let iri = format!("urn:slack:channel:fixme:file:{id}");
    for held in [("fixme", "file:read"), ("fixme", "read"), ("fixme", "post"), ("fixme", "react"), ("gonk-chat", "file:delete")] {
        let err = delete(&kernel, &iri, &[held]);
        assert!(matches!(err, Err(Error::Denied(_))), "{held:?}: {err:?}");
    }
    delete(&kernel, &iri, &[("fixme", "file:delete")]).unwrap();
    let gone = source(&kernel, &iri, &[("fixme", "file:read")]);
    assert!(matches!(&gone, Err(Error::NotFound(m)) if m.starts_with("no-file")), "{gone:?}");
}

#[test]
fn file_delete_does_not_admit_reading_posting_or_the_inbox() {
    let (kernel, id) = door_with_file("delonly");
    let held = [("fixme", "file:delete")];
    let err = source(&kernel, &format!("urn:slack:channel:fixme:file:{id}"), &held);
    assert!(matches!(err, Err(Error::Denied(_))), "{err:?}");
    let err = source(&kernel, "urn:slack:channel:fixme:inbox", &held);
    assert!(matches!(err, Err(Error::Denied(_))), "{err:?}");
}

#[test]
fn a_caller_holding_only_file_read_cannot_post() {
    let (kernel, _) = door_with_file("triage");
    let capability = Capability::scoped([scope("fixme", "file:read")]);
    let request = Request::new(Verb::Sink, Iri::parse("urn:slack:channel:fixme:thread:triage").unwrap())
        .with_arg("content", ikigai_core::ArgRef::Inline(b"hello".to_vec()));
    let err = futures_executor::block_on(kernel.issue(request, &capability));
    assert!(matches!(&err, Err(Error::Denied(m)) if m.contains("urn:cap:slack:channel:fixme:post")), "{err:?}");
}

#[test]
fn the_file_resource_is_described() {
    let described = descriptions();
    let meta = described.iter().find(|m| m.resource.ends_with(":file:b3:{hex}")).unwrap();
    assert_eq!(
        meta.verbs,
        vec![
            ("source", "urn:cap:slack:channel:{name}:file:read"),
            ("delete", "urn:cap:slack:channel:{name}:file:delete"),
        ]
    );
}
