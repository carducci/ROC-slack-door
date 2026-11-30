//! Review 2 of PR #171 (ledger item 474) at 195c2f6: the thread scan's bound. The spec says the
//! door SHALL read each channel's messages after its watermark, "including replies in threads
//! opened before it", and that a catch-up reads at most 1000 messages, "the rest is read on the
//! next connection". When the 1000 are spent on history older than the watermark, the catch-up
//! keeps no point to scan on from, so the next connection spends them on the same messages, and a
//! reply in a thread opened further back is never read, on any connection.

use roc_slack_door::{catch_up, FakeSlack, HistoryMessage, Inbox, Threads};

/// 2026-11-29T13:16:00Z.
const WATERMARK: u64 = 1_795_958_160;

fn said(ts: String, thread: Option<String>, text: &str) -> HistoryMessage {
    HistoryMessage {
        ts,
        user: "U1".to_owned(),
        thread_ts: thread,
        latest_reply: None,
        subtype: None,
        text: text.to_owned(),
        files: Vec::new(),
    }
}

#[test]
fn a_reply_in_a_thread_behind_a_busy_week_lands_on_a_later_connection() {
    let dir =
        std::env::temp_dir().join(format!("roc-slack-door-review2-pr171-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let named = [("gonk-chat".to_owned(), "C1".to_owned())];
    let mut threads = Threads::open_channels(&dir, &named, FakeSlack::new()).unwrap();
    let speaking = [("gonk-chat".to_owned(), "C1".to_owned(), vec!["U1".to_owned()])];
    let mut inbox = Inbox::open_channels(&dir, "UBOT", &speaking).unwrap();
    // The first connection sets the watermark at 13:16Z and reads nothing.
    assert!(catch_up(&mut inbox, &mut threads, WATERMARK).is_empty());

    // A thread opened six days ago, then 1100 top-level messages, all before the watermark; a
    // reply in that thread while the door is away.
    let slack = threads.transport_mut();
    let root = format!("{}.000100", WATERMARK - 6 * 24 * 3600);
    slack.say("C1", said(root.clone(), None, "the question"));
    for n in 0..1100u64 {
        slack.say("C1", said(format!("{}.000100", WATERMARK - 3600 - n * 300), None, "before"));
    }
    slack.say("C1", said(format!("{}.000100", WATERMARK + 60), Some(root), "the answer"));

    let mut landed = Vec::new();
    for connection in 1..=3u64 {
        landed.extend(catch_up(&mut inbox, &mut threads, WATERMARK + connection * 600));
    }
    assert_eq!(landed.len(), 1, "the reply did not land in three connections: {landed:?}");
}
