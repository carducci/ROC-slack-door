//! Review of PR #167 (ledger item 457): `FakeSlack` must answer `replies` and `history` the
//! way Slack does, or the catch-up built on it is tested against something Slack never says.

use roc_slack_door::{FakeSlack, HistoryMessage, SlackTransport};

fn said(ts: &str, thread: Option<&str>, text: &str) -> HistoryMessage {
    HistoryMessage {
        ts: ts.to_owned(),
        user: "U1".to_owned(),
        thread_ts: thread.map(str::to_owned),
        latest_reply: None,
        subtype: None,
        text: text.to_owned(),
        files: Vec::new(),
    }
}

/// The trait says the opening message comes first, then the replies in the order Slack holds
/// them (by `ts`). The fake answers in the order the test happened to `say` them.
#[test]
fn replies_answer_the_opening_message_first_then_replies_by_ts_whatever_order_they_were_said() {
    let mut slack = FakeSlack::new();
    slack.say("C1", said("1700000300.000001", Some("1700000100.000001"), "second"));
    slack.say("C1", said("1700000200.000001", Some("1700000100.000001"), "first"));
    slack.say("C1", said("1700000100.000001", None, "root"));
    let got = slack.replies("C1", "1700000100.000001", None).unwrap();
    let texts: Vec<_> = got.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["root", "first", "second"]);
}

/// Slack's cursor marks a place in the history, so a message posted between two page reads
/// does not push an already-read message onto the next page. The fake's cursor is an offset
/// into a list it rebuilds on every read, so it answers the same message twice.
#[test]
fn a_message_posted_between_pages_does_not_repeat_one_already_read() {
    let mut slack = FakeSlack::new();
    slack.set_page_size(2);
    for n in 1..=3 {
        slack.say("C1", said(&format!("1700000{n}00.000001"), None, &format!("m{n}")));
    }
    let (first, next) = slack.history("C1", "0.0", None, None).unwrap();
    let first: Vec<_> = first.iter().map(|m| m.text.clone()).collect();
    assert_eq!(first, ["m3", "m2"]);
    slack.say("C1", said("1700000900.000001", None, "m9"));
    let (second, _) = slack.history("C1", "0.0", None, next.as_deref()).unwrap();
    let second: Vec<_> = second.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(second, ["m1"]);
}
