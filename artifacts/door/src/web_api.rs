//! The Slack Web API over HTTPS, behind `SlackTransport`. Every call is a POST with a JSON body,
//! authorised by the bot token in the `Authorization` header. The token is never put in an
//! error or a log line: errors carry only what Slack answered.

use std::io::Read;
use std::sync::mpsc::Receiver;
use std::time::Duration;

use roc_slack_door::{Event, HistoryMessage, Message, SlackTransport, TransportError};
use serde_json::{json, Value};

use crate::socket::{files_of, Heard};

const BASE_URL: &str = "https://slack.com/api";
const TIMEOUT: Duration = Duration::from_secs(20);
/// Where Slack takes an uploaded file's bytes. The bot token is sent to nothing else.
const UPLOAD_HOST: &str = "https://files.slack.com/";
/// How many times a completed upload that opens a thread asks `files.info` for the message
/// that carries it, and how long it waits before each: Slack shares a file after it answers.
const SHARE_TRIES: usize = 3;
const SHARE_WAIT: Duration = Duration::from_secs(1);

/// The Web API, speaking as the door's bot, and what its Socket Mode connection hears.
pub struct WebApi {
    agent: ureq::Agent,
    base_url: String,
    upload_host: String,
    token: String,
    heard: Receiver<Heard>,
}

impl WebApi {
    pub fn new(bot_token: &str, heard: Receiver<Heard>) -> Self {
        WebApi {
            agent: ureq::AgentBuilder::new().timeout(TIMEOUT).build(),
            base_url: BASE_URL.to_owned(),
            upload_host: UPLOAD_HOST.to_owned(),
            token: bot_token.to_owned(),
            heard,
        }
    }

    /// One Web API method, with its arguments as a form: `files.completeUploadExternal` takes
    /// its `files` as a JSON string in a form field.
    fn call_form(&self, method: &str, form: &[(&str, &str)]) -> Result<Value, TransportError> {
        let url = format!("{}/{method}", self.base_url);
        let response = self
            .agent
            .post(&url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .send_form(form);
        answered(response)
    }

    /// The Slack user id of the door's own bot, from `auth.test`.
    pub fn bot_user_id(&self) -> Result<String, String> {
        let answer = self.call("auth.test", json!({})).map_err(|e| format!("{e:?}"))?;
        Ok(answer["user_id"].as_str().unwrap_or_default().to_owned())
    }

    /// What the Socket Mode connection has heard since the last call, in order: each `hello`,
    /// each lost connection and each event.
    pub fn take_heard(&mut self) -> Vec<Heard> {
        self.heard.try_iter().collect()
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
    let bot = value["bot_id"].as_str().is_some();
    let user = match value["user"].as_str() {
        Some(user) => user.to_owned(),
        None => value["bot_id"].as_str()?.to_owned(),
    };
    let subtype = subtype_of(value);
    Some(Message { ts, user, bot, text, subtype, files: files_of(value) })
}

/// A message's subtype. One that is present but not a string is still a subtype, as `socket.rs`
/// reads it, so the message is not taken for a plain one.
fn subtype_of(value: &Value) -> Option<String> {
    value.get("subtype").map(|subtype| subtype.as_str().unwrap_or("unknown").to_owned())
}

/// A message from `conversations.history`. A message with no `user` came from a bot, and has
/// an empty one.
fn history_message_from(value: &Value) -> Option<HistoryMessage> {
    let text_of = |field: &str| value[field].as_str().map(str::to_owned);
    Some(HistoryMessage {
        ts: text_of("ts")?,
        user: text_of("user").unwrap_or_default(),
        thread_ts: text_of("thread_ts"),
        latest_reply: text_of("latest_reply"),
        subtype: subtype_of(value),
        text: text_of("text").unwrap_or_default(),
        files: files_of(value),
    })
}

/// The timestamp of the message that shares `file` (a file object, as `files.info` and
/// `files.completeUploadExternal` describe it) in `channel`, once Slack has shared it there.
fn share_ts(file: &Value, channel: &str) -> Option<String> {
    ["public", "private"]
        .iter()
        .find_map(|kind| file["shares"][kind][channel][0]["ts"].as_str())
        .map(str::to_owned)
}

/// How many messages a page of `conversations.history` asks for; Slack advises no more than 200.
const HISTORY_PAGE: &str = "200";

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

    /// One page of `conversations.history`, read with a GET as `conversations.replies` is. The
    /// next page's cursor is `response_metadata.next_cursor`, which Slack leaves empty on the last.
    fn history(
        &mut self,
        channel: &str,
        oldest: &str,
        latest: Option<&str>,
        cursor: Option<&str>,
    ) -> Result<(Vec<HistoryMessage>, Option<String>), TransportError> {
        let mut query = vec![("channel", channel), ("oldest", oldest), ("limit", HISTORY_PAGE)];
        if let Some(latest) = latest {
            query.push(("latest", latest));
        }
        if let Some(cursor) = cursor {
            query.push(("cursor", cursor));
        }
        let value = self.call_get("conversations.history", &query)?;
        let messages = value["messages"]
            .as_array()
            .map(|messages| messages.iter().filter_map(history_message_from).collect())
            .unwrap_or_default();
        let next = value["response_metadata"]["next_cursor"]
            .as_str()
            .filter(|cursor| !cursor.is_empty())
            .map(str::to_owned);
        Ok((messages, next))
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

    /// `files.getUploadURLExternal`, its arguments in the query as the other reads have them.
    fn upload_url(&mut self, filename: &str, length: u64) -> Result<(String, String), TransportError> {
        let length = length.to_string();
        let value = self.call_get("files.getUploadURLExternal", &[("filename", filename), ("length", &length)])?;
        let field = |name: &str| {
            value[name]
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| TransportError::Unavailable(format!("no {name} in the answer")))
        };
        Ok((field("upload_url")?, field("file_id")?))
    }

    /// The bytes, POSTed raw to the upload URL with the bot token, which goes only to Slack's file
    /// host: a URL anywhere else is refused before anything is sent.
    fn upload_bytes(&mut self, url: &str, bytes: &[u8]) -> Result<(), TransportError> {
        if !url.starts_with(&self.upload_host) {
            return Err(TransportError::Rejected("an upload URL off Slack's file host".to_owned()));
        }
        let response = self
            .agent
            .post(url)
            .set("Authorization", &format!("Bearer {}", self.token))
            .set("Content-Type", "application/octet-stream")
            .send_bytes(bytes);
        refused(response).map(|_| ())
    }

    /// `files.completeUploadExternal` into `channel`, in `thread` when given. A new message's
    /// timestamp is read from the file's shares; Slack may share it after answering, so when the
    /// answer has none, `files.info` is asked a few times before the upload answers without one.
    fn complete_upload(
        &mut self,
        file: &str,
        title: &str,
        channel: &str,
        thread: Option<&str>,
    ) -> Result<Option<String>, TransportError> {
        let files = json!([{ "id": file, "title": title }]).to_string();
        let mut form = vec![("files", files.as_str()), ("channel_id", channel)];
        if let Some(thread) = thread {
            form.push(("thread_ts", thread));
        }
        let value = self.call_form("files.completeUploadExternal", &form)?;
        let mut ts = share_ts(&value["files"][0], channel);
        for _ in 0..SHARE_TRIES {
            if ts.is_some() || thread.is_some() {
                break;
            }
            std::thread::sleep(SHARE_WAIT);
            ts = self.call_get("files.info", &[("file", file)]).ok().and_then(|info| share_ts(&info["file"], channel));
        }
        Ok(ts)
    }

    /// The events the Socket Mode connection has heard since the last call. Whatever else it
    /// heard meanwhile is dropped: the door's loop reads `take_heard` instead.
    fn take_events(&mut self) -> Vec<Event> {
        self.take_heard()
            .into_iter()
            .filter_map(|heard| match heard {
                Heard::Event(event) => Some(event),
                Heard::Connected | Heard::Lost(_) => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bot_token_post_with_a_user_and_a_bot_id_is_a_bot() {
        let value = json!({ "ts": "1700000100.000002", "user": "U0BOTUSER", "bot_id": "B1", "app_id": "A1", "text": "Fixed" });
        assert!(message_from(&value).unwrap().bot);
    }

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
        one_reply("200 OK", "", body)
    }

    /// `one_answer`, with this status and these extra header lines, each ending `\r\n`.
    fn one_reply(
        status: &'static str,
        headers: &'static str,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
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
                "HTTP/1.1 {status}\r\n{headers}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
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

    #[test]
    fn replies_after_oldest_send_it_in_the_query_and_keep_a_files_subtype() {
        let (base, server) = one_answer(
            r#"{"ok":true,"messages":[
                {"ts":"1700000000.000001","user":"U1","text":"Opening"},
                {"ts":"1700000200.000001","user":"U1","text":"a shot","subtype":"file_share",
                 "files":[{"id":"F1","size":10,"url_private":"https://files.slack.com/a.png"}]}]}"#,
        );
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        api.base_url = base;
        let messages = api.replies("C1", "1700000000.000001", Some("1700000100.000001")).unwrap();
        let request_line = server.join().unwrap();
        assert!(request_line.contains("oldest=1700000100.000001"), "{request_line}");
        assert_eq!(messages[1].subtype.as_deref(), Some("file_share"));
        assert_eq!(messages[1].files.len(), 1);
        assert_eq!(messages[0].subtype, None);
    }

    #[test]
    fn history_is_read_with_a_get_and_answers_its_messages_and_next_cursor() {
        let (base, server) = one_answer(
            r#"{"ok":true,"messages":[
                {"ts":"1700000300.000001","user":"U1","text":"newest"},
                {"ts":"1700000200.000001","user":"U1","text":"a thread","thread_ts":"1700000200.000001",
                 "latest_reply":"1700000400.000001","reply_count":2},
                {"ts":"1700000100.000001","bot_id":"B1","subtype":"bot_message","text":"from a bot"}],
             "has_more":true,"response_metadata":{"next_cursor":"bmV4dF90czox"}}"#,
        );
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        api.base_url = base;
        let latest = Some("1700000500.000001");
        let (messages, next) =
            api.history("C1", "1700000000.000000", latest, Some("dXNlcjpV")).unwrap();
        let request_line = server.join().unwrap();
        assert!(request_line.starts_with("GET /conversations.history?"), "{request_line}");
        for part in
            ["channel=C1", "oldest=1700000000.000000", "latest=1700000500.000001", "cursor=dXNlcjpV"]
        {
            assert!(request_line.contains(part), "{part} not in {request_line}");
        }
        assert_eq!(next.as_deref(), Some("bmV4dF90czox"));
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1].latest_reply.as_deref(), Some("1700000400.000001"));
        assert_eq!(messages[1].thread_ts.as_deref(), Some("1700000200.000001"));
        assert_eq!((messages[2].user.as_str(), messages[2].subtype.as_deref()), ("", Some("bot_message")));
    }

    #[test]
    fn the_last_page_of_history_has_no_next_cursor() {
        let (base, server) = one_answer(
            r#"{"ok":true,"messages":[],"has_more":false,"response_metadata":{"next_cursor":""}}"#,
        );
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        api.base_url = base;
        assert_eq!(api.history("C1", "1700000000.000000", None, None).unwrap(), (Vec::new(), None));
        let request_line = server.join().unwrap();
        assert!(!request_line.contains("cursor="), "{request_line}");
        assert!(!request_line.contains("latest="), "{request_line}");
    }

    #[test]
    fn a_throttled_history_read_is_rate_limited_with_slacks_retry_after() {
        let (base, server) =
            one_reply("429 Too Many Requests", "Retry-After: 30\r\n", r#"{"ok":false,"error":"ratelimited"}"#);
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        api.base_url = base;
        let error = api.history("C1", "1700000000.000000", None, None).unwrap_err();
        server.join().unwrap();
        assert_eq!(error, TransportError::RateLimited { retry_after_secs: 30 });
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

    /// Serves one request on a loopback port, answering `answer` as JSON, and records the
    /// request's head lines and its body.
    fn one_exchange(answer: &'static str) -> (String, std::thread::JoinHandle<(Vec<String>, Vec<u8>)>) {
        use std::io::{BufRead, BufReader, Read, Write};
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
            let length = lines
                .iter()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length: ").map(|n| n.parse::<usize>().unwrap()))
                .unwrap_or(0);
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{answer}",
                answer.len()
            );
            stream.write_all(response.as_bytes()).unwrap();
            (lines, body)
        });
        (base, handle)
    }

    #[test]
    fn an_upload_url_is_asked_for_with_the_filename_and_length_in_the_query() {
        let (base, server) =
            one_exchange(r#"{"ok":true,"upload_url":"https://files.slack.com/upload/v1/ABC","file_id":"F123"}"#);
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        api.base_url = base;
        let got = api.upload_url("mockup.png", 2048).unwrap();
        assert_eq!(got, ("https://files.slack.com/upload/v1/ABC".to_owned(), "F123".to_owned()));
        let (lines, _) = server.join().unwrap();
        assert!(lines[0].starts_with("GET /files.getUploadURLExternal?"), "{lines:?}");
        assert!(lines[0].contains("filename=mockup.png") && lines[0].contains("length=2048"), "{lines:?}");
    }

    #[test]
    fn the_bytes_are_posted_to_the_upload_url_on_slacks_file_host_only() {
        let (base, server) = one_exchange("OK");
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        api.upload_host = format!("{base}/upload/");
        api.upload_bytes(&format!("{base}/upload/v1/ABC"), b"\x89PNG bytes").unwrap();
        let (lines, body) = server.join().unwrap();
        assert!(lines[0].starts_with("POST /upload/v1/ABC"), "{lines:?}");
        assert!(lines.iter().any(|l| l.eq_ignore_ascii_case("authorization: Bearer xoxb-test")), "{lines:?}");
        assert_eq!(body, b"\x89PNG bytes");
        let elsewhere = api.upload_bytes("https://example.com/upload/v1/ABC", b"x").unwrap_err();
        assert_eq!(elsewhere, TransportError::Rejected("an upload URL off Slack's file host".to_owned()));
    }

    #[test]
    fn a_completed_upload_names_the_file_channel_and_thread_and_answers_its_share() {
        let (base, server) = one_exchange(
            r#"{"ok":true,"files":[{"id":"F123","title":"mockup.png",
                "shares":{"private":{"C2":[{"ts":"1700000300.000200","thread_ts":"1700000000.000100"}]}}}]}"#,
        );
        let mut api = WebApi::new("xoxb-test", std::sync::mpsc::channel().1);
        api.base_url = base;
        let ts = api.complete_upload("F123", "mockup.png", "C2", Some("1700000000.000100")).unwrap();
        assert_eq!(ts.as_deref(), Some("1700000300.000200"));
        let (lines, body) = server.join().unwrap();
        assert!(lines[0].starts_with("POST /files.completeUploadExternal"), "{lines:?}");
        let form: Vec<(String, String)> = String::from_utf8(body)
            .unwrap()
            .split('&')
            .map(|pair| {
                let (k, v) = pair.split_once('=').unwrap();
                let decoded = percent_decode(v);
                (k.to_owned(), decoded)
            })
            .collect();
        let field = |name: &str| form.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        assert_eq!(field("channel_id").as_deref(), Some("C2"));
        assert_eq!(field("thread_ts").as_deref(), Some("1700000000.000100"));
        let files: Value = serde_json::from_str(&field("files").unwrap()).unwrap();
        assert_eq!(files, json!([{ "id": "F123", "title": "mockup.png" }]));
    }

    #[test]
    fn a_share_is_found_among_public_or_private_shares_of_its_channel_only() {
        let public = json!({ "shares": { "public": { "C1": [{ "ts": "1.000001" }] } } });
        assert_eq!(share_ts(&public, "C1").as_deref(), Some("1.000001"));
        assert_eq!(share_ts(&public, "C2"), None);
        assert_eq!(share_ts(&json!({ "id": "F1" }), "C1"), None);
    }

    /// `application/x-www-form-urlencoded` decoding, enough for the test's own fields.
    fn percent_decode(text: &str) -> String {
        let bytes = text.replace('+', " ").into_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' {
                out.push(u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap(), 16).unwrap());
                i += 3;
            } else {
                out.push(bytes[i]);
                i += 1;
            }
        }
        String::from_utf8(out).unwrap()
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
