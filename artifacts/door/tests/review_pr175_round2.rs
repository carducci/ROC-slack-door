//! Review 2 of PR 175 (ledger item 483): the door's `Meta` is a contract, and the contract is
//! what both the client and the door's own kernel act on.
//!
//! The inbox forwards each request to its intray space, whose own contract is per verb: a take
//! (`Delete`) reads the tuple to take from `tuple`, `match` or `content` (an engine's
//! `delete <inbox> <id>`, or a piped id, lands in `content`; ikigai-intray ledger #877), and only a
//! read (`Source`) reads `state`. The door's flat inbox contract declares `match`, `tuple` and
//! `state` for both verbs: a take by `content` is an unknown argument, and `state=` on a take is
//! admitted and ignored.
//!
//! A declared by-value input is also one the kernel settles: a reference given to it is read,
//! under the caller's capability, and its bytes handed to the endpoint. Declaring a text sink's
//! `content` so makes the door post whatever a name reads as. Before this change the reference
//! reached the endpoint and was refused, as the file sink still refuses one (its `content` is
//! declared `reads_body`).

#[path = "../src/serve.rs"]
#[allow(dead_code, unused_imports)]
mod serve;

use std::sync::{Arc, Mutex};

use ikigai_core::{ArgRef, Capability, Description, Iri, ProposedArgs, Request, Verb};
use roc_slack_door::{Delivery, FakeSlack, Threads};

type Door = (ikigai_core::Kernel, Arc<Mutex<Threads<FakeSlack>>>, std::path::PathBuf);

fn door(name: &str) -> Door {
    let dir = std::env::temp_dir().join(format!("roc-door-review-pr175-r2-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let named = [("gonk-chat".to_owned(), "C1".to_owned())];
    let threads = Arc::new(Mutex::new(Threads::open_channels(&dir, &named, FakeSlack::new()).unwrap()));
    let kernel = serve::kernel(Arc::clone(&threads), dir.join("spaces"), vec!["gonk-chat".to_owned()]);
    (kernel, threads, dir)
}

fn inbox_take(name: &str) -> ikigai_core::ActionSpec {
    let (kernel, _, dir) = door(name);
    let ask = Request::new(Verb::Meta, Iri::parse("urn:slack:channel:gonk-chat:inbox").unwrap())
        .with_arg("as", ArgRef::Inline(b"application/json".to_vec()));
    let meta = futures_executor::block_on(kernel.issue(ask, &Capability::root())).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let inbox: Description = serde_json::from_slice(&meta.bytes)
        .unwrap_or_else(|e| panic!("the inbox's Meta is not a Description: {e}: {}", String::from_utf8_lossy(&meta.bytes)));
    inbox
        .action_specs()
        .into_iter()
        .find(|action| action.verb == Verb::Delete)
        .expect("the inbox's contract has a Delete action")
}

#[test]
fn the_inboxs_take_declares_content_the_id_a_take_by_position_carries() {
    let take = inbox_take("take-content");
    let id = "0".repeat(64);
    let violations = take.check(&ProposedArgs::parse(&format!("content={id}")));
    assert!(
        violations.is_empty(),
        "`delete urn:slack:channel:gonk-chat:inbox {id}` carries the id as `content`, which the intray \
         takes by; the inbox's take declares {:?}: {violations:?}",
        take.inputs.iter().map(|input| input.name.as_str()).collect::<Vec<_>>()
    );
}

#[test]
fn the_inboxs_take_does_not_declare_state_which_a_take_ignores() {
    let take = inbox_take("take-state");
    let violations = take.check(&ProposedArgs::parse("state=error"));
    assert!(
        !violations.is_empty(),
        "the inbox's take admits `state=error`, but the intray's take reads no `state`: it takes from \
         the live inbox, not the error stage"
    );
}

#[test]
fn a_thread_sink_given_its_text_by_reference_posts_nothing() {
    let (kernel, threads, dir) = door("text-by-reference");
    let delivery = Delivery::Message {
        key: Some("carducci-54".to_owned()),
        user: "U1".to_owned(),
        time: "1.0".to_owned(),
        text: "what a speaker said".to_owned(),
        files: Vec::new(),
    };
    serve::drop_delivery(&serve::intray(dir.join("spaces")), "gonk-chat", &delivery).unwrap();
    let request = Request::new(Verb::Sink, Iri::parse("urn:slack:channel:gonk-chat:thread:k").unwrap())
        .with_arg("content", ArgRef::Reference(Iri::parse("urn:slack:channel:gonk-chat:inbox").unwrap()));
    let answer = futures_executor::block_on(kernel.issue(request, &Capability::root()));
    let posts = threads.lock().unwrap().transport().posts().len();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        answer.is_err() && posts == 0,
        "a reference given as a thread's text was read and posted to Slack ({posts} post(s)): {answer:?}"
    );
}
