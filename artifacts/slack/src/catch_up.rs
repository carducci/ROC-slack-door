//! The catch-up: once a Socket Mode connection says `hello`, what each declared channel said
//! while the door was away, read from its history and delivered through the inbox as if it had
//! been heard live. Socket Mode keeps nothing for a door that is not connected; history does.

use std::fmt;
use std::io;

use crate::seen::{ts_at, Resume, Scan, MAX_CATCH_UP_SECS};
use crate::{
    parse_ts, Delivery, Event, HistoryMessage, Inbox, SlackFile, SlackTransport, Threads,
    TransportError,
};

/// A message said after a channel's watermark: top-level when `thread` is none, else a reply in
/// the thread that opens at `thread`.
struct Missed {
    ts: String,
    user: String,
    thread: Option<String>,
    text: String,
    files: Vec<SlackFile>,
}

/// The most messages one catch-up reads of a channel, its history and its threads' replies
/// together; the rest wait for the next connection.
pub const MAX_CATCH_UP_MESSAGES: usize = 1000;

/// Why the catch-up of a channel stopped before it was done.
#[derive(Debug)]
enum Stop {
    /// The catch-up read as many messages as one may, with missed messages left unread.
    Bound,
    Slack(TransportError),
    State(io::Error),
}

impl fmt::Display for Stop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Stop::Bound => write!(
                f,
                "it read {MAX_CATCH_UP_MESSAGES} messages; the rest are read on the next connection"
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

/// Catches up one channel, reading at most `MAX_CATCH_UP_MESSAGES` messages of it. With a resume
/// point, the older stretch the last catch-up left unread is read first; once that reaches back
/// to the watermark, the watermark moves to the top of what was read before it, and the reads
/// left go to what came after.
fn catch_up_channel<T: SlackTransport>(
    inbox: &mut Inbox,
    threads: &mut Threads<T>,
    channel: &str,
    now: u64,
    deliveries: &mut Vec<(String, Delivery)>,
) -> Result<(), Stop> {
    // Nothing older than 7 days is read: a watermark is never older than that, and a thread
    // opened in the last 7 days is found however old the watermark.
    let read_from = ts_at(now.saturating_sub(MAX_CATCH_UP_SECS));
    let mut budget = MAX_CATCH_UP_MESSAGES;
    // A scan the last catch-up left unfinished goes on below where it stopped, so history is read
    // only down to the watermark until it is done.
    let scan = inbox.scan_point(channel).cloned();
    loop {
        let Some(after) = inbox.catch_up_from(channel, now).map_err(Stop::State)? else {
            return Ok(());
        };
        let resume = inbox.resume_point(channel).cloned();
        let below = scan.is_none();
        let pass = read_back(threads, channel, &read_from, &after, resume.as_ref(), below, &mut budget);
        deliver(inbox, threads, channel, pass.missed, pass.cap.as_deref(), deliveries)?;
        inbox.set_resume_point(channel, pass.resume);
        if let Some(stop) = pass.stop {
            return Err(stop);
        }
        if pass.scan_stopped {
            let point = pass.scan_from.map(|from| Scan { from, after: after.clone() });
            inbox.set_scan_point(channel, point);
            log_scan_stopped(channel);
        }
        let Some(read_before) = resume else {
            return match scan {
                Some(scan) if budget > 0 => scan_on(inbox, threads, channel, &read_from, scan, &mut budget, deliveries),
                _ => Ok(()),
            };
        };
        // The older stretch is read back to the watermark, so everything up to the top of the
        // stretch read before it is decided on.
        inbox.hold_watermark(channel, false);
        inbox.raise_watermark(channel, &read_before.top);
        if budget == 0 {
            return Err(Stop::Bound);
        }
    }
}

/// Scans on below where the last thread scan of `channel` stopped, for threads with a reply after
/// the watermark that scan read after, and delivers those replies. The watermark is not held for
/// what the scan leaves: the replies it may find are not known yet. The scan point moves to where
/// this scan stops, and is cleared once the scan reaches `read_from`.
fn scan_on<T: SlackTransport>(
    inbox: &mut Inbox,
    threads: &mut Threads<T>,
    channel: &str,
    read_from: &str,
    scan: Scan,
    budget: &mut usize,
    deliveries: &mut Vec<(String, Delivery)>,
) -> Result<(), Stop> {
    let below = Resume { from: scan.from.clone(), top: scan.from.clone() };
    let pass = read_back(threads, channel, read_from, &scan.after, Some(&below), true, budget);
    deliver(inbox, threads, channel, pass.missed, None, deliveries)?;
    let left = pass.scan_from.is_some();
    inbox.set_scan_point(channel, pass.scan_from.map(|from| Scan { from, ..scan }));
    match pass.stop {
        Some(Stop::Bound) | None => {
            if left {
                log_scan_stopped(channel);
            }
            Ok(())
        }
        Some(stop) => Err(stop),
    }
}

/// Logs that the thread scan of `channel` stopped at the bound, in one plain line.
fn log_scan_stopped(channel: &str) {
    eprintln!(
        "roc-slack-door: the thread scan of {channel} stopped at the bound of \
         {MAX_CATCH_UP_MESSAGES} reads; the next connection scans on from there"
    );
}

/// What one read back through a channel's history, and the threads it found, came to.
struct Pass {
    /// What was said after the watermark in the top-level messages and the threads read.
    missed: Vec<Missed>,
    /// The newest time the watermark may reach, when something older than what was read is
    /// still unread.
    cap: Option<String>,
    /// Where the next catch-up reads on, when this one left missed messages unread.
    resume: Option<Resume>,
    /// The bound stopped the read of history older than the watermark: a thread opened there
    /// with a new reply is not found.
    scan_stopped: bool,
    /// Where a scan for threads goes on, when history or a thread found is left unread.
    scan_from: Option<String>,
    stop: Option<Stop>,
}

/// Reads a channel's history newest first, as Slack pages it, from before the resume point when
/// there is one, back to `read_from`, spending one of `budget` on each message read. After each
/// page, the threads it lists with a reply after the watermark `after` are read, newest first,
/// so what is left unread when the budget is spent is older than everything read. Unless `below`,
/// the read stops at the first page that reaches back to the watermark.
fn read_back<T: SlackTransport>(
    threads: &mut Threads<T>,
    channel: &str,
    read_from: &str,
    after: &str,
    resume: Option<&Resume>,
    below: bool,
    budget: &mut usize,
) -> Pass {
    let newer = |ts: &str| parse_ts(ts).is_some() && parse_ts(ts) > parse_ts(after);
    let latest = resume.map(|r| r.from.as_str());
    let mut listed: Vec<HistoryMessage> = Vec::new();
    let mut missed = Vec::new();
    // The threads found whose replies were not read, by their place in `listed`.
    let mut unread: Vec<usize> = Vec::new();
    let mut stop = None;
    // Whether history older than the oldest message listed is left unread.
    let mut more = true;
    let mut cursor: Option<String> = None;
    loop {
        let read = threads.transport_mut().history(channel, read_from, latest, cursor.as_deref());
        let (mut page, next) = match read {
            Ok(read) => read,
            Err(e) => {
                stop = Some(Stop::Slack(e));
                break;
            }
        };
        more = next.is_some() || page.len() > *budget;
        page.truncate(*budget);
        *budget -= page.len();
        let first = listed.len();
        listed.extend(page);
        for (i, root) in listed.iter().enumerate().skip(first) {
            if !root.latest_reply.as_deref().is_some_and(newer) {
                continue;
            }
            if stop.is_some() || *budget == 0 {
                unread.push(i);
                continue;
            }
            // A thread's replies are one read, taken whole.
            match threads.transport_mut().replies(channel, &root.ts, Some(after)) {
                Ok(replies) => {
                    *budget = budget.saturating_sub(replies.len());
                    missed.extend(
                        replies
                            .into_iter()
                            .filter(|m| m.ts != root.ts && newer(&m.ts) && heard(m.subtype.as_deref()))
                            .map(|m| Missed {
                                ts: m.ts,
                                user: if m.bot { String::new() } else { m.user },
                                thread: Some(root.ts.clone()),
                                text: m.text,
                                files: m.files,
                            }),
                    );
                }
                Err(e) => {
                    stop = Some(Stop::Slack(e));
                    unread.push(i);
                }
            }
        }
        if !below && listed.last().is_some_and(|m| !newer(&m.ts)) {
            more = false;
        }
        match next {
            Some(next) if more && stop.is_none() && *budget > 0 => cursor = Some(next),
            _ => break,
        }
    }

    missed.extend(listed.iter().filter(|m| newer(&m.ts) && heard(m.subtype.as_deref())).map(|m| {
        Missed {
            ts: m.ts.clone(),
            user: m.user.clone(),
            thread: None,
            text: m.text.clone(),
            files: m.files.clone(),
        }
    }));
    let oldest = listed.last().map(|m| m.ts.as_str());
    // Top-level messages after the watermark, older than all read, are left unread.
    let gap = more && oldest.map_or(true, newer);
    let scan_stopped = more && !gap;
    let slack_stopped = matches!(stop, Some(Stop::Slack(_)));
    let cap = if gap || (scan_stopped && slack_stopped) {
        Some(after.to_owned())
    } else if let Some(&i) = unread.last() {
        // A reply in the oldest thread left unread comes after its opening message.
        Some(if newer(&listed[i].ts) { listed[i].ts.clone() } else { after.to_owned() })
    } else {
        resume.map(|r| r.top.clone())
    };
    // Slack's `latest` is not inclusive: read on from the message just newer than the newest
    // thread left unread, or from the oldest message read.
    let scan_from = match unread.first() {
        Some(0) => latest.map(str::to_owned),
        Some(&i) => Some(listed[i - 1].ts.clone()),
        None if more => oldest.or(latest).map(str::to_owned),
        None => None,
    };
    let from = if gap || !unread.is_empty() { scan_from.clone() } else { None };
    let resume = from.map(|from| Resume {
        top: resume
            .map(|r| r.top.clone())
            .or_else(|| listed.first().map(|m| m.ts.clone()))
            .unwrap_or_else(|| from.clone()),
        from,
    });
    let stop = stop.or_else(|| (gap || !unread.is_empty()).then_some(Stop::Bound));
    Pass { missed, cap, resume, scan_stopped: scan_stopped && stop.is_none(), scan_from, stop }
}

/// Delivers what was missed, oldest first. The watermark moves with each one up to `cap`, when
/// there is one, and is held there: something older than the rest is still unread.
fn deliver<T: SlackTransport>(
    inbox: &mut Inbox,
    threads: &mut Threads<T>,
    channel: &str,
    mut missed: Vec<Missed>,
    cap: Option<&str>,
    deliveries: &mut Vec<(String, Delivery)>,
) -> Result<(), Stop> {
    missed.sort_by_key(|m| parse_ts(&m.ts));
    for m in missed {
        inbox.hold_watermark(channel, cap.is_some_and(|cap| parse_ts(&m.ts) > parse_ts(cap)));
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
    inbox.hold_watermark(channel, cap.is_some());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::FakeSlack;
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

    /// Says `count` top-level messages in `gonk-chat` at 14:00, a microsecond apart, numbered
    /// from `from`.
    fn say_many(threads: &mut Threads<FakeSlack>, from: u64, count: u64) {
        for n in from..from + count {
            let ts = format!("{}.{n:06}", at(14, 0));
            threads.transport_mut().say("C1", said("U1", &ts, None, &format!("m{n}")));
        }
    }

    /// The text of the message `say_many` numbered `n`.
    fn numbered(n: u64) -> String {
        format!("m{n}")
    }

    #[test]
    fn a_catch_up_reads_at_most_a_thousand_messages_and_the_next_one_the_older_rest() {
        let (mut inbox, mut threads) = door("bound");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        let watermark = inbox.watermark("C1").unwrap().to_owned();
        say_many(&mut threads, 0, MAX_CATCH_UP_MESSAGES as u64 + 5);

        // Slack answers the newest first: the first connection reads the newest 1000, delivers
        // them oldest first, and keeps the watermark short of the 5 older ones it did not read.
        let first = catch_up(&mut inbox, &mut threads, at(22, 12));
        let newest: Vec<_> = (5..1005).map(numbered).collect();
        assert_eq!(texts(&first), newest);
        assert_eq!(inbox.watermark("C1"), Some(watermark.as_str()));
        let reads = threads.transport().history_reads().len();
        assert_eq!(reads, 10 + 1, "10 pages of 100 in gonk-chat, and fixme's one");

        // A restart keeps the resume point, and the next connection reads the older rest.
        let mut inbox = reopen("bound");
        let rest = catch_up(&mut inbox, &mut threads, at(22, 20));
        assert_eq!(texts(&rest), ["m0", "m1", "m2", "m3", "m4"]);
        assert_eq!(inbox.watermark("C1"), Some(format!("{}.001004", at(14, 0)).as_str()));
        assert_eq!(inbox.resume_point("C1"), None);
    }

    #[test]
    fn a_gap_of_many_thousands_is_read_a_thousand_at_a_time_and_each_message_lands_once() {
        let (mut inbox, mut threads) = door("thousands");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        say_many(&mut threads, 0, 2500);
        let mut landed = Vec::new();
        for minute in 0..4 {
            let before = threads.transport().history_reads().len();
            landed.extend(texts(&catch_up(&mut inbox, &mut threads, at(22, minute))));
            let pages = threads.transport().history_reads().len() - before;
            // At most 10 pages of 100 in gonk-chat, and fixme's one.
            assert!(pages <= 10 + 1, "connection {minute} read {pages} pages of 100");
        }
        landed.sort();
        let mut all: Vec<_> = (0..2500).map(numbered).collect();
        all.sort();
        assert_eq!(landed, all);
        assert_eq!(inbox.watermark("C1"), Some(format!("{}.002499", at(14, 0)).as_str()));
    }

    #[test]
    fn what_was_said_after_a_bound_stop_is_read_once_the_older_rest_is() {
        let (mut inbox, mut threads) = door("after-bound");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        say_many(&mut threads, 0, 1005);
        catch_up(&mut inbox, &mut threads, at(22, 12));
        // Heard live, then the door is away again: neither moves the watermark past the 5.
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
        assert_eq!(inbox.watermark("C1"), Some(format!("{}.000000", at(13, 16)).as_str()));
        threads.transport_mut().say("C1", said("U1", &ts(23, 0), None, "said while away again"));
        let next = catch_up(&mut inbox, &mut threads, at(23, 30));
        assert_eq!(texts(&next), ["m0", "m1", "m2", "m3", "m4", "said while away again"]);
        assert_eq!(inbox.watermark("C1"), Some(ts(23, 0).as_str()));
    }

    #[test]
    fn a_thread_found_when_the_bound_is_spent_is_read_by_the_next_connection() {
        let (mut inbox, mut threads) = door("thread-at-bound");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        // An older thread with a new reply, then 999 top-level messages: the history read spends
        // the bound before the thread's replies are read.
        threads.transport_mut().say("C1", said("U1", &ts(13, 30), None, "the question"));
        threads.transport_mut().say("C1", said("U1", &ts(13, 45), Some(&ts(13, 30)), "the answer"));
        say_many(&mut threads, 0, 999);
        let first = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(first.len(), 1000);
        assert!(!texts(&first).contains(&"the answer".to_owned()));
        assert_eq!(inbox.watermark("C1"), Some(ts(13, 30).as_str()));
        let next = catch_up(&mut inbox, &mut threads, at(22, 20));
        assert_eq!(texts(&next), ["the answer"]);
        assert_eq!(inbox.watermark("C1"), Some(format!("{}.000998", at(14, 0)).as_str()));
    }

    #[test]
    fn the_thread_scan_stops_at_the_bound_and_the_watermark_moves_on() {
        let (mut inbox, mut threads) = door("scan-bound");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        // 1000 messages from before the watermark fill the bound; one was said while away.
        for n in 0..1000u64 {
            let then = format!("{}.000100", at(13, 0) - n * 60);
            threads.transport_mut().say("C1", said("U1", &then, None, "before"));
        }
        threads.transport_mut().say("C1", said("U1", &ts(14, 0), None, "missed"));
        let delivered = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(texts(&delivered), ["missed"]);
        assert_eq!(inbox.watermark("C1"), Some(ts(14, 0).as_str()));
        assert_eq!(inbox.resume_point("C1"), None);
    }

    #[test]
    fn a_scan_stopped_at_the_bound_scans_on_after_a_restart_though_the_watermark_moved() {
        let (mut inbox, mut threads) = door("scan-on");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        // A thread opened at 01:00, then 1000 messages before the watermark; while the door is
        // away, a reply in that thread and a top-level message after it.
        let slack = threads.transport_mut();
        slack.say("C1", said("U1", &ts(1, 0), None, "the question"));
        for n in 0..1000u64 {
            slack.say("C1", said("U1", &format!("{}.000100", at(13, 0) - n * 30), None, "before"));
        }
        slack.say("C1", said("U1", &ts(14, 0), Some(&ts(1, 0)), "the answer"));
        slack.say("C1", said("U1", &ts(15, 0), None, "after"));

        let first = catch_up(&mut inbox, &mut threads, at(22, 12));
        assert_eq!(texts(&first), ["after"]);
        assert_eq!(inbox.watermark("C1"), Some(ts(15, 0).as_str()));
        let scan = inbox.scan_point("C1").cloned().expect("no scan point");
        assert_eq!(scan.after, format!("{}.000000", at(13, 16)));

        let mut inbox = reopen("scan-on");
        assert_eq!(inbox.scan_point("C1"), Some(&scan));
        let next = catch_up(&mut inbox, &mut threads, at(22, 20));
        assert_eq!(texts(&next), ["the answer"]);
        assert_eq!(inbox.scan_point("C1"), None);
        assert_eq!(inbox.watermark("C1"), Some(ts(15, 0).as_str()));
        assert!(catch_up(&mut inbox, &mut threads, at(22, 30)).is_empty());
    }

    #[test]
    fn a_scan_in_progress_reads_history_only_down_to_the_watermark() {
        let (mut inbox, mut threads) = door("scan-first");
        catch_up(&mut inbox, &mut threads, at(13, 16));
        for n in 0..1100u64 {
            let then = format!("{}.000100", at(13, 0) - n * 30);
            threads.transport_mut().say("C1", said("U1", &then, None, "before"));
        }
        catch_up(&mut inbox, &mut threads, at(22, 12));
        let from = inbox.scan_point("C1").expect("no scan point").from.clone();
        threads.transport_mut().say("C1", said("U1", &ts(22, 15), None, "said while away"));
        let next = catch_up(&mut inbox, &mut threads, at(22, 20));
        assert_eq!(texts(&next), ["said while away"]);
        // One page down to the watermark, then the scan on from where it stopped, to its end.
        assert_eq!(inbox.scan_point("C1"), None);
        assert!(parse_ts(&from) < parse_ts(&ts(13, 16)));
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
