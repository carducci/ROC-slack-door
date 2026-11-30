//! Review 2 of PR #167 (ledger item 457): `FakeSlack` reads `oldest` the way Slack does, or a
//! catch-up tested against it passes on a timestamp Slack reads differently or refuses.

use roc_slack_door::{FakeSlack, HistoryMessage, SlackTransport, TransportError};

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

/// Slack reads `oldest` as a decimal number of seconds: `1700000100.5` is half a second in,
/// after `1700000100.000006`. The fake reads the fraction as a whole number of microseconds
/// (5 < 6), so it answers a message Slack would not.
#[test]
fn an_oldest_with_a_short_fraction_is_read_as_seconds() {
    let mut slack = FakeSlack::new();
    slack.say("C1", said("1700000100.000006", None, "before"));
    slack.say("C1", said("1700000100.600000", None, "after"));
    let (page, _) = slack.history("C1", "1700000100.5", None, None).unwrap();
    let texts: Vec<_> = page.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(texts, ["after"]);
}

/// Slack refuses an `oldest` that is not a timestamp (`invalid_ts_oldest`). The fake reads it
/// as 0 and answers the whole channel, so a catch-up that passes garbage passes its tests.
#[test]
fn history_refuses_an_oldest_that_is_not_a_timestamp() {
    for oldest in ["not-a-ts", "1700000100.000001x"] {
        let mut slack = FakeSlack::new();
        slack.say("C1", said("1700000100.000001", None, "m1"));
        assert!(
            matches!(slack.history("C1", oldest, None, None), Err(TransportError::Rejected(_))),
            "history answered for oldest {oldest:?}"
        );
    }
}
