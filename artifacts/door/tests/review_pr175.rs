//! Review of PR 175 (ledger item 483): the door's `Meta` is a contract the client routes named
//! arguments by.
//!
//! The task: every resource answers `Meta` as a JSON Description "declaring each named argument:
//! `b3`, `name` on the files sink, and any others the door reads". A client that holds a contract
//! routes only the arguments it declares, and checks a call against it. The inbox reads `match`,
//! `tuple` and `state` (it forwards the request to its intray space, which reads them), but its
//! Description declares no input at all: `delete urn:slack:channel:gonk-chat:inbox match=<ASK>`
//! through the client is checked against an empty contract, and `match` is an unknown argument.

#[path = "../src/serve.rs"]
#[allow(dead_code, unused_imports)]
mod serve;

use std::sync::{Arc, Mutex};

use ikigai_core::{ArgRef, Capability, Description, Iri, ProposedArgs, Request, Verb};
use roc_slack_door::{FakeSlack, Threads};

fn describe(name: &str, iri: &str) -> Description {
    let dir = std::env::temp_dir().join(format!("roc-door-review-pr175-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let threads = Arc::new(Mutex::new(Threads::open(&dir, "C1", FakeSlack::new()).unwrap()));
    let kernel = serve::kernel(Arc::clone(&threads), dir.join("spaces"), vec!["gonk-chat".to_owned()]);
    let ask = Request::new(Verb::Meta, Iri::parse(iri).unwrap())
        .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
    let meta = futures_executor::block_on(kernel.issue(ask, &Capability::root())).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    serde_json::from_slice(&meta.bytes)
        .unwrap_or_else(|e| panic!("{iri}: Meta is not a Description: {e}: {}", String::from_utf8_lossy(&meta.bytes)))
}

#[test]
fn the_inbox_declares_the_match_and_tuple_arguments_it_reads() {
    let inbox = describe("inbox", "urn:slack:channel:gonk-chat:inbox");
    let ask = "ASK { ?m <urn:slack:file> ?f }";
    let mut wrong = Vec::new();
    for verb in [Verb::Source, Verb::Delete] {
        let Some(action) = inbox.action_specs().into_iter().find(|action| action.verb == verb) else {
            wrong.push(format!("the inbox's contract has no {verb:?} action"));
            continue;
        };
        for call in [format!("match={ask}"), "tuple=abc".to_owned()] {
            let violations = action.check(&ProposedArgs::parse(&call));
            if !violations.is_empty() {
                wrong.push(format!("{verb:?} {call}: {violations:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "the inbox declares {:?}: {wrong:#?}", inbox.inputs);
}
