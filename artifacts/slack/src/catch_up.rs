//! The catch-up: once a Socket Mode connection says `hello`, what each declared channel said
//! while the door was away, read from its history and delivered through the inbox as if it had
//! been heard live. Socket Mode keeps nothing for a door that is not connected; history does.

use std::fmt;
use std::io;

use crate::seen::{ts_at, MAX_CATCH_UP_SECS};
use crate::{parse_ts, Delivery, Event, Inbox, SlackFile, SlackTransport, Threads, TransportError};

/// A message said after a channel's watermark: top-level when `thread` is none, else a reply in
/// the thread that opens at `thread`.
struct Missed {
    ts: String,
    user: String,
    thread: Option<String>,
    text: String,
    files: Vec<SlackFile>,
}

/// The most messages one catch-up takes from a channel; the rest wait for the next connection.
pub const MAX_CATCH_UP_MESSAGES: usize = 1000;

/// Why the catch-up of a channel stopped before it was done.
#[derive(Debug)]
enum Stop {
    /// The channel had more missed messages than one catch-up takes.
    Bound,
    Slack(TransportError),
    State(io::Error),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stop::Bound => write!(
                f,
                "it took {MAX_CATCH_UP_MESSAGES} messages; the rest are read on the next connection"
            ),
            Stop::Slack(TransportError::RateLimited { retry_after_secs }) => {
                write!(f, "Slack is throttling the door (retry after {retry_after_secs}s)")
            }
            Stop::Slack(TransportError::Unavailable(why)) => write!(f, "Slack is unreachable: {why}"),
            Stop::Slack(TransportError::Rejected(why)) => write!(f, "Slack refused: {why}"),
            Stop::State(e) => write!(f, "the state directory failed: {e}"),
        }
    }
}

/// Whether a message of this subtype is delivered, as `socket.rs` decides for a live one: a
/// plain message, or one that shares files.
fn heard(subtype: Option<&str>) -> bool {
    matches!(subtype, None | Some("file_share"))
}

/// Catches up every declared channel for a connection made at `now` (Unix seconds), and returns
/// what it delivered, each with the name of the channel whose inbox it belongs to, oldest first
/// within a channel. A channel whose catch-up stops is logged, and the others still run.
pub fn catch_up<T: SlackTransport>(
    inbox: &mut Inbox,
    threads: &mut Threads<T>,
    now: u64,
) -> Vec<(String, Delivery)> {
    let mut deliveries = Vec::new();
    for channel in inbox.channel_ids() {
        inbox.hold_watermark(&channel, false);
        if let Err(why) = catch_up_channel(inbox, threads, &channel, now, &mut deliveries) {
            // The watermark stays at the last message delivered until the next connection's
            // catch-up reads on from it.
            inbox.hold_watermark(&channel, true);
            eprintln!("roc-slack-door: the catch-up of {channel} stopped: {why}");
        }
        if let Err(e) = inbox.save_watermarks() {
            eprintln!("roc-slack-door: the watermark of {channel} could not be saved: {e}");
        }
    }
    deliveries
}

/// Catches up one channel: its top-level messages after the watermark, and the replies after it
/// in each thread with a reply after it, from a read of history 7 days further back, so a thread
/// opened before the watermark is found.
fn catch_up_channel<T: SlackTransport>(
    inbox: &mut Inbox,
    threads: &mut Threads<T>,
    channel: &str,
    now: u64,
    deliveries: &mut Vec<(String, Delivery)>,
) -> Result<(), Stop> {
    let Some(after) = inbox.catch_up_from(channel, now).map_err(Stop::State)? else {
        return Ok(());
    };
    // Nothing older than 7 days is read: a watermark is never older than that, and a thread
    // opened in the last 7 days is found however old the watermark.
    let read_from = ts_at(now.saturating_sub(MAX_CATCH_UP_SECS));
    let mut budget = MAX_CATCH_UP_MESSAGES;
    let newer = |ts: &str| parse_ts(ts).is_some() && parse_ts(ts) > parse_ts(&after);

    let mut listed = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let transport = threads.transport_mut();
        let (page, next) =
            transport.history(channel, &read_from, None, cursor.as_deref()).map_err(Stop::Slack)?;
        // Pages come newest first: once one reaches back to the watermark, at most 1000 messages
        // are read. Before that, every message read is missed, and the oldest are delivered first.
        let behind = page.iter().any(|m| !newer(&m.ts));
        listed.extend(page);
        match next {
            Some(next) if !(behind && listed.len() >= MAX_CATCH_UP_MESSAGES) => cursor = Some(next),
            _ => break,
        }
    }

    let mut missed: Vec<Missed> = listed
        .iter()
        .filter(|m| newer(&m.ts) && heard(m.subtype.as_deref()))
        .map(|m| Missed {
            ts: m.ts.clone(),
            user: m.user.clone(),
            thread: None,
            text: m.text.clone(),
            files: m.files.clone(),
        })
        .collect();
    let mut roots: Vec<String> = listed
        .iter()
        .filter(|m| m.latest_reply.as_deref().is_some_and(newer))
        .map(|m| m.ts.clone())
        .collect();
    roots.sort_by_key(|ts| parse_ts(ts));

    for root in roots {
        // Every reply in a thread comes after its opening message, so what is older than this
        // one is all known: deliver it before reading on.
        deliver_through(inbox, threads, channel, &mut missed, Some(&root), &mut budget, deliveries)?;
        let replies = threads.transport_mut().replies(channel, &root, Some(&after));
        missed.extend(
            replies
                .map_err(Stop::Slack)?
                .into_iter()
                .filter(|m| m.ts != root && newer(&m.ts) && heard(m.subtype.as_deref()))
                .map(|m| Missed {
                    ts: m.ts,
                    user: if m.bot { String::new() } else { m.user },
                    thread: Some(root.clone()),
                    text: m.text,
                    files: m.files,
                }),
        );
    }
    deliver_through(inbox, threads, channel, &mut missed, None, &mut budget, deliveries)
}

/// Delivers, oldest first, each missed message no newer than `through` (all of them with none),
/// and takes it from `missed`. Each one spends one of `budget`; one due when it is spent stops
/// the catch-up, so the next connection reads on from the last one delivered.
fn deliver_through<T: SlackTransport>(
    inbox: &mut Inbox,
    threads: &mut Threads<T>,
    channel: &str,
    missed: &mut Vec<Missed>,
    through: Option<&str>,
    budget: &mut usize,
    deliveries: &mut Vec<(String, Delivery)>,
) -> Result<(), Stop> {
    missed.sort_by_key(|m| parse_ts(&m.ts));
    let due = through.map_or(missed.len(), |through| {
        missed.partition_point(|m| parse_ts(&m.ts) <= parse_ts(through))
    });
    let taken = due.min(*budget);
    *budget -= taken;
    for m in missed.drain(..taken) {
        let event = Event::Message {
            id: format!("catchup:{channel}:{}", m.ts),
            channel: channel.to_owned(),
            user: m.user,
            ts: m.ts,
            thread: m.thread,
            text: m.text,
            files: m.files,
        };
        deliveries.extend(inbox.deliver_to(event, threads).map_err(Stop::State)?);
    }
    if taken < due {
        return Err(Stop::Bound);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FakeSlack, HistoryMessage};
    use ikigai_core::Capability;
    use std::path::PathBuf;

    /// 2026-11-29T00:00:00Z, the day Tamariz was offline.
    const DAY: u64 = 1_795_910_400;

    /// The time `h`:`m` on `DAY`, in Unix seconds.
    fn at(h: u64, m: u64) -> u64 {
        DAY + h * 3600 + m * 60
    }

    /// The time `h`:`m` on `DAY`, as a Slack timestamp.
    fn ts(h: u64, m: u64) -> String {
        format!("{}.000100", at(h, m))
    }

    /// Two declared channels, `gonk-chat` (C1, speaker U1) and `fixme` (C2, speaker U2), in a
    /// fresh state directory.
    fn door(name: &str) -> (Inbox, Threads<FakeSlack>) {
        let _ = std::fs::remove_dir_all(state_dir(name));
        let named = [("gonk-chat".to_owned(), "C1".to_owned()), ("fixme".to_owned(), "C2".to_owned())];
        let threads = Threads::open_channels(&state_dir(name), &named, FakeSlack::new()).unwrap();
        (reopen(name), threads)
    }

    fn state_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("roc-slack-door-catchup-{name}-{}", std::process::id()))
    }

    /// The inbox of `door(name)` as a restart opens it, with what was saved.
    fn reopen(name: &str) -> Inbox {
        let speaking = [
            ("gonk-chat".to_owned(), "C1".to_owned(), vec!["U1".to_owned()]),
            ("fixme".to_owned(), "C2".to_owned(), vec!["U2".to_owned()]),
        ];
        Inbox::open_channels(&state_dir(name), "UBOT", &speaking).unwrap()
    }

    /// A message by `user` at `ts`, a reply in `thread` when one is given.
    fn said(user: &str, ts: &str, thread: Option<&str>, text: &str) -> HistoryMessage {
        HistoryMessage {
            ts: ts.to_owned(),
            user: user.to_owned(),
            thread_ts: thread.map(str::to_owned),
            latest_reply: None,
            subtype: None,
            text: text.to_owned(),
            files: Vec::new(),
        }
    }

    fn texts(deliveries: &[(String, Delivery)]) -> Vec<String> {
        deliveries
            .iter()
            .map(|(_, d)| match d {
                Delivery::Message { text, .. } => text.clone(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn david_posts_while_the_door_is_away() {
        let (mut inbox, mut threads) = door("david-posts");
        assert!(catch_up(&mut inbox, &mut threads, at(13, 16)).is_empty());
        let text = "bug: the save button overlaps the footer";
        threads.transport_mut().say("C2", said("U2", &ts(15, 0), None, text));
        let delivered = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(
            delivered,
            [(
                "fixme".to_owned(),
                Delivery::Message {
                    key: Some(format!("m-{}-000100", at(15, 0))),
                    user: "U2".to_owned(),
                    time: "2026-11-29T15:00:00Z".to_owned(),
                    text: text.to_owned(),
                    files: Vec::new(),
                }
            )]
        );
        assert_eq!(inbox.watermark("C2"), Some(ts(15, 0).as_str()));
    }

    #[test]
    fn a_reply_in_an_older_thread_while_the_door_is_away() {
        let (mut inbox, mut threads) = door("older-thread");
        let two_days_ago = format!("{}.000100", at(13, 0) - 2 * 24 * 3600);
        threads.transport_mut().answer_next_post(&two_days_ago);
        threads.write_in(&Capability::root(), "gonk-chat", "carducci-54", "Blocked on a token").unwrap();
        catch_up(&mut inbox, &mut threads, at(13, 16));
        let reply = said("U1", &ts(14, 0), Some(&two_days_ago), "Use the fine-grained token");
        threads.transport_mut().say("C1", reply);
        let delivered = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(delivered.len(), 1, "{delivered:?}");
        let (channel, Delivery::Message { key, text, .. }) = &delivered[0] else {
            panic!("not a message: {delivered:?}");
        };
        assert_eq!(channel, "gonk-chat");
        assert_eq!(key.as_deref(), Some("carducci-54"));
        assert_eq!(text, "Use the fine-grained token");
    }

    #[test]
    fn what_was_missed_lands_oldest_first_and_what_came_before_does_not() {
        let (mut inbox, mut threads) = door("oldest-first");
        threads.transport_mut().say("C1", said("U1", &ts(12, 0), None, "before"));
        catch_up(&mut inbox, &mut threads, at(13, 16));
        let slack = threads.transport_mut();
        slack.say("C1", said("U1", &ts(14, 0), None, "first"));
        slack.say("C1", said("U1", &ts(16, 0), None, "third"));
        slack.say("C1", said("U1", &ts(15, 0), Some(&ts(12, 0)), "second, a reply"));
        slack.say("C1", said("U1", &ts(17, 0), Some(&ts(14, 0)), "fourth, a reply"));
        let delivered = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(texts(&delivered), ["first", "second, a reply", "third", "fourth, a reply"]);
        assert_eq!(inbox.watermark("C1"), Some(ts(17, 0).as_str()));
    }

    #[test]
    fn a_message_with_a_subtype_other_than_file_share_is_not_delivered() {
        let (mut inbox, mut threads) = door("subtype");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        let mut joined = said("U1", &ts(14, 0), None, "<@U1> has joined the channel");
        joined.subtype = Some("channel_join".to_owned());
        let mut shot = said("U1", &ts(15, 0), None, "a screenshot");
        shot.subtype = Some("file_share".to_owned());
        threads.transport_mut().say("C1", joined);
        threads.transport_mut().say("C1", shot);
        let delivered = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(texts(&delivered), ["a screenshot"]);
    }

    #[test]
    fn a_stranger_and_the_doors_own_posts_are_read_but_not_delivered() {
        let (mut inbox, mut threads) = door("strangers");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        threads.transport_mut().say("C1", said("U9", &ts(14, 0), None, "a stranger"));
        threads.transport_mut().answer_next_post(&ts(15, 0));
        threads.write_in(&Capability::root(), "gonk-chat", "k", "the door").unwrap();
        assert!(catch_up(&mut inbox, &mut threads, at(22, 12)).is_empty());
    }

    #[test]
    fn the_first_start_reads_no_past() {
        let (mut inbox, mut threads) = door("first-start");
        for day in 1..=365 {
            let then = format!("{}.000100", at(12, 0) - day * 24 * 3600);
            threads.transport_mut().say("C2", said("U2", &then, None, "from the past"));
        }
        threads.transport_mut().say("C2", said("U2", &ts(13, 0), None, "this morning"));
        assert!(catch_up(&mut inbox, &mut threads, at(22, 12)).is_empty());
        assert_eq!(inbox.watermark("C2"), Some(format!("{}.000000", at(22, 12)).as_str()));
        assert!(threads.transport().history_reads().is_empty(), "the first start read history");
    }

    #[test]
    fn a_door_that_was_off_for_a_month_reads_only_the_last_seven_days() {
        let (mut inbox, mut threads) = door("month-off");
        let now = at(22, 12);
        let days_ago = |days: u64| format!("{}.000100", now - days * 24 * 3600);
        catch_up(&mut inbox, &mut threads, now - 30 * 24 * 3600);
        for days in [20, 10, 3] {
            threads.transport_mut().say("C1", said("U1", &days_ago(days), None, &format!("{days} days ago")));
        }
        let delivered = catch_up(&mut inbox, &mut threads, now);
        assert_eq!(texts(&delivered), ["3 days ago"]);
        let seven_days_ago = format!("{}.000000", now - 7 * 24 * 3600);
        for oldest in threads.transport().history_reads() {
            assert!(parse_ts(oldest) >= parse_ts(&seven_days_ago), "read from {oldest}");
        }
    }

    #[test]
    fn a_catch_up_takes_at_most_a_thousand_messages_and_the_next_one_the_rest() {
        let (mut inbox, mut threads) = door("bound");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        let missed = MAX_CATCH_UP_MESSAGES as u64 + 5;
        for n in 0..missed {
            let ts = format!("{}.{n:06}", at(14, 0));
            threads.transport_mut().say("C1", said("U1", &ts, None, &format!("m{n}")));
        }
        let first = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(first.len(), MAX_CATCH_UP_MESSAGES);
        assert_eq!(texts(&first).last().map(String::as_str), Some("m999"));
        assert_eq!(inbox.watermark("C1"), Some(format!("{}.000999", at(14, 0)).as_str()));
        let rest = catch_up(&mut inbox, &mut threads, at(22, 20));
        assert_eq!(texts(&rest), ["m1000", "m1001", "m1002", "m1003", "m1004"]);
    }

    /// Two missed top-level messages in `gonk-chat`, the second opening a thread with three
    /// missed replies.
    fn five_missed(threads: &mut Threads<FakeSlack>) {
        let slack = threads.transport_mut();
        slack.say("C1", said("U1", &ts(14, 0), None, "one"));
        slack.say("C1", said("U1", &ts(14, 30), None, "two"));
        slack.say("C1", said("U1", &ts(15, 0), Some(&ts(14, 30)), "three"));
        slack.say("C1", said("U1", &ts(15, 30), Some(&ts(14, 30)), "four"));
        slack.say("C1", said("U1", &ts(16, 0), Some(&ts(14, 30)), "five"));
    }

    #[test]
    fn a_throttled_catch_up_resumes_on_the_next_connection() {
        let (mut inbox, mut threads) = door("throttled");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        five_missed(&mut threads);
        // The history read answers; the read of the thread's replies is throttled.
        threads.transport_mut().rate_limit_read_after(1, 30);
        let first = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(texts(&first), ["one", "two"]);
        assert_eq!(inbox.watermark("C1"), Some(ts(14, 30).as_str()));

        // A message heard live before the next connection does not move the watermark past
        // what the catch-up missed.
        threads.transport_mut().feed(Event::Message {
            id: "Ev1".to_owned(),
            channel: "C1".to_owned(),
            user: "U1".to_owned(),
            ts: ts(22, 13),
            thread: None,
            text: "heard live".to_owned(),
            files: Vec::new(),
        });
        for event in threads.transport_mut().take_events() {
            assert!(inbox.deliver_to(event, &mut threads).unwrap().is_some());
        }
        inbox.save_watermarks().unwrap();
        assert_eq!(reopen("throttled").watermark("C1"), Some(ts(14, 30).as_str()));

        let rest = catch_up(&mut inbox, &mut threads, at(22, 20));
        assert_eq!(texts(&rest), ["three", "four", "five"]);
        assert_eq!(inbox.watermark("C1"), Some(ts(22, 13).as_str()));
    }

    #[test]
    fn an_unreachable_slack_delivers_nothing_and_the_next_connection_everything() {
        let (mut inbox, mut threads) = door("unreachable");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        five_missed(&mut threads);
        threads.transport_mut().fail_next(TransportError::Unavailable("dns error".to_owned()));
        assert!(catch_up(&mut inbox, &mut threads, at(22, 12)).is_empty());
        assert_eq!(inbox.watermark("C1"), Some(format!("{}.000000", at(13, 16)).as_str()));
        let all = catch_up(&mut inbox, &mut threads, at(22, 20));
        assert_eq!(texts(&all), ["one", "two", "three", "four", "five"]);
    }

    #[test]
    fn a_message_heard_live_is_not_delivered_again_by_the_catch_up() {
        let (mut inbox, mut threads) = door("heard-live");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        threads.transport_mut().feed(Event::Message {
            id: "Ev1".to_owned(),
            channel: "C1".to_owned(),
            user: "U1".to_owned(),
            ts: ts(14, 0),
            thread: None,
            text: "heard live".to_owned(),
            files: Vec::new(),
        });
        for event in threads.transport_mut().take_events() {
            assert!(inbox.deliver_to(event, &mut threads).unwrap().is_some());
        }
        // The door stops before the watermark is saved: it restarts at 13:16 and reads 14:00 again.
        let mut inbox = reopen("heard-live");
        assert_eq!(inbox.watermark("C1"), Some(ts(13, 16).replace(".000100", ".000000").as_str()));
        assert!(catch_up(&mut inbox, &mut threads, at(22, 12)).is_empty());
    }
}
