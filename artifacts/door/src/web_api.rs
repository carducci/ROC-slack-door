//! The Slack Web API over HTTPS, behind `SlackTransport`. Every call is a POST with a JSON body,
//! authorised by the bot token in the `Authorization` header. The token is never put in an
//! error or a log line: errors carry only what Slack answered.

use std::io::Read;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use roc_slack_door::{Event, HistoryMessage, Message, SlackTransport, TransportError};
use serde_json::{json, Value};

const BASE_URL: &str = "https://slack.com/api";
const TIMEOUT: Duration = Duration::from_secs(20);

/// The Web API, speaking as the door's bot, and the events its Socket Mode connection sends.
pub struct WebApi {
    agent: ureq::Agent,
    base_url: String,
    token: String,
    events: Receiver<Event>,
}

impl WebApi {
    pub fn new(bot_token: &str, events: Receiver<Event>) -> Self {
        WebApi {
            agent: ureq::AgentBuilder::new().timeout(TIMEOUT).build(),
            base_url: BASE_URL.to_owned(),
            token: bot_token.to_owned(),
            events,
        }
    }

    /// One Web API method. Slack answers HTTP 200 with `ok`; a false `ok` is a refusal with the
    /// error Slack gave. HTTP 429 is a rate limit and 5xx an outage; both are transient.
    fn call(&self, method: &str, body: Value) -> Result<Value, TransportError> {
        let url = format!("{}/{method}", self.base_url);
        let response = self
            .agent
            .post(&url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_json(body);
        answered(response)
    }

    /// One Web API read method, with its arguments as the query string. `conversations.replies`
    /// is called this way because a JSON body answered `invalid_arguments` on the live door
    /// (ikigai-slack#38); the cause is inferred from that answer and not yet confirmed by Slack's
    /// own docs.
    fn call_get(&self, method: &str, query: &[(&str, &str)]) -> Result<Value, TransportError> {
        let url = format!("{}/{method}", self.base_url);
        let mut request = self
            .agent
            .get(&url)
            .set("Authorization", &format!("Bearer {}", self.token));
        for (name, value) in query {
            request = request.query(name, value);
        }
        answered(request.call())
    }
}

/// Reads one HTTP answer from a Web API call: its JSON when Slack said ok, its error otherwise.
fn answered(response: Result<ureq::Response, ureq::Error>) -> Result<Value, TransportError> {
    let response = refused(response)?;
    let value: Value = response
        .into_json()
        .map_err(|e| TransportError::Unavailable(format!("unreadable answer: {e}")))?;
    answer(value)
}

/// The response to a request Slack answered with success, or why it did not.
fn refused(response: Result<ureq::Response, ureq::Error>) -> Result<ureq::Response, TransportError> {
    match response {
            Ok(response) => Ok(response),
            Err(ureq::Error::Status(429, response)) => Err(TransportError::RateLimited {
                retry_after_secs: response
                    .header("Retry-After")
                    .and_then(|secs| secs.parse().ok())
                    .unwrap_or(1),
            }),
            Err(ureq::Error::Status(code, _)) if code >= 500 => {
                Err(TransportError::Unavailable(format!("HTTP {code}")))
            }
            Err(ureq::Error::Status(code, _)) => {
                Err(TransportError::Rejected(format!("HTTP {code}")))
            }
            Err(ureq::Error::Transport(transport)) => {
                Err(TransportError::Unavailable(transport.to_string()))
            }
    }
}

/// Reads Slack's `ok` answer: the value when it is true, Slack's error when it is false.
fn answer(value: Value) -> Result<Value, TransportError> {
    if value["ok"].as_bool() == Some(true) {
        Ok(value)
    } else {
        let error = value["error"].as_str().unwrap_or("unknown_error");
        Err(TransportError::Rejected(error.to_owned()))
    }
}

/// A message from `conversations.replies`. A message from a bot has a `bot_id` and no `user`.
fn message_from(value: &Value) -> Option<Message> {
    let ts = value["ts"].as_str()?.to_owned();
    let text = value["text"].as_str().unwrap_or_default().to_owned();
    let (user, bot) = match value["user"].as_str() {
        Some(user) => (user.to_owned(), false),
        None => (value["bot_id"].as_str()?.to_owned(), true),
    };
    Some(Message { ts, user, bot, text, subtype: None, files: Vec::new() })
}

/// Treats an answer that already says the work is done as success, so a repeated reaction or
/// removal changes nothing and does not fail.
fn already_done(result: Result<Value, TransportError>, done: &str) -> Result<(), TransportError> {
    match result {
        Ok(_) => Ok(()),
        Err(TransportError::Rejected(why)) if why == done => Ok(()),
        Err(other) => Err(other),
    }
}

impl SlackTransport for WebApi {
    fn post(
        &mut self,
        channel: &str,
        thread: Option<&str>,
        text: &str,
    ) -> Result<String, TransportError> {
        let mut body = json!({ "channel": channel, "text": text });
        if let Some(thread) = thread {
            body["thread_ts"] = json!(thread);
        }
        let value = self.call("chat.postMessage", body)?;
        value["ts"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| TransportError::Unavailable("no timestamp in the answer".to_owned()))
    }

    fn react(
        &mut self,
        channel: &str,
        message: &str,
        name: &str,
        add: bool,
    ) -> Result<(), TransportError> {
        let body = json!({ "channel": channel, "timestamp": message, "name": name });
        if add {
            already_done(self.call("reactions.add", body), "already_reacted")
        } else {
            already_done(self.call("reactions.remove", body), "no_reaction")
        }
    }

    fn replies(
        &mut self,
        channel: &str,
        root: &str,
        oldest: Option<&str>,
    ) -> Result<Vec<Message>, TransportError> {
        let mut query = vec![("channel", channel), ("ts", root)];
        if let Some(oldest) = oldest {
            query.push(("oldest", oldest));
        }
        let value = self.call_get("conversations.replies", &query)?;
        Ok(value["messages"]
            .as_array()
            .map(|messages| messages.iter().filter_map(message_from).collect())
            .unwrap_or_default())
    }

    /// Not yet spoken to Slack: the door's `conversations.history` is its own task.
    fn history(
        &mut self,
        _channel: &str,
        _oldest: &str,
        _cursor: Option<&str>,
    ) -> Result<(Vec<HistoryMessage>, Option<String>), TransportError> {
        Err(TransportError::Unavailable("history is not implemented".to_owned()))
    }

    /// A file at its private URL, with the bot token, reading no more than `max` bytes. An
    /// answer that is a web page is Slack asking to sign in (the token lacks `files:read`), not
    /// the file.
    fn download(&mut self, url: &str, max: u64) -> Result<Vec<u8>, TransportError> {
        let response = refused(
            self.agent
                .get(url)
                .set("Authorization", &format!("Bearer {}", self.token))
                .call(),
        )?;
        if response.content_type() == "text/html" {
            return Err(TransportError::Rejected("a sign-in page, not the file".to_owned()));
        }
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(max)
            .read_to_end(&mut bytes)
            .map_err(|e| TransportError::Unavailable(format!("download cut short: {e}")))?;
        Ok(bytes)
    }

    /// The events the Socket Mode connection has heard since the last call.
    fn take_events(&mut self) -> Vec<Event> {
        self.events.try_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bot_message_has_its_bot_id_as_the_author() {
        let value = json!({ "ts": "1700000000.000100", "bot_id": "B1", "text": "Opening" });
        let message = message_from(&value).unwrap();
        assert!(message.bot);
        assert_eq!(message.user, "B1");
        assert_eq!(message.text, "Opening");
    }

    #[test]
    fn a_person_is_not_a_bot() {
        let value = json!({ "ts": "1700000100.000001", "user": "U1", "text": "Which token?" });
        let message = message_from(&value).unwrap();
        assert!(!message.bot);
        assert_eq!(message.user, "U1");
    }

    #[test]
    fn a_false_ok_is_slacks_error() {
        let refused = answer(json!({ "ok": false, "error": "missing_scope" }));
        assert_eq!(refused, Err(TransportError::Rejected("missing_scope".to_owned())));
    }

    /// Serves one request on a loopback port, recording its request line, and answers with `body`.
    fn one_answer(body: &'static str) -> (String, std::thread::JoinHandle<String>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request_line = String::new();
            reader.read_line(&mut request_line).unwrap();
            let mut header = String::new();
            while reader.read_line(&mut header).unwrap() > 2 {
                header.clear();
            }
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream.write_all(response.as_bytes()).unwrap();
            request_line
        });
        (base, handle)
    }

    #[test]
    fn replies_are_read_with_a_get_and_the_arguments_in_the_query() {
        let (base, server) = one_answer(r#"{"ok":true,"messages":[]}"#);
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        api.base_url = base;
        api.replies("C1", "1700000000.000001", None).unwrap();
        let request_line = server.join().unwrap();
        assert!(request_line.starts_with("GET /conversations.replies?"), "{request_line}");
        assert!(request_line.contains("channel=C1"), "{request_line}");
        assert!(request_line.contains("ts=1700000000.000001"), "{request_line}");
    }

    /// Serves one request on a loopback port with `body` as `content_type`, and records the
    /// request's header lines.
    fn one_file(
        content_type: &'static str,
        body: Vec<u8>,
    ) -> (String, std::thread::JoinHandle<Vec<String>>) {
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut lines = Vec::new();
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() <= 2 {
                    break;
                }
                lines.push(line.trim_end().to_owned());
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            let _ = stream.write_all(&body);
            lines
        });
        (base, handle)
    }

    #[test]
    fn a_download_sends_the_bot_token_and_stops_at_the_cap() {
        let (base, server) = one_file("image/png", vec![7u8; 5000]);
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        let bytes = api.download(&format!("{base}/files-pri/T1-F1/a.png"), 1001).unwrap();
        assert_eq!(bytes.len(), 1001, "the download was not cut at the cap");
        let lines = server.join().unwrap();
        assert!(lines[0].starts_with("GET /files-pri/T1-F1/a.png"), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.eq_ignore_ascii_case("authorization: Bearer xoxb-test")),
            "the bot token was not sent: {lines:?}"
        );
    }

    #[test]
    fn a_sign_in_page_is_not_the_file() {
        let (base, server) = one_file("text/html", b"<html>sign in</html>".to_vec());
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        assert!(api.download(&format!("{base}/files-pri/T1-F1/a.png"), 100).is_err());
        server.join().unwrap();
    }

    #[test]
    fn a_repeated_reaction_is_success() {
        let already = Err(TransportError::Rejected("already_reacted".to_owned()));
        assert_eq!(already_done(already, "already_reacted"), Ok(()));
        let other = Err(TransportError::Rejected("invalid_name".to_owned()));
        assert_eq!(
            already_done(other, "already_reacted"),
            Err(TransportError::Rejected("invalid_name".to_owned()))
        );
    }
}
