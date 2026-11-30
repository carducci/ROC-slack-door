//! Review of PR #171 (ledger item 474): the catch-up's bound. The spec says a catch-up SHALL read
//! at most 1000 messages per channel, and the design reads `conversations.history` "following
//! `next_cursor`, at most 1000 messages". The catch-up pages through all 7 days of a channel on
//! every connection, however recent its watermark.

use roc_slack_door::{catch_up, FakeSlack, HistoryMessage, Inbox, Threads};

/// 2026-11-29T13:16:00Z.
const WATERMARK: u64 = 1_795_958_160;

fn said(ts: String, text: &str) -> HistoryMessage {
    HistoryMessage {
        ts,
        user: "U1".to_owned(),
        thread_ts: None,
        latest_reply: None,
        subtype: None,
        text: text.to_owned(),
        files: Vec::new(),
    }
}

#[test]
fn a_catch_up_reads_at_most_a_thousand_messages_of_a_channel() {
    let dir = std::env::temp_dir().join(format!("roc-slack-door-review-pr171-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let named = [("gonk-chat".to_owned(), "C1".to_owned())];
    let mut threads = Threads::open_channels(&dir, &named, FakeSlack::new()).unwrap();
    let speaking = [("gonk-chat".to_owned(), "C1".to_owned(), vec!["U1".to_owned()])];
    let mut inbox = Inbox::open_channels(&dir, "UBOT", &speaking).unwrap();
    // The first connection sets the watermark at 13:16Z and reads nothing.
    assert!(catch_up(&mut inbox, &mut threads, WATERMARK).is_empty());

    // 1500 messages from the six days before the watermark, all already behind it, and one said
    // while the door was away for ten minutes.
    let slack = threads.transport_mut();
    slack.set_page_size(200);
    for n in 0..1500u64 {
        slack.say("C1", said(format!("{}.000100", WATERMARK - 3600 - n * 300), "before"));
    }
    slack.say("C1", said(format!("{}.000100", WATERMARK + 60), "missed"));

    let delivered = catch_up(&mut inbox, &mut threads, WATERMARK + 600);
    assert_eq!(delivered.len(), 1);
    // A page holds 200 messages, so more than 5 reads is more than 1000 messages read.
    let reads = threads.transport().history_reads().len();
    assert!(reads <= 5, "the catch-up read {reads} pages of 200 messages, more than 1000");
}
