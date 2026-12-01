//! Review of PR #174 (door-files-out), round 2: the name a posted file is shown and downloaded by.

use std::fs;
use std::path::PathBuf;

use ikigai_core::Capability;
use roc_slack_door::{
    default_post_accepts, scope, FakeSlack, Files, Objects, Outbox, Posted, Refusal, Source, ThreadError, Threads,
};

/// A door over `fixme` (C2): its threads and its outbox, under a fresh state directory.
fn door(name: &str) -> (Threads<FakeSlack>, Outbox) {
    let dir: PathBuf = std::env::temp_dir().join(format!("files-out-review-pr174-2-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let threads = Threads::open_channels(&dir, &[("fixme".to_owned(), "C2".to_owned())], FakeSlack::new()).unwrap();
    let outbox = Outbox {
        objects: Objects::open(&dir).unwrap(),
        files: Files::open(&dir).unwrap(),
        posted: Posted::open(&dir).unwrap(),
        accepts: default_post_accepts(),
    };
    (threads, outbox)
}

fn poster() -> Capability {
    Capability::scoped([scope("fixme", "file:post")])
}

/// The filename Slack is given (its `files.getUploadURLExternal` filename, and the title), when
/// the post uploaded anything.
fn shown(threads: &Threads<FakeSlack>) -> Option<String> {
    threads.transport().uploads().first().map(|up| up.title.clone())
}

/// Design D5 and spec `files`: "A name SHALL never decide the type", and the outgoing check lets
/// only images and PDF reach people. `name=` goes to Slack unchanged, extension and all, and Slack
/// takes a file's type, and the name it is downloaded as, from that filename. Bytes that begin
/// `%PDF-` pass the sniffer whatever follows, so an HTML page (or a shell script) behind the
/// signature, named `invoice.html`, is posted, shown and downloaded as HTML. The type the door
/// sniffed has to be the type the name carries: refused as `bad-name`, or posted under the
/// sniffed type's extension.
#[test]
fn a_name_whose_extension_is_not_the_sniffed_type_never_reaches_slack() {
    let polyglot = b"%PDF-1.7\n<html><body><script>document.title='run'</script></body></html>\n";
    for name in ["invoice.html", "fix.sh", "setup.exe"] {
        let (mut threads, mut outbox) = door(&format!("ext-{}", name.replace('.', "-")));
        let answer = outbox.post(&mut threads, &poster(), "fixme", "k", Source::Bytes(polyglot), Some(name), 1);
        match answer {
            Err(ThreadError::Refused(Refusal::BadName)) => assert_eq!(shown(&threads), None, "{name}: nothing uploaded"),
            Ok(_) => {
                let title = shown(&threads).expect("a post that answered uploaded the file");
                assert!(title.ends_with(".pdf"), "{name}: Slack is given {title:?} for bytes sniffed as application/pdf");
            }
            Err(other) => panic!("{name}: {other:?}"),
        }
    }
}

/// Spec `files`: "a name with ... a control character SHALL be refused with `bad-name`", so a name
/// can't disguise what it is (design D5). The check is Rust's `char::is_control`, Unicode's `Cc`
/// only; the bidirectional controls (Unicode's `Bidi_Control`, e.g. U+202E RIGHT-TO-LEFT
/// OVERRIDE) pass, and `invoice\u{202E}lmth.pdf` is shown by Slack as `invoicefdp.html`.
#[test]
fn a_name_with_a_bidirectional_control_is_bad_name() {
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDRmockup";
    for (n, name) in ["invoice\u{202E}lmth.png", "mock\u{2066}up.png", "mock\u{200F}up.png"].into_iter().enumerate() {
        let (mut threads, mut outbox) = door(&format!("bidi-{n}"));
        let answer = outbox.post(&mut threads, &poster(), "fixme", "k", Source::Bytes(png), Some(name), 1);
        assert!(matches!(answer, Err(ThreadError::Refused(Refusal::BadName))), "{name:?}: {answer:?}");
        assert_eq!(shown(&threads), None, "{name:?}: nothing uploaded");
    }
}
