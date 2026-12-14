//! Socket Mode: the door's outbound WebSocket to Slack, so the door needs no public address. It
//! opens a connection with the app-level token, acknowledges every envelope Slack sends, turns
//! the events it hears into `Event`s, and reconnects with backoff when the connection drops.
//! Nothing here prints a token or the connection's URL, which carries a ticket.

use std::io::{ErrorKind, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::Sender;
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use roc_slack_door::{Event, SlackFile};
use serde_json::{json, Value};
use tungstenite::{Message, WebSocket};

const OPEN_URL: &str = "https://slack.com/api/apps.connections.open";
const MAX_BACKOFF_SECS: u64 = 60;
/// How long the door waits for any word from Slack before it pings, and again for the answer.
/// A dead connection is given up within twice this, so that with the first backoff the new one
/// opens inside a minute.
const QUIET: Duration = Duration::from_secs(25);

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
    let stream = dial(&url, QUIET)?;
    let (mut socket, _) = tungstenite::client_tls(url.as_str(), stream)
        .map_err(|e| format!("WebSocket connect failed: {e}"))?;
    listen(&mut socket, heard, attempt)
}

/// A TCP connection to the host of `url`, on which no connect, read or write waits longer than
/// `quiet`, and no `quiet` passes with one read unfinished (see `Quiet`). Without that a connection whose other end has gone (the machine's address changed,
/// a network that drops packets) is read forever: the door stays up and hears nothing.
fn dial(url: &str, quiet: Duration) -> Result<Quiet, String> {
    let uri: tungstenite::http::Uri = url
        .parse()
        .map_err(|_| "the connection URL is not a URL".to_owned())?;
    let host = uri.host().ok_or("the connection URL names no host")?;
    let port = uri.port_u16().unwrap_or(443);
    let addresses = (host, port)
        .to_socket_addrs()
        .map_err(|e| format!("the WebSocket host did not resolve: {e}"))?;
    let mut last = "the WebSocket host has no address".to_owned();
    for address in addresses {
        match TcpStream::connect_timeout(&address, quiet) {
            Ok(stream) => {
                stream
                    .set_read_timeout(Some(quiet))
                    .and_then(|()| stream.set_write_timeout(Some(quiet)))
                    .map_err(|e| format!("the connection takes no timeout: {e}"))?;
                return Ok(Quiet::new(stream, quiet));
            }
            Err(e) => last = format!("TCP connect failed: {e}"),
        }
    }
    Err(last)
}

/// A TCP stream whose reads time out by the clock, not by the read: a read that has not returned
/// `quiet` after the stream was opened, or after its last timeout, fails with `TimedOut` even if
/// bytes keep trickling in. A timeout on each read alone never fires when each read gets a byte,
/// and the handshake or a half-sent frame would be waited on without limit. A timeout starts the
/// next wait, so `listen` sees one timeout per `quiet` without a frame however slowly bytes come.
pub struct Quiet {
    stream: TcpStream,
    quiet: Duration,
    deadline: Instant,
}

impl Quiet {
    fn new(stream: TcpStream, quiet: Duration) -> Self {
        Quiet { stream, quiet, deadline: Instant::now() + quiet }
    }

    fn timed_out(&mut self) -> std::io::Error {
        self.deadline = Instant::now() + self.quiet;
        ErrorKind::TimedOut.into()
    }
}

impl Read for Quiet {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(self.timed_out());
        }
        self.stream.set_read_timeout(Some(left))?;
        match self.stream.read(buf) {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                Err(self.timed_out())
            }
            other => other,
        }
    }
}

impl Write for Quiet {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stream.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}

/// Listens on an open connection until it drops. The stream under `socket` must time its reads
/// out (see `dial`): a read that times out is silence, not an error. After one silent wait the
/// door pings Slack; any frame at all, the pong included, is word from Slack. A second silent
/// wait in a row means nobody is there, and the connection is given up so `run` opens a new one.
fn listen<S: Read + Write>(
    socket: &mut WebSocket<S>,
    heard: &Sender<Heard>,
    attempt: &mut u32,
) -> Result<(), String> {
    let mut asked = false;
    loop {
        let message = match socket.read() {
            Ok(message) => {
                asked = false;
                message
            }
            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                if asked {
                    return Err("no word from Slack, and no answer to a ping".to_owned());
                }
                socket
                    .send(Message::Ping(Vec::new()))
                    .map_err(|e| format!("ping failed: {e}"))?;
                asked = true;
                continue;
            }
            Err(e) => return Err(format!("read failed: {e}")),
        };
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
        .timeout(QUIET)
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

    /// A WebSocket server on a local port that says `hello` and then does `then` with its side
    /// of the connection; the door's side of it, dialled with a tenth of a second of quiet.
    fn slack_that(then: impl FnOnce(WebSocket<TcpStream>) + Send + 'static) -> WebSocket<Quiet> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut server = tungstenite::accept(stream).unwrap();
            let hello = json!({ "type": "hello" }).to_string();
            server.send(Message::Text(hello)).unwrap();
            then(server);
        });
        let url = format!("ws://127.0.0.1:{port}/");
        let stream = dial(&url, Duration::from_millis(100)).unwrap();
        tungstenite::client(url.as_str(), stream).unwrap().0
    }

    #[test]
    fn a_connection_that_goes_silent_and_answers_no_ping_is_given_up() {
        // The other end stays connected and never reads, so it never answers the door's ping:
        // what a connection looks like after the machine's address changed under it.
        let mut socket = slack_that(|server| {
            thread::sleep(Duration::from_secs(3));
            drop(server);
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let began = std::time::Instant::now();
        let ended = listen(&mut socket, &tx, &mut 5);
        assert_eq!(ended, Err("no word from Slack, and no answer to a ping".to_owned()));
        assert!(began.elapsed() < Duration::from_secs(2), "given up after {:?}", began.elapsed());
        assert_eq!(rx.try_recv(), Ok(Heard::Connected));
    }

    #[test]
    fn a_quiet_connection_that_answers_the_ping_is_kept() {
        // Nothing is said for several waits, but each ping is answered; then Slack asks for a
        // reconnect, which the door hears because it never gave the connection up.
        let mut socket = slack_that(|mut server| {
            server.get_mut().set_read_timeout(Some(Duration::from_millis(20))).unwrap();
            let until = std::time::Instant::now() + Duration::from_millis(450);
            while std::time::Instant::now() < until {
                let _ = server.read(); // answers a ping with a pong
                let _ = server.flush();
            }
            let bye = json!({ "type": "disconnect" }).to_string();
            server.send(Message::Text(bye)).unwrap();
            thread::sleep(Duration::from_millis(300));
        });
        let (tx, _rx) = std::sync::mpsc::channel();
        assert_eq!(listen(&mut socket, &tx, &mut 0), Ok(()));
    }

    #[test]
    fn a_silent_connection_is_given_up_and_a_new_one_opened_within_a_minute() {
        // door-hears-silence, "The other end is gone and nothing says so": within a minute the
        // door logs the connection as lost and opens a new one. `listen` gives up no sooner than
        // two waits of quiet after the last frame (measured here at a tenth of a second), and
        // `run` then sleeps `backoff(0)` before it opens the next connection.
        let mut socket = slack_that(|server| {
            thread::sleep(Duration::from_secs(3));
            drop(server);
        });
        let (tx, _rx) = std::sync::mpsc::channel();
        let began = std::time::Instant::now();
        assert!(listen(&mut socket, &tx, &mut 0).is_err());
        assert!(began.elapsed() >= Duration::from_millis(200), "given up after {:?}", began.elapsed());
        let earliest_new_connection = QUIET * 2 + backoff(0);
        assert!(
            earliest_new_connection <= Duration::from_secs(60),
            "a silent connection is replaced {earliest_new_connection:?} after its last frame, not within a minute"
        );
    }

    /// A text frame as a server sends it (unmasked), for a test that writes it a byte at a time.
    fn text_frame(text: &str) -> Vec<u8> {
        let mut frame = vec![0x81, 126];
        frame.extend_from_slice(&(text.len() as u16).to_be_bytes());
        frame.extend_from_slice(text.as_bytes());
        frame
    }

    #[test]
    fn a_handshake_that_trickles_and_never_finishes_is_given_up() {
        // door-hears-silence: "the handshakes ... MUST time out". The other end answers the
        // upgrade a byte at a time and never finishes it; each read gets a byte inside the quiet,
        // so a timeout on each read alone never fires, and the door waits as long as it trickles.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 101 Switching Protocols\r\nX-Slow: ");
            for _ in 0..60 {
                if stream.write_all(b"a").is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        let url = format!("ws://127.0.0.1:{port}/");
        let began = std::time::Instant::now();
        let stream = dial(&url, Duration::from_millis(100)).unwrap();
        let _ = tungstenite::client_tls(url.as_str(), stream);
        assert!(began.elapsed() < Duration::from_secs(1), "the handshake ran {:?}", began.elapsed());
    }

    #[test]
    fn a_connection_that_trickles_one_frame_and_answers_no_ping_is_given_up() {
        // door-hears-silence: when the connection "has carried no frame from Slack" for the quiet
        // the door MUST ping, and after a further quiet with no frame give it up. Here no frame
        // completes and no ping is answered, but a byte arrives inside each quiet, so `listen`
        // never sees a read time out and keeps the connection until the other end drops it.
        let mut socket = slack_that(|mut server| {
            let frame = text_frame(&"x".repeat(1000));
            for byte in &frame[..64] {
                if server.get_mut().write_all(&[*byte]).is_err() {
                    break;
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
        let (tx, _rx) = std::sync::mpsc::channel();
        let began = std::time::Instant::now();
        assert!(listen(&mut socket, &tx, &mut 0).is_err());
        assert!(began.elapsed() < Duration::from_secs(1), "given up after {:?}", began.elapsed());
    }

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
