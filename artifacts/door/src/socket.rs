//! Socket Mode: the door's outbound WebSocket to Slack, so the door needs no public address. It
//! opens a connection with the app-level token, acknowledges every envelope Slack sends, turns
//! the events it hears into `Event`s, and reconnects with backoff when the connection drops.
//! Nothing here prints a token or the connection's URL, which carries a ticket.

use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, SystemTime};

use roc_slack_door::{Event, SlackFile};
use serde_json::{json, Value};
use tungstenite::Message;

const OPEN_URL: &str = "https://slack.com/api/apps.connections.open";
const MAX_BACKOFF_SECS: u64 = 60;

/// What Socket Mode tells the main loop, in the order it happened, so an event is never taken
/// before the `hello` that preceded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Heard {
    /// A connection said `hello`: it works, and what was said while the door was away can be read.
    Connected,
    /// The connection dropped, or a connection could not be opened, at this time.
    Lost(SystemTime),
    /// An event Slack delivered.
    Event(Event),
}

/// Keeps a Socket Mode connection open for the life of the process, sending each `hello`, each
/// lost connection and each event heard to `heard`. It never returns; a failed connection is
/// retried after `backoff`.
pub fn run(app_token: &str, heard: &Sender<Heard>) -> ! {
    let mut attempt = 0;
    loop {
        match connect_and_listen(app_token, heard, &mut attempt) {
            Ok(()) => eprintln!("roc-slack-door: Slack asked the door to reconnect"),
            Err(why) => eprintln!("roc-slack-door: connection lost: {why}"),
        }
        // The receiver is gone only when the door is stopping; nothing to do then.
        let _ = heard.send(Heard::Lost(SystemTime::now()));
        thread::sleep(backoff(attempt));
        attempt = attempt.saturating_add(1);
    }
}

/// How long to wait before retry number `attempt`: one second, doubling, capped at a minute.
pub fn backoff(attempt: u32) -> Duration {
    let secs = 1u64.checked_shl(attempt).unwrap_or(u64::MAX);
    Duration::from_secs(secs.min(MAX_BACKOFF_SECS))
}

/// Opens one connection and listens until it drops. `attempt` is reset to zero once Slack's
/// `hello` arrives, so a connection that worked does not inherit the backoff of earlier failures.
fn connect_and_listen(
    app_token: &str,
    heard: &Sender<Heard>,
    attempt: &mut u32,
) -> Result<(), String> {
    let url = open_url(app_token)?;
    let (mut socket, _) = tungstenite::connect(url.as_str())
        .map_err(|e| format!("WebSocket connect failed: {e}"))?;
    loop {
        let message = socket.read().map_err(|e| format!("read failed: {e}"))?;
        let Message::Text(text) = message else {
            continue;
        };
        let envelope: Value =
            serde_json::from_str(&text).map_err(|e| format!("unreadable envelope: {e}"))?;
        if let Some(id) = envelope["envelope_id"].as_str() {
            let ack = json!({ "envelope_id": id }).to_string();
            socket
                .send(Message::Text(ack))
                .map_err(|e| format!("acknowledge failed: {e}"))?;
        }
        match envelope["type"].as_str() {
            Some("hello") => {
                *attempt = 0;
                // The receiver is gone only when the door is stopping; nothing to do then.
                let _ = heard.send(Heard::Connected);
            }
            Some("disconnect") => return Ok(()),
            Some("events_api") => {
                if let Some(event) = event_from(&envelope["payload"]) {
                    let _ = heard.send(Heard::Event(event));
                }
            }
            _ => {}
        }
    }
}

/// Asks Slack for a connection URL with the app-level token.
fn open_url(app_token: &str) -> Result<String, String> {
    let answer = ureq::post(OPEN_URL)
        .set("Authorization", &format!("Bearer {app_token}"))
        .call()
        .map_err(|e| format!("apps.connections.open failed: {e}"))?;
    let value: Value = answer
        .into_json()
        .map_err(|e| format!("apps.connections.open answer unreadable: {e}"))?;
    if value["ok"].as_bool() != Some(true) {
        let error = value["error"].as_str().unwrap_or("unknown_error");
        return Err(format!("apps.connections.open refused: {error}"));
    }
    value["url"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| "apps.connections.open gave no url".to_owned())
}

/// The event an `events_api` payload carries, if it is one the door hears: a message or a
/// reaction. Edits and deletions (messages with a subtype) are not heard.
fn event_from(payload: &Value) -> Option<Event> {
    let id = payload["event_id"].as_str()?.to_owned();
    let event = &payload["event"];
    let text_of = |field: &str| event[field].as_str().map(str::to_owned);
    match event["type"].as_str()? {
        "message" => {
            // A message with files is `file_share`; every other subtype (edits, deletions) is dropped.
            // A subtype that is present but null or not a string is still a subtype.
            match event.get("subtype") {
                None => {}
                Some(subtype) if subtype.as_str() == Some("file_share") => {}
                Some(_) => return None,
            }
            Some(Event::Message {
                id,
                channel: text_of("channel")?,
                user: text_of("user").unwrap_or_default(),
                ts: text_of("ts")?,
                thread: text_of("thread_ts"),
                text: text_of("text").unwrap_or_default(),
                files: files_of(event),
            })
        }
        "reaction_added" => Some(Event::Reaction {
            id,
            channel: event["item"]["channel"].as_str()?.to_owned(),
            user: text_of("user").unwrap_or_default(),
            message: event["item"]["ts"].as_str()?.to_owned(),
            name: text_of("reaction")?,
        }),
        _ => None,
    }
}

/// The files a message event carries, one entry per file. A file Slack cannot serve has no
/// private URL and keeps an empty one, to be refused as `file-unavailable`; an unreported size
/// is zero.
pub(crate) fn files_of(event: &Value) -> Vec<SlackFile> {
    let Some(files) = event["files"].as_array() else {
        return Vec::new();
    };
    files
        .iter()
        .map(|file| SlackFile {
            id: file["id"].as_str().unwrap_or_default().to_owned(),
            size: file["size"].as_u64().unwrap_or(0),
            url_private: file["url_private"].as_str().unwrap_or_default().to_owned(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_from_one_second_and_stops_at_a_minute() {
        assert_eq!(backoff(0), Duration::from_secs(1));
        assert_eq!(backoff(3), Duration::from_secs(8));
        assert_eq!(backoff(10), Duration::from_secs(60));
        assert_eq!(backoff(200), Duration::from_secs(60));
    }

    #[test]
    fn a_reply_in_a_thread_becomes_a_message_event() {
        let payload = json!({
            "event_id": "Ev1",
            "event": {
                "type": "message", "channel": "C1", "user": "U1",
                "ts": "1700000100.000001", "thread_ts": "1700000000.000001",
                "text": "Which token?"
            }
        });
        assert_eq!(
            event_from(&payload),
            Some(Event::Message {
                id: "Ev1".to_owned(),
                channel: "C1".to_owned(),
                user: "U1".to_owned(),
                ts: "1700000100.000001".to_owned(),
                thread: Some("1700000000.000001".to_owned()),
                text: "Which token?".to_owned(),
                files: Vec::new(),
            })
        );
    }

    #[test]
    fn a_bot_message_has_no_user_and_an_edit_is_not_heard() {
        let bot = json!({ "event_id": "Ev2", "event": {
            "type": "message", "channel": "C1", "bot_id": "B1", "ts": "1.0", "text": "x" } });
        assert!(matches!(event_from(&bot), Some(Event::Message { ref user, .. }) if user.is_empty()));
        let edit = json!({ "event_id": "Ev3", "event": {
            "type": "message", "subtype": "message_changed", "channel": "C1", "ts": "1.0" } });
        assert_eq!(event_from(&edit), None);
    }

    #[test]
    fn a_subtype_that_is_null_or_not_a_string_is_still_not_heard() {
        for subtype in [Value::Null, json!(5), json!({ "name": "message_changed" })] {
            let odd = json!({ "event_id": "Ev4", "event": {
                "type": "message", "subtype": subtype, "channel": "C1", "user": "U1",
                "ts": "1.0", "text": "x" } });
            assert_eq!(event_from(&odd), None, "subtype {subtype} was heard");
        }
    }

    #[test]
    fn a_file_slack_cannot_serve_is_still_one_of_the_messages_files() {
        // A deleted file is a tombstone with only an id; a file over a free plan's limit is
        // `hidden_by_limit`. The spec wants one entry per file, refused as `file-unavailable`.
        let payload = json!({ "event_id": "Ev5", "event": {
            "type": "message", "subtype": "file_share", "channel": "C1", "user": "U1",
            "ts": "1700000200.000100", "text": "two shots",
            "files": [
                { "id": "F1", "mode": "tombstone" },
                { "id": "F2", "mode": "hidden_by_limit" },
                { "id": "F3", "size": 10,
                  "url_private": "https://files.slack.com/files-pri/T1-F3/a.png" }
            ] } });
        let Some(Event::Message { files, .. }) = event_from(&payload) else {
            panic!("the file_share message was not heard");
        };
        assert_eq!(files.len(), 3, "a file was dropped without a trace: {files:?}");
    }

    #[test]
    fn a_file_share_carries_each_files_id_size_and_private_url() {
        let payload: Value = serde_json::from_str(include_str!("../fixtures/file_share.json"))
            .expect("the recorded event is JSON");
        assert_eq!(
            event_from(&payload),
            Some(Event::Message {
                id: "Ev0FILE0001".to_owned(),
                channel: "C0FIXME001".to_owned(),
                user: "U0DAVID001".to_owned(),
                ts: "1700000200.000100".to_owned(),
                thread: None,
                text: "cosmetic: the save button overlaps the footer".to_owned(),
                files: vec![SlackFile {
                    id: "F0SHOT0001".to_owned(),
                    size: 48213,
                    url_private:
                        "https://files.slack.com/files-pri/T0TEAM001-F0SHOT0001/screenshot.png"
                            .to_owned(),
                }],
            })
        );
    }

    #[test]
    fn an_executable_a_file_share_claims_is_a_png_is_refused_by_its_bytes() {
        // The recorded event says `image/png`; the bytes Slack serves are an ELF header.
        // The door trusts the bytes, never the claimed type (design: type spoofing).
        use roc_slack_door::{Accepts, Delivery, FakeSlack, Inbox, Threads};
        let payload: Value = serde_json::from_str(include_str!("../fixtures/file_share.json"))
            .expect("the recorded event is JSON");
        let Some(event @ Event::Message { .. }) = event_from(&payload) else {
            panic!("the file_share message was not heard");
        };
        let Event::Message { files, .. } = &event else { unreachable!() };
        let elf: &[u8] = b"\x7fELF\x02\x01\x01\0 an executable";
        let dir = std::env::temp_dir().join(format!("socket-spoof-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let named = [("fixme".to_owned(), "C0FIXME001".to_owned())];
        let mut transport = FakeSlack::new();
        transport.serve_file(&files[0].url_private, elf);
        let mut threads = Threads::open_channels(&dir, &named, transport).unwrap();
        let speaking = [("fixme".to_owned(), "C0FIXME001".to_owned(), vec!["U0DAVID001".to_owned()])];
        let mut inbox = Inbox::open_channels(&dir, "", &speaking).unwrap();
        inbox.accept_files("fixme", Accepts { types: vec!["image/png".into()], max_bytes: 100_000 });
        let delivered = inbox.deliver_to(event, &mut threads).unwrap();
        let Some((_, Delivery::Message { files, .. })) = delivered else {
            panic!("the post did not land: {delivered:?}");
        };
        assert_eq!(files, vec!["file-type-refused".to_owned()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_reaction_becomes_a_reaction_event_on_the_reacted_message() {
        let payload = json!({
            "event_id": "Ev4",
            "event": {
                "type": "reaction_added", "user": "U1", "reaction": "+1",
                "item": { "type": "message", "channel": "C1", "ts": "1700000000.000001" }
            }
        });
        assert_eq!(
            event_from(&payload),
            Some(Event::Reaction {
                id: "Ev4".to_owned(),
                channel: "C1".to_owned(),
                user: "U1".to_owned(),
                message: "1700000000.000001".to_owned(),
                name: "+1".to_owned(),
            })
        );
    }
}
